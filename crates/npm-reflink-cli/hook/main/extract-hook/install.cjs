function installExtractHook(
  fs,
  path,
  npmDir,
  bin,
  npmVersion,
  probedSources = new Map(),
  startedAt = Date.now(),
  postResolve = null,
) {
  const packumentIndex = installPackumentIndexHook(fs, path, npmDir);
  installResolutionWrappers(path, npmDir);
  let pacote;
  let getFetcher;
  let pacotePath;
  try {
    pacotePath = require.resolve('pacote', { paths: [npmDir] });
    pacote = require(pacotePath);
    getFetcher = require(path.join(path.dirname(pacotePath), 'fetcher.js')).get;
  } catch (err) {
    debugLog(`extract hook disabled: cannot load npm's pacote (${err && err.message})`);
    return;
  }
  if (
    !pacote ||
    typeof pacote.extract !== 'function' ||
    typeof pacote.RegistryFetcher !== 'function' ||
    typeof pacote.RemoteFetcher !== 'function' ||
    typeof pacote.GitFetcher !== 'function' ||
    typeof getFetcher !== 'function'
  ) {
    debugLog('extract hook disabled: unsupported pacote API');
    return;
  }
  if (pacote.extract.npmReflinkExtractHook) {
    return;
  }

  const { spawn } = require('node:child_process');
  const originalExtract = pacote.extract;
  const stats = {
    hit: 0,
    miss: 0,
    bypass: 0,
    memo: 0,
    bridge: 0,
    gitHit: 0,
    gitMiss: 0,
    gitProbe: 0,
    prefetched: 0,
    resolvePackuments: 0,
    resolveVersions: 0,
  };
  const resolveInflight = new Map();
  const resolvePrefetched = new Set();
  const resolveDownloading = new Set();
  const resolveLookups = new Map();
  const gitCacheEnabled = process.env.NPM_REFLINK_GIT_CACHE !== '0';
  const clonedSpecs = new WeakSet();
  const clonesTracked = gitCacheEnabled && trackGitClones(path, pacotePath, clonedSpecs);
  const tarballFallsBack = gitCacheEnabled ? gitTarballFallbackRule(fs, path, pacotePath) : null;
  const npmConfig = captureNpmConfig(path, npmDir);
  const linkedIntegrity = new Map();
  const extractedIntegrity = new Map();
  const pendingResolutions = new Set();
  const storeExtractedDirs = new Set();
  const recordStoreDest = (dest) => {
    if (typeof dest === 'string' && dest.length > 0) {
      const add = (dir) => {
        storeExtractedDirs.add(dir.endsWith(path.sep) ? dir : `${dir}${path.sep}`);
      };
      const resolved = path.resolve(dest);
      add(resolved);
      try {
        add(fs.realpathSync(resolved));
      } catch {
      }
    }
  };
  let client = null;
  let projectMutablePromise = null;
  let activeBuild = null;

  const isolatedPrefixes = new Map();
  function isolateTreeOnce(prefix, opts) {
    const resolved = path.resolve(prefix);
    if (isolatedPrefixes.has(resolved)) {
      return isolatedPrefixes.get(resolved);
    }
    const promise = (async () => {
      if (!fs.existsSync(path.join(resolved, 'node_modules'))) {
        return;
      }
      const hardlinksDisabled = process.env.NPM_REFLINK_HARDLINKS === '0';
      const needsPrivate = hardlinksDisabled || (await needsMutableForProjectScripts(opts));
      if (!needsPrivate) {
        return;
      }
      ensureClient(opts);
      if (client && !client.dead) {
        await client.request({
          op: 'isolate-tree',
          cwd: resolved,
          umask: typeof opts.umask === 'number' ? opts.umask : undefined,
        });
      }
    })();
    isolatedPrefixes.set(resolved, promise);
    return promise;
  }

  let arboristLib = null;
  let rebuildUnloaded = false;
  let reifyInterrupted = null;
  try {
    arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    rebuildUnloaded = !require.cache[path.join(arboristLib, 'arborist', 'rebuild.js')];
  } catch {
  }

  const runScriptHooked = (function patchRunScript() {
    let arboristRunScript = null;
    const rsPaths = new Set();
    try {
      rsPaths.add(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
    } catch {
    }
    try {
      if (arboristLib) {
        arboristRunScript = require.resolve('@npmcli/run-script', {
          paths: [path.join(arboristLib, 'arborist')],
        });
        rsPaths.add(arboristRunScript);
      }
    } catch {
    }
    let arboristWrapped = false;
    for (const rsPath of rsPaths) {
      let originalRunScript;
      try {
        originalRunScript = require(rsPath);
      } catch {
        continue;
      }
      if (typeof originalRunScript !== 'function') {
        continue;
      }
      if (originalRunScript.npmReflinkRunScriptHook) {
        arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
        continue;
      }
      const wrappedRunScript = async function npmReflinkRunScript(options = {}) {
        try {
          const cfg = npmConfig && npmConfig.config;
          const getCfg = (key) => (cfg && typeof cfg.get === 'function' ? cfg.get(key) : undefined);
          const isDry = Boolean(
            getCfg('dry-run') || getCfg('package-lock-only') || getCfg('global'),
          );
          if (!isDry) {
            const prefix = path.resolve(
              (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) ||
                (typeof options.path === 'string' && options.path) ||
                process.cwd(),
            );
            await isolateTreeOnce(prefix, {
              cache: getCfg('cache'),
              umask: getCfg('umask'),
              ignoreScripts: Boolean(getCfg('ignore-scripts')),
            });
          }
        } catch (err) {
          debugLog(`isolate-tree before run-script failed: ${err && err.message}`);
        }
        const build = activeBuild;
        const dir =
          build && options && typeof options.path === 'string' ? path.resolve(options.path) : null;
        const buildEvent = Boolean(dir) && BUILD_SCRIPT_EVENTS.includes(options.event);
        if (buildEvent && build.hitDirs.has(dir)) {
          build.ran(dir, options.event);
          return { code: 0, signal: null };
        }
        if (dir && build.linkDirs.has(dir)) {
          await build.save().catch((err) => debugLog(`build save failed: ${err && err.message}`));
        }
        if (reifyInterrupted) {
          throw reifyInterrupted;
        }
        const result = await originalRunScript.call(this, options);
        if (buildEvent) {
          build.ran(dir, options.event);
        }
        return result;
      };
      Object.assign(wrappedRunScript, originalRunScript);
      wrappedRunScript.npmReflinkRunScriptHook = true;
      if (require.cache[rsPath]) {
        require.cache[rsPath].exports = wrappedRunScript;
        arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
      }
    }
    return rebuildUnloaded && arboristWrapped;
  })();

  (function patchBinLinksFixBin() {
    const fixBinPaths = new Set();
    const roots = [npmDir];
    if (arboristLib) {
      roots.push(arboristLib, path.join(arboristLib, 'arborist'));
    }
    for (const root of roots) {
      try {
        fixBinPaths.add(require.resolve('bin-links/lib/fix-bin.js', { paths: [root] }));
      } catch {
      }
    }
    let detachSeq = 0;
    for (const fixBinPath of fixBinPaths) {
      let origFixBin;
      try {
        origFixBin = require(fixBinPath);
      } catch {
        continue;
      }
      if (typeof origFixBin !== 'function' || origFixBin.npmReflinkFixBin) {
        continue;
      }
      const wrappedFixBin = function npmReflinkFixBin(file, ...rest) {
        if (storeExtractedDirs.size > 0 && typeof file === 'string') {
          let resolved = path.resolve(file);
          try {
            resolved = fs.realpathSync(resolved);
          } catch {
          }
          let inStoreDest = false;
          for (const prefix of storeExtractedDirs) {
            if (resolved.startsWith(prefix)) {
              inStoreDest = true;
              break;
            }
          }
          if (inStoreDest) {
            let st = null;
            try {
              st = fs.lstatSync(resolved);
            } catch {
            }
            if (st && st.isFile() && st.nlink > 1) {
              const dir = path.dirname(resolved);
              let tmp = null;
              let dstFd = null;
              let srcFd = null;
              try {
                for (let attempt = 0; attempt < 10000; attempt += 1) {
                  const candidate = path.join(
                    dir,
                    `.npm-reflink-bin-${process.pid}-${++detachSeq}.tmp`,
                  );
                  try {
                    dstFd = fs.openSync(candidate, 'wx', 0o600);
                    tmp = candidate;
                    break;
                  } catch (openErr) {
                    if (openErr && openErr.code === 'EEXIST') {
                      continue;
                    }
                    throw openErr;
                  }
                }
                if (dstFd === null) {
                  throw new Error('Could not allocate temporary file to detach hardlinked bin');
                }
                srcFd = fs.openSync(resolved, 'r');
                const buf = Buffer.allocUnsafe(64 * 1024);
                let bytesRead;
                while ((bytesRead = fs.readSync(srcFd, buf, 0, buf.length, null)) > 0) {
                  let offset = 0;
                  while (offset < bytesRead) {
                    offset += fs.writeSync(dstFd, buf, offset, bytesRead - offset);
                  }
                }
                if (process.platform !== 'win32' && typeof st.mode === 'number') {
                  fs.fchmodSync(dstFd, st.mode & 0o777);
                }
                fs.closeSync(srcFd);
                srcFd = null;
                fs.closeSync(dstFd);
                dstFd = null;
                fs.renameSync(tmp, resolved);
                tmp = null;
              } catch (err) {
                if (srcFd !== null) {
                  try {
                    fs.closeSync(srcFd);
                  } catch {
                  }
                }
                if (dstFd !== null) {
                  try {
                    fs.closeSync(dstFd);
                  } catch {
                  }
                }
                if (tmp !== null) {
                  try {
                    fs.unlinkSync(tmp);
                  } catch {
                  }
                }
                return Promise.reject(err);
              }
            }
          }
        }
        return origFixBin.call(this, file, ...rest);
      };
      wrappedFixBin.npmReflinkFixBin = true;
      if (require.cache[fixBinPath]) {
        require.cache[fixBinPath].exports = wrappedFixBin;
      }
    }
  })();

  preloadIsolatedReifier(fs, path, npmDir);
  patchCreateIsolatedTree(npmDir, linkedIntegrity);

  (function patchArboristReify() {
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalReify = proto && proto.reify;
    if (typeof originalReify !== 'function' || originalReify.npmReflinkReifyHook) {
      return;
    }
    const originalLoadActual = proto && proto.loadActual;
    const linkedReifyPending = new WeakSet();
    const linkedActualPromises = new WeakMap();
    const rootLoaderCache = { loaded: false, Node: null, realpath: null, readPkg: null };
    let linkedSkipSupport = null;

    if (typeof originalLoadActual === 'function' && !originalLoadActual.npmReflinkLoadActualHook) {
      const wrappedLoadActual = function npmReflinkLoadActual(loadOpts = {}) {
        if (this.actualTree) {
          return Promise.resolve(this.actualTree);
        }
        const inflight = linkedActualPromises.get(this);
        if (inflight) {
          return inflight;
        }
        if (
          !linkedReifyPending.has(this) ||
          (loadOpts &&
            (loadOpts.root ||
              loadOpts.global ||
              loadOpts.forceActual ||
              loadOpts.filter ||
              loadOpts.transplantFilter))
        ) {
          return originalLoadActual.call(this, loadOpts);
        }
        linkedReifyPending.delete(this);
        const promise = (async () => {
          let root = null;
          let overrideErr = null;
          try {
            root = await loadRootOnlyActualTree(this, {
              fs,
              path,
              arboristLib,
              cache: rootLoaderCache,
            });
          } catch (err) {
            if (err && err.code === 'EOVERRIDE') {
              overrideErr = err;
            } else {
              debugLog(`linked loadActual skip fell back: ${err && err.message}`);
            }
          }
          if (overrideErr) {
            throw overrideErr;
          }
          if (root) {
            debugLog('linked loadActual skipped: unfiltered linked reify');
            return root;
          }
          return originalLoadActual.call(this, loadOpts);
        })();
        linkedActualPromises.set(this, promise);
        const clearInflight = () => {
          if (linkedActualPromises.get(this) === promise) {
            linkedActualPromises.delete(this);
          }
        };
        promise.then(clearInflight, clearInflight);
        return promise;
      };
      wrappedLoadActual.npmReflinkLoadActualHook = true;
      proto.loadActual = wrappedLoadActual;
    }

    let reifySource;
    const readReifySource = () => {
      if (reifySource === undefined) {
        try {
          reifySource = fs.readFileSync(path.join(arboristLib, 'arborist', 'reify.js'), 'utf8');
        } catch {
          reifySource = null;
        }
      }
      return reifySource;
    };

    let postResolveTried = !postResolve;
    const tryPostResolve = async (arb, options) => {
      if (postResolveTried) {
        return null;
      }
      postResolveTried = true;
      const decline = (why) => {
        debugLog(`post-resolve fast-path: fallback: ${why}`);
        return null;
      };
      const early = postResolveOptionsDecline(arb, options);
      if (early) {
        return decline(early);
      }
      const opts = { ...arb.options, ...options };
      const linked = opts.installStrategy === 'linked';
      if (linked && !(readReifySource() || '').includes('#linkedIdealForAudit')) {
        return decline("this npm's linked reify");
      }
      const ci = process.env.npm_command === 'ci';
      let fresh = ci;
      try {
        if (!fs.lstatSync(path.join(arb.path, 'node_modules')).isDirectory()) {
          return decline('node_modules is not a folder');
        }
      } catch (err) {
        if (!err || err.code !== 'ENOENT') {
          return decline(`node_modules: ${err && err.message}`);
        }
        fresh = true;
      }

      const hiddenText = await readHiddenLockfile(fs, path, arb.path);
      if (hiddenText === null || !hiddenLockfileLoadsCleanly(hiddenText, arb.path, path)) {
        return decline("Hidden Lockfile needs npm's loader");
      }
      const tree = await arb.buildIdealTree({ ...options, complete: false });
      const why_ = (why) => ({ why });
      const prepare = async () => {
        const why = postResolveTreeDecline(arb, tree, { ignoreScripts: Boolean(opts.ignoreScripts) });
        if (why) {
          return why_(why);
        }
        const downloading = (node) => {
          const sha512 = pickSha512(node.integrity);
          return Boolean(sha512 && resolveDownloading.has(sha512));
        };
        if (ci) {
          for (const node of tree.inventory.values()) {
            if (downloading(node)) {
              return why_(`no node_modules and still downloading ${node.location}`);
            }
          }
        }
        const lookups = [];
        for (const node of tree.inventory.values()) {
          const sha512 = pickSha512(node.integrity);
          const lookup = sha512 && resolveLookups.get(sha512);
          if (lookup) {
            lookups.push(lookup);
          }
        }
        await Promise.all(lookups);
        const downloads = [];
        for (const node of tree.inventory.values()) {
          const sha512 = pickSha512(node.integrity);
          if (sha512 && resolveDownloading.has(sha512)) {
            if (fresh) {
              return why_(`no node_modules and still downloading ${node.location}`);
            }
            downloads.push(resolveInflight.get(sha512));
          }
        }
        if (downloads.length > 0) {
          debugLog(`post-resolve fast-path: waiting for ${downloads.length} downloads`);
          await Promise.all(downloads);
        }

        let format = tree.package[Symbol.for('indent')];
        if (format === undefined) {
          format = '  ';
        }
        const saveFormat =
          arb.options.formatPackageLock && format ? format : arb.options.formatPackageLock;
        let lockJson;
        try {
          lockJson = tree.meta.toString({ format: saveFormat });
        } catch (err) {
          return why_(`lockfile: ${err && err.message}`);
        }
        const facts = postResolveTreeFacts(tree, { linked });
        const lockText = `${lockJson}\0${JSON.stringify(facts)}`;
        let normalizeBin = null;
        if (!linked && opts.binLinks !== false) {
          try {
            const binLinksDir = path.dirname(require.resolve('bin-links', { paths: [npmDir] }));
            normalizeBin = require(
              require.resolve('npm-normalize-package-bin', { paths: [binLinksDir] }),
            );
          } catch (err) {
            return why_(`bin-links: ${err && err.message}`);
          }
        }
        let audit = null;
        if (arb.options.audit !== false) {
          try {
            const AuditReport = require(path.join(arboristLib, 'audit-report.js'));
            audit = AuditReport.load(tree, { ...arb.options });
            audit.catch(() => {});
          } catch (err) {
            return why_(`audit: ${err && err.message}`);
          }
        }
        return { lockText, lockJson, saveFormat, audit, normalizeBin };
      };
      let prepared;
      try {
        prepared = await prepare();
      } catch (err) {
        return decline(`unexpected error (${err && err.message})`);
      }
      if (prepared.why) {
        return decline(prepared.why);
      }
      const { lockText, lockJson, saveFormat, audit, normalizeBin } = prepared;
      const declineAfterAudit = (why) => {
        if (audit) {
          handOffQuickAudit(require(path.join(arboristLib, 'audit-report.js')), tree, audit);
        }
        return decline(why);
      };
      const answer = await runPostResolve(lockText);
      if (answer.unsettled) {
        const err = new Error(
          `npm-reflink: the Fast-Path Install stopped while it updated node_modules (${answer.unsettled}). Run the install again.`,
        );
        err.code = 'ENPMREFLINK';
        throw err;
      }
      if (answer.error) {
        return declineAfterAudit(answer.error);
      }
      const result = answer.result;
      if (result.status !== 'done' && result.status !== 'noop') {
        return declineAfterAudit(`status=${result.status} reason=${result.reason || 'unknown'}`);
      }
      const count = (n) => (typeof n === 'number' && n >= 0 ? n : 0);
      debugLog(
        `post-resolve fast-path: status=${result.status} added=${count(result.added)} changed=${count(result.changed)} removed=${count(result.removed)}`,
      );
      postResolveInstalled = true;

      if (resultDeprecations(result).length > 0) {
        const { log } = require(require.resolve('proc-log', { paths: [npmDir] }));
        for (const { id, message } of resultDeprecations(result)) {
          log.warn('deprecated', `${id}: ${message}`);
        }
      }
      const binsChanged = normalizeBin ? postResolveNormalizeBins(result, tree, normalizeBin) : false;
      const usePackageLock =
        typeof arb[Symbol.for('usePackageLock')] === 'boolean'
          ? arb[Symbol.for('usePackageLock')]
          : arb.options.usePackageLock;
      if (options.save !== false && usePackageLock) {
        await saveLockfileText(tree.meta, { format: saveFormat }, binsChanged ? null : lockJson);
      }
      arb.diff = postResolveDiff(result, tree);
      postResolveDetachSkipped(tree, {
        reifySource: readReifySource(),
        arboristLib,
        options: arb.options,
        path,
      });
      arb.actualTree = tree;
      arb.idealTree = null;
      arb.auditReport = audit ? await audit : null;
      return arb.actualTree;
    };

    const runPostResolve = (input) =>
      new Promise((resolve) => {
        const debug = isDebugEnabled();
        const spawnedAt = Date.now();
        let settled = false;
        const finish = (answer) => {
          if (settled) {
            return;
          }
          settled = true;
          if (debug) {
            const status =
              answer.result && typeof answer.result.status === 'string'
                ? answer.result.status
                : answer.unsettled
                  ? 'unsettled'
                  : 'error';
            debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
          }
          resolve(answer);
        };
        let publishing = false;
        let rolledBack = false;
        const fail = (why) => {
          if (publishing && !rolledBack) {
            finish({ unsettled: why });
          } else {
            finish({ error: rolledBack ? `${why}, rolled back` : why });
          }
        };
        const stagingTag = require('node:crypto').randomBytes(16).toString('hex');
        const args = postResolve.args.slice();
        const sep = args.indexOf('--');
        args.splice(sep === -1 ? args.length : sep, 0, '--staging-tag', stagingTag);
        const announced = new Set();
        let child;
        try {
          child = spawn(bin, args, {
            stdio: ['pipe', 'pipe', debug ? 'inherit' : 'ignore'],
            windowsHide: true,
          });
        } catch (err) {
          finish({ error: `spawn error (${err && (err.code || err.message)})` });
          return;
        }
        let answerText = '';
        let partial = '';
        let size = 0;
        let overflow = false;
        let killer = null;
        const end = () => {
          child.stdin.end();
          if (!killer) {
            killer = setTimeout(() => child.kill('SIGTERM'), 1000);
          }
        };
        const gate = postResolveGrant({
          timeout: postResolve.timeout,
          grant: () => {
            publishing = true;
            child.stdin.end('{"publish":true}\n');
          },
          refuse: end,
        });
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk) => {
          size += chunk.length;
          if (size > 64 * 1024 * 1024) {
            if (!overflow && gate.withdraw()) {
              end();
            }
            overflow = true;
            return;
          }
          const lines = (partial + chunk).split('\n');
          partial = lines.pop();
          for (const line of lines) {
            const trimmed = line.trim();
            if (trimmed === '{"notice":"publishing"}') {
              gate.ask();
            } else if (trimmed === '{"notice":"rolledBack"}') {
              rolledBack = true;
            } else if (trimmed.startsWith('{"notice":"staging"')) {
              let notice = null;
              try {
                notice = JSON.parse(trimmed);
              } catch {
              }
              const abs =
                notice && notice.notice === 'staging'
                  ? ownedStagingPath(path, postResolve.cwd, notice.path, child.pid, stagingTag)
                  : null;
              if (abs) {
                announced.add(abs);
              } else {
                debugLog(
                  `post-resolve fast-path: ignored a staging notice ${JSON.stringify(trimmed)}`,
                );
              }
            } else {
              answerText += `${line}\n`;
            }
          }
        });
        const stop = () => {
          gate.withdraw();
          clearTimeout(killer);
          child.stdin.destroy();
        };
        child.on('error', (err) => {
          stop();
          fail(`spawn error (${err && (err.code || err.message)})`);
        });
        child.on('close', (code, signal) => {
          stop();
          if (!publishing && announced.size > 0) {
            reclaimStaging(fs, path, announced, bin, 'post-resolve fast-path');
          }
          if (overflow) {
            fail('fast-path answer too large');
          } else if (gate.timedOut && (signal || code !== 0)) {
            fail(`fast-path timed out after ${postResolve.timeout} ms`);
          } else if (signal) {
            fail(`terminated by signal ${signal}`);
          } else if (code !== 0) {
            fail(`fast-path exited with status ${code}`);
          } else {
            let parsed;
            try {
              parsed = JSON.parse((answerText + partial).trim());
            } catch (err) {
              fail(`invalid JSON (${err && err.message})`);
              return;
            }
            if (!parsed || typeof parsed !== 'object') {
              fail('non-object JSON response');
            } else if (
              publishing &&
              !rolledBack &&
              parsed.status !== 'done' &&
              parsed.status !== 'noop'
            ) {
              fail(`status=${parsed.status} after it began publishing`);
            } else {
              finish({ result: parsed });
            }
          }
        });
        child.stdin.on('error', () => {});
        child.stdin.write(`${Buffer.byteLength(input)}\n`);
        child.stdin.write(input);
      });

    const wrappedReify = async function npmReflinkReify(options = {}) {
      try {
        const opts = { ...this.options, ...options };
        const prefix = path.resolve((typeof this.path === 'string' && this.path) || process.cwd());
        const isDry = Boolean(opts.dryRun || opts.packageLockOnly || opts.global);
        if (!isDry) {
          await isolateTreeOnce(prefix, opts);
        }
      } catch (err) {
        debugLog(`isolate-tree before reify failed: ${err && err.message}`);
      }
      extractedIntegrity.clear();
      const installed = await tryPostResolve(this, options);
      if (installed) {
        return installed;
      }
      let skippedLinkedActual = false;
      if (
        arboristLib &&
        typeof originalLoadActual === 'function' &&
        canSkipLinkedLoadActual(this, options)
      ) {
        if (linkedSkipSupport === null) {
          try {
            const reifySource = fs.readFileSync(
              path.join(arboristLib, 'arborist', 'reify.js'),
              'utf8',
            );
            linkedSkipSupport = reifyIgnoresLinkedActualChildren(reifySource);
            if (!linkedSkipSupport) {
              debugLog('linked loadActual skip unavailable: unsupported reify.js');
            }
          } catch (err) {
            linkedSkipSupport = false;
            debugLog(`linked loadActual skip unavailable: ${err && err.message}`);
          }
        }
        if (linkedSkipSupport) {
          linkedReifyPending.add(this);
          skippedLinkedActual = true;
        }
      }
      try {
        return await originalReify.call(this, options);
      } finally {
        if (skippedLinkedActual) {
          linkedReifyPending.delete(this);
        }
      }
    };
    wrappedReify.npmReflinkReifyHook = true;
    proto.reify = wrappedReify;
  })();

  (function patchArboristBuildIdealTree() {
    const off = resolutionPrefetchOff();
    if (off) {
      debugLog(`resolution prefetch off: ${off}`);
      return;
    }
    if (!arboristLib) {
      return;
    }
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalBuild = proto && proto.buildIdealTree;
    if (typeof originalBuild !== 'function' || originalBuild.npmReflinkResolvePrefetch) {
      return;
    }
    const fetcherProto = pacote.RegistryFetcher.prototype;
    const originalPackument = fetcherProto.packument;
    if (typeof originalPackument === 'function' && !originalPackument.npmReflinkShare) {
      fetcherProto.packument = function npmReflinkPackument(...args) {
        const cache = this.packumentCache;
        if (cache && typeof cache.npmReflinkShare === 'function') {
          return cache.npmReflinkShare(this, () => originalPackument.apply(this, args));
        }
        return originalPackument.apply(this, args);
      };
      fetcherProto.packument.npmReflinkShare = true;
    }
    let deps = null;
    const wrappedBuild = function npmReflinkBuildIdealTree(options = {}) {
      let session = null;
      if (!this.idealTree) {
        try {
          deps = deps || loadResolutionDeps(path, npmDir, arboristLib);
          session = startResolutionPrefetch(
            {
              fs,
              path,
              pacote,
              deps,
              stats,
              ensureClient,
              spawn,
              bin,
              inflight: resolveInflight,
              prefetched: resolvePrefetched,
              downloading: resolveDownloading,
              lookups: resolveLookups,
            },
            this,
            options,
          );
        } catch (err) {
          debugLog(`resolution prefetch off: ${err && err.message}`);
          session = null;
        }
      }
      if (!session) {
        return originalBuild.call(this, options);
      }
      return session.run(() => originalBuild.call(this, options));
    };
    wrappedBuild.npmReflinkResolvePrefetch = true;
    proto.buildIdealTree = wrappedBuild;
  })();

  (function interruptReifyAtOnce() {
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const steps = [
      ['retireShallowNodes', false],
      ['createSparseTree', true],
      ['unpackNewModules', true],
      ['moveBackRetiredUnchanged', false],
      ['build', false],
      ['rollbackRetireShallowNodes', null],
      ['rollbackCreateSparseTree', null],
      ['rollbackMoveBackRetiredUnchanged', null],
      ['removeTrash', null],
    ].map(([name, undoable]) => [Symbol.for(name), undoable]);
    if (!proto || steps.some(([sym]) => typeof proto[sym] !== 'function')) {
      debugLog('interrupt: unsupported Arborist reify steps');
      return;
    }
    let active = null;
    const renamePath = Symbol.for('renamePath');
    let moves = new Map();
    let recording = false;
    if (typeof proto[renamePath] === 'function') {
      const originalRename = proto[renamePath];
      proto[renamePath] = function npmReflinkRenamePath(from, to, ...rest) {
        if (recording && typeof from === 'string' && typeof to === 'string' && !moves.has(from)) {
          moves.set(from, to);
        }
        return originalRename.call(this, from, to, ...rest);
      };
    } else {
      for (const step of steps) {
        if (step[1]) {
          step[1] = false;
        }
      }
    }
    const retireStep = Symbol.for('retireShallowNodes');
    for (const [sym, undoable] of steps) {
      const original = proto[sym];
      proto[sym] = function npmReflinkReifyStep(...args) {
        active = undoable === null || this.options.global ? null : { arb: this, undoable };
        if (sym === retireStep) {
          moves = new Map();
        }
        recording = Boolean(active) && (sym === retireStep || undoable === true);
        return original.apply(this, args);
      };
    }
    const originalReify = proto.reify;
    proto.reify = function npmReflinkInterruptibleReify(...args) {
      return Promise.resolve(originalReify.apply(this, args)).finally(() => {
        active = null;
      });
    };
    Object.assign(proto.reify, { npmReflinkReifyHook: true });

    const originalEmit = process.emit;
    process.emit = function npmReflinkInterruptReify(event, ...args) {
      if (active && Object.hasOwn(INTERRUPT_SIGNALS, event)) {
        const { arb, undoable } = active;
        active = null;
        reifyInterrupted = Object.assign(new Error('process terminated'), { signal: event });
        let undone = null;
        if (undoable) {
          try {
            const worker = client ? client.abandon() : null;
            undone = undoInterruptedReify(fs, path, arb, moves, worker);
          } catch (err) {
            debugLog(`interrupt: undo failed: ${err && err.message}`);
          }
        }
        debugLog(
          `interrupted by ${event}: ${undone === null ? "Arborist's rollback runs" : `reify undone${undone ? '' : ' (incomplete)'}`}`,
        );
        const ci = process.env.npm_command === 'ci';
        writeInterrupted(
          startedAt,
          undone === false
            ? `node_modules may be incomplete; run npm ${ci ? 'ci' : 'install'} again`
            : ci
              ? 'npm ci had emptied node_modules; run npm ci again'
              : undone
                ? 'node_modules left as it was before this install'
                : 'npm is rolling node_modules back',
          {
            color:
              typeof arb.options.logColor === 'boolean'
                ? arb.options.logColor
                : !['', 'false'].includes(process.env.npm_config_color),
            silent:
              typeof arb.options.silent === 'boolean'
                ? arb.options.silent
                : process.env.npm_config_loglevel === 'silent',
          },
        );
        if (undone !== null) {
          for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
            process.removeAllListeners(signal);
          }
          try {
            process.kill(process.pid, event);
          } catch {
            process.exit(INTERRUPT_SIGNALS[event]);
          }
          return true;
        }
      }
      return originalEmit.call(this, event, ...args);
    };
  })();

  (function patchArboristRebuild() {
    if (process.env.NPM_REFLINK_BUILD_CACHE === '0') {
      return;
    }
    if (!runScriptHooked) {
      debugLog("build cache off on npm's path: Arborist's run-script can't be wrapped");
      return;
    }
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalRebuild = proto && proto.rebuild;
    if (typeof originalRebuild !== 'function' || originalRebuild.npmReflinkRebuildHook) {
      return;
    }
    let gate;
    let normalizeBin;
    const ctx = {
      fs,
      path,
      crypto: require('node:crypto'),
      config: () => buildCacheConfig(npmConfig && npmConfig.config),
      scriptGate: () => {
        if (gate === undefined) {
          gate = arboristScriptGate(fs, path, arboristLib);
        }
        return gate;
      },
      get normalizeBin() {
        if (normalizeBin === undefined) {
          try {
            normalizeBin = require(require.resolve('npm-normalize-package-bin', { paths: [npmDir] }));
          } catch {
            normalizeBin = null;
          }
        }
        return typeof normalizeBin === 'function' ? normalizeBin : null;
      },
      toolchain: () => keyToolchain(npmVersion),
      linkedIntegrity,
      extractedIntegrity,
    };
    const wrappedRebuild = async function npmReflinkRebuild(options = {}) {
      let session = null;
      let args = options;
      if (
        !activeBuild &&
        options &&
        options.handleOptionalFailure === true &&
        options.nodes &&
        typeof options.nodes[Symbol.iterator] === 'function'
      ) {
        try {
          const nodes = Array.isArray(options.nodes) ? options.nodes : [...options.nodes];
          args = nodes === options.nodes ? options : { ...options, nodes };
          if (
            pendingResolutions.size > 0 &&
            !buildCacheOff(this) &&
            nodes.some(mayRunBuildScripts)
          ) {
            const started = Date.now();
            const waiting = pendingResolutions.size;
            await client.hold(() => settleAll(pendingResolutions));
            debugLog(`build cache waited ${Date.now() - started}ms for ${waiting} SHA-1 lookups`);
          }
          const candidates = planExtractHookBuild(this, nodes, ctx);
          if (candidates) {
            const opts = this.options || {};
            const trashList = this[Symbol.for('trashList')];
            const linkDirs = new Set();
            for (const node of nodes) {
              if (node && node.isLink && !node.isStoreLink && node.target) {
                linkDirs.add(path.resolve(node.target.path));
              } else if (node && (node.isWorkspace || node.isProjectRoot)) {
                linkDirs.add(path.resolve(node.path));
              }
            }
            session = extractHookBuildSession({
              fs,
              path,
              candidates,
              worker: ensureClient(opts),
              umask: typeof opts.umask === 'number' ? opts.umask : undefined,
              trash: trashList instanceof Set ? trashList : new Set(),
              linkDirs,
            });
          }
        } catch (err) {
          debugLog(`build cache off: planning failed (${err && err.message})`);
          session = null;
        }
      }
      if (!session) {
        return originalRebuild.call(this, args);
      }
      const quietly = async (what, task) => {
        try {
          await task();
        } catch (err) {
          debugLog(`build ${what} failed: ${err && err.message}`);
        }
      };
      activeBuild = session;
      try {
        await quietly('restore', () => session.serve());
        const result = await originalRebuild.call(this, args);
        await quietly('save', () => session.save());
        session.checkHits();
        return result;
      } finally {
        activeBuild = null;
        session.report();
      }
    };
    wrappedRebuild.npmReflinkRebuildHook = true;
    proto.rebuild = wrappedRebuild;
  })();

  function needsMutableForProjectScripts(opts) {
    if (projectMutablePromise) {
      return projectMutablePromise;
    }
    projectMutablePromise = (async () => {
      if (opts && opts.ignoreScripts === true) {
        return false;
      }
      const cfg = npmConfig && npmConfig.config;
      if (cfg && typeof cfg.get === 'function' && cfg.get('ignore-scripts')) {
        return false;
      }
      const prefix =
        (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) || process.cwd();
      const hasInstallScript = (dir, pkg, events) => {
        const scripts = pkg && typeof pkg.scripts === 'object' && pkg.scripts ? pkg.scripts : null;
        if (
          scripts &&
          events.some((ev) => typeof scripts[ev] === 'string' && scripts[ev].length > 0)
        ) {
          return true;
        }
        return Boolean(pkg && pkg.gypfile !== false && fs.existsSync(path.join(dir, 'binding.gyp')));
      };
      let rootPkg;
      try {
        rootPkg = JSON.parse(fs.readFileSync(path.join(prefix, 'package.json'), 'utf8'));
      } catch {
        return !cfg;
      }
      if (
        hasInstallScript(prefix, rootPkg, [
          ...ROOT_LIFECYCLE_EVENTS,
          'predependencies',
          'dependencies',
          'postdependencies',
        ])
      ) {
        return true;
      }
      if (rootPkg && rootPkg.workspaces) {
        try {
          const mapWorkspaces = require(
            require.resolve('@npmcli/map-workspaces', { paths: [npmDir] }),
          );
          const workspaces = await mapWorkspaces({ cwd: prefix, pkg: rootPkg });
          for (const wsDir of workspaces.values()) {
            try {
              const wsPkg = JSON.parse(fs.readFileSync(path.join(wsDir, 'package.json'), 'utf8'));
              if (
                hasInstallScript(wsDir, wsPkg, ['preinstall', 'install', 'postinstall', 'prepare'])
              ) {
                return true;
              }
            } catch {
              return true;
            }
          }
        } catch {
          return true;
        }
      }
      return false;
    })();
    return projectMutablePromise;
  }

  function integrityMemoKey(fetcher, opts) {
    if (opts.integrity) {
      const sha1 = sha1OnlyIntegrity(String(opts.integrity));
      return sha1 ? { sha1 } : null;
    }
    if (typeof opts.resolved === 'string') {
      if (!(fetcher instanceof pacote.RemoteFetcher) || typeof fetcher.resolved !== 'string') {
        return null;
      }
      const url = requestCacheUrl(fetcher.resolved);
      return url ? { tarball: url } : null;
    }
    if (
      !(fetcher instanceof pacote.RegistryFetcher) ||
      typeof fetcher.packumentUrl !== 'string' ||
      !fetcher.spec ||
      fetcher.spec.type !== 'version' ||
      typeof fetcher.spec.fetchSpec !== 'string'
    ) {
      return null;
    }
    const url = requestCacheUrl(fetcher.packumentUrl);
    return url ? { packument: url, version: fetcher.spec.fetchSpec } : null;
  }

  function requestCacheUrl(raw) {
    try {
      const url = new URL(raw);
      if (url.protocol !== 'https:' && url.protocol !== 'http:') {
        return null;
      }
      url.username = '';
      url.password = '';
      url.hash = '';
      return url.href;
    } catch {
      return null;
    }
  }

  function bridgeableFetcher(spec, dest, opts) {
    if (
      typeof dest !== 'string' ||
      !path.isAbsolute(dest) ||
      !opts ||
      typeof opts !== 'object' ||
      (opts.integrity && !sha1OnlyIntegrity(String(opts.integrity))) ||
      (client && client.dead)
    ) {
      return null;
    }
    let fetcher;
    try {
      fetcher = getFetcher(spec, opts);
    } catch {
      return null;
    }
    return fetcher instanceof pacote.RegistryFetcher || fetcher instanceof pacote.RemoteFetcher
      ? fetcher
      : null;
  }

  function bridgeExtracted(fetcher, dest, result, opts) {
    const reported = result && result.integrity ? String(result.integrity) : '';
    const sha512 = pickSha512(reported);
    if (!sha512 && !/(?:^|\s)sha1-/.test(reported)) {
      return;
    }
    const folder = path.resolve(dest);
    if (sha512) {
      extractedIntegrity.set(folder, sha512);
    }
    if (ensureClient(opts).dead) {
      return;
    }
    const key = integrityMemoKey(fetcher, opts);
    if (key) {
      stats.memo += 1;
    }
    stats.bridge += 1;
    const url = typeof fetcher.resolved === 'string' ? requestCacheUrl(fetcher.resolved) : null;
    const manifestFields =
      fetcher instanceof pacote.RegistryFetcher &&
      fetcher.package &&
      typeof fetcher.packumentUrl === 'string' &&
      typeof fetcher.package.version === 'string' &&
      fetcher.package.version.length > 0
        ? {
            manifestKey: {
              packument: requestCacheUrl(fetcher.packumentUrl),
              version: fetcher.package.version,
            },
            manifestBins: packageBinTargets(fetcher.package),
          }
        : {};
    const pending = client
      .request(
        { op: 'bridge', integrity: reported, key, url, ...manifestFields },
        { background: true },
      )
      .then((res) => {
        if (!res || !res.ok) {
          debugLog(`bridge failed: ${res ? res.error : 'worker unavailable'} ${dest}`);
          return;
        }
        const learned = pickSha512(res.integrity);
        if (learned && !sha512) {
          extractedIntegrity.set(folder, learned);
        }
        const memo = res.memo === true ? '' : res.memo ? ` (memo not written: ${res.memo})` : '';
        debugLog(`bridge ${res.ingested}${memo} ${dest}`);
      })
      .catch((err) => debugLog(`bridge failed: ${err && err.message} ${dest}`))
      .finally(() => pendingResolutions.delete(pending));
    if (!sha512) {
      pendingResolutions.add(pending);
    }
  }

  async function settleAll(pending) {
    while (pending.size > 0) {
      await Promise.allSettled([...pending]);
    }
  }

  function ensureClient(opts) {
    if (!client) {
      client = createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
      });
    }
    return client;
  }

  attachPackumentIndexRuntime(
    packumentIndex,
    (sha512, cachePath, force) => {
      const worker = ensureClient({ cache: cachePath });
      if (worker && !worker.dead) {
        worker
          .request(
            { op: 'packument-index', integrity: sha512, cachePath, force },
            { background: true },
          )
          .catch(() => {});
      }
    },
    (src, encoding, cachePath) => {
      const worker = ensureClient({ cache: cachePath });
      if (!worker || worker.dead) {
        return Promise.resolve(null);
      }
      return worker.request({
        op: 'ingest-packument',
        src,
        encoding,
        cachePath,
        deleteSrc: true,
      });
    },
  );

  function gitExtract(spec, dest, opts) {
    const fetcher = getFetcher(spec, opts);
    const { cacheable, hosted, tarballUrl } = gitFetchFacts(
      pacote,
      fetcher,
      process.env,
      clonesTracked && Boolean(tarballFallsBack),
    );
    const config = cacheable ? gitChildConfig(npmConfig, fetcher, process.env) : null;
    if (!config) {
      if (cacheable) {
        debugLog(`git cache off: npm config unavailable ${dest}`);
      }
      stats.bypass += 1;
      return fetcher.extract(dest);
    }

    const key = {
      ...keyToolchain(npmVersion),
      resolved: opts.resolved,
      ignoreScripts: Boolean(opts.ignoreScripts),
      config,
    };
    const worker = ensureClient(opts);
    const umask = opts.umask;
    return (async () => {
      let source = 'clone';
      let reason = null;
      let answered = false;
      if (hosted) {
        const found = await worker.request({ op: 'git-lookup', key });
        answered = Boolean(found);
        const recorded = found && found.ok && Array.isArray(found.sources) ? found.sources : [];
        const probed = probedSources.get(fetcher.resolved);
        if (recorded.length && !probed) {
          stats.gitProbe += 1;
        }
        source = recorded.length
          ? probed ||
            (await probeHostedTarball(
              { fs, path, pacote, fallsBack: tarballFallsBack },
              fetcher,
              tarballUrl,
            ))
          : null;
        if (!found || !found.ok) {
          reason = found ? found.error : 'worker unavailable';
        } else if (!recorded.length) {
          reason = 'not-recorded';
        } else if (!source) {
          reason = 'probe failed';
        } else if (!recorded.includes(source)) {
          reason = `not-recorded for ${source}`;
          source = null;
        }
      }
      if (source) {
        const mutable = await needsMutableForProjectScripts(opts);
        const res = await worker.request({
          op: 'git-extract',
          key: { ...key, source },
          dest,
          mutable,
          umask,
        });
        answered = Boolean(res);
        if (res && res.ok && res.hit) {
          stats.gitHit += 1;
          recordStoreDest(dest);
          debugLog(`git hit (${res.source}${res.mutable ? ', mutable' : ''}, ${source}) ${dest}`);
          return {
            resolved: fetcher.resolved,
            integrity: res.integrity,
            from: fetcher.from,
          };
        }
        reason = res ? res.reason || res.error : 'worker unavailable';
      }
      stats.gitMiss += 1;
      debugLog(`git miss (${reason}) ${dest}`);
      clonedSpecs.delete(fetcher.spec);
      const result = await fetcher.extract(dest);
      const produced = clonedSpecs.has(fetcher.spec) || !hosted ? 'clone' : 'tarball';
      const integrity = pickSha512(result && result.integrity);
      if (answered && integrity && !worker.dead) {
        worker
          .request(
            { op: 'git-ingest', key: { ...key, source: produced }, integrity },
            { background: true },
          )
          .then((ingested) => {
            debugLog(
              `git ingest ${produced} ${ingested ? (ingested.ok ? `${ingested.ingested} recorded=${ingested.recorded}` : `failed: ${ingested.error}`) : 'skipped (worker unavailable)'} ${dest}`,
            );
          });
      }
      return result;
    })();
  }

  const extract = function npmReflinkExtract(spec, dest, opts) {
    const failures =
      opts && typeof opts === 'object' && typeof opts.resolved === 'string'
        ? failedGitPreparations.get(opts.resolved)
        : null;
    if (failures && failures.length > 0) {
      const err = failures.shift();
      if (failures.length === 0) {
        failedGitPreparations.delete(opts.resolved);
      }
      debugLog(`git prepare already failed, not repeated: ${dest}`);
      return Promise.reject(err);
    }
    if (
      gitCacheEnabled &&
      opts &&
      typeof opts === 'object' &&
      typeof opts.resolved === 'string' &&
      /^git(?:\+[a-z]+)?:\/\//.test(opts.resolved) &&
      typeof dest === 'string' &&
      path.isAbsolute(dest) &&
      !(client && client.dead)
    ) {
      return gitExtract(spec, dest, opts);
    }
    const integrity =
      typeof dest === 'string' && path.isAbsolute(dest) && opts && typeof opts === 'object'
        ? pickSha512(opts.integrity) ||
          (typeof opts.resolved === 'string' && linkedIntegrity.get(opts.resolved)) ||
          null
        : null;
    if (!integrity || (client && client.dead)) {
      stats.bypass += 1;
      const fetcher = !integrity ? bridgeableFetcher(spec, dest, opts) : null;
      if (!fetcher) {
        return originalExtract.apply(this, arguments);
      }
      return fetcher.extract(dest).then((result) => {
        try {
          bridgeExtracted(fetcher, dest, result, opts);
        } catch (err) {
          debugLog(`bridge skipped: ${err && err.message} ${dest}`);
        }
        return result;
      });
    }

    const fetcher = getFetcher(spec, opts);
    const byManifest = fetcher instanceof pacote.RegistryFetcher;
    if (
      (!byManifest && !(fetcher instanceof pacote.RemoteFetcher)) ||
      (byManifest && fetcher.resolved)
    ) {
      stats.bypass += 1;
      return originalExtract.apply(this, arguments);
    }

    ensureClient(opts);

    const self = this;
    const args = arguments;
    const umask = opts.umask;
    return (async () => {
      let manifestBins;
      let manifestKey;
      if (byManifest) {
        let manifest;
        try {
          manifest = await fetcher.manifest();
        } catch {
          stats.bypass += 1;
          return originalExtract.apply(self, args);
        }
        manifestBins = packageBinTargets(manifest);
        if (
          typeof fetcher.packumentUrl === 'string' &&
          manifest &&
          typeof manifest.version === 'string' &&
          manifest.version.length > 0
        ) {
          manifestKey = {
            packument: requestCacheUrl(fetcher.packumentUrl),
            version: manifest.version,
          };
        }
      }
      const mutable = await needsMutableForProjectScripts(opts);
      const prefetching = resolveInflight.get(integrity);
      if (prefetching) {
        await prefetching;
      }
      const res = await client.request({
        op: 'extract',
        integrity,
        dest,
        mutable,
        umask,
        ...(byManifest ? { manifestBins, ...(manifestKey ? { manifestKey } : {}) } : {}),
      });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        recordStoreDest(dest);
        if (resolvePrefetched.has(integrity)) {
          stats.prefetched += 1;
        }
        debugLog(`extract hit (${res.source}${res.mutable ? ', mutable' : ''}) ${dest}`);
        return {
          resolved: fetcher.resolved,
          integrity: fetcher.integrity && String(fetcher.integrity),
          from: fetcher.from,
        };
      }
      stats.miss += 1;
      debugLog(
        `extract miss (${res ? res.reason || res.error : 'worker unavailable'}) ${dest}`,
      );
      const result = await originalExtract.apply(self, args);
      if (res && res.ok && pickSha512(result && result.integrity) === integrity) {
        const ingested = await client.request(
          byManifest
            ? {
                op: 'ingest-cached',
                integrity,
                manifestBins,
                ...(manifestKey ? { manifestKey } : {}),
              }
            : { op: 'ingest', integrity, src: dest, umask },
        );
        debugLog(
          `ingest ${ingested ? ingested.ingested || `failed: ${ingested.error}` : 'skipped (worker unavailable)'} ${dest}`,
        );
      }
      return result;
    })();
  };
  extract.npmReflinkExtractHook = true;
  pacote.extract = extract;
  process.once('exit', () => {
    debugLog(
      `extract hook: hits=${stats.hit}${stats.prefetched ? ` (${stats.prefetched} prefetched)` : ''} misses=${stats.miss} bypassed=${stats.bypass}${stats.memo ? ` memos=${stats.memo}` : ''}${stats.bridge ? ` bridged=${stats.bridge}` : ''}${stats.gitHit || stats.gitMiss ? ` git-hits=${stats.gitHit} git-misses=${stats.gitMiss} git-probes=${stats.gitProbe}` : ''}`,
    );
    if (
      packumentIndex &&
      (packumentIndex.stats.hit ||
        packumentIndex.stats.miss ||
        packumentIndex.stats.fallback ||
        packumentIndex.stats.ingested)
    ) {
      debugLog(
        `packument index: hits=${packumentIndex.stats.hit} misses=${packumentIndex.stats.miss} fallbacks=${packumentIndex.stats.fallback}${packumentIndex.stats.ingested ? ` ingested=${packumentIndex.stats.ingested}` : ''}`,
      );
    }
  });
  debugLog('extract hook installed');
  return stats;
}
