function patchArboristRebuild(x) {
  const {
    runScriptHooked,
    npmDir,
    fs,
    path,
    npmConfig,
    arboristLib,
    npmVersion,
    linkedIntegrity,
    extractedIntegrity,
    pendingResolutions,
    settleAll,
    ensureClient,
  } = x;
  const buildCacheEnabled = process.env.NPM_REFLINK_BUILD_CACHE !== '0' && runScriptHooked;
  if (process.env.NPM_REFLINK_BUILD_CACHE !== '0' && !runScriptHooked) {
    debugLog("build cache off on npm's path: Arborist's run-script can't be wrapped");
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
  const savesDuringReify = buildCacheEnabled && saveBuildsDuringReify(x, proto);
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
  const nodeHasDepScripts = (node, opts) => {
    if (
      !node ||
      node.isLink ||
      node.isWorkspace ||
      node.isProjectRoot ||
      node.isRoot ||
      typeof node.path !== 'string' ||
      (node.inBundle && opts.rebuildBundle === false)
    ) {
      return false;
    }
    const pkg = node.package || {};
    const scripts = pkg.scripts || {};
    const hasScript =
      Boolean(node.hasInstallScript) ||
      Boolean(scripts.preinstall || scripts.install || scripts.postinstall);
    if (!hasScript) {
      if (pkg.gypfile === false) {
        return false;
      }
      try {
        if (!fs.statSync(path.join(node.path, 'binding.gyp')).isFile()) {
          return false;
        }
      } catch {
        return false;
      }
    }
    const scriptGate = ctx.scriptGate();
    return !scriptGate || scriptGate(node, opts);
  };
  const isolatePendingNodes = async (arb, nodes, hitDirs) => {
    const opts = (arb && arb.options) || {};
    if (opts.dryRun || opts.packageLockOnly || opts.global || opts.ignoreScripts) {
      return;
    }
    if (!Array.isArray(nodes) || nodes.length === 0) {
      return;
    }
    const dirs = [];
    for (const node of nodes) {
      if (!nodeHasDepScripts(node, opts)) {
        continue;
      }
      const resolved = path.resolve(node.path);
      if (hitDirs && hitDirs.has(resolved)) {
        continue;
      }
      dirs.push(resolved);
    }
    if (dirs.length === 0) {
      return;
    }
    const prefix = path.resolve((typeof arb.path === 'string' && arb.path) || process.cwd());
    await x.isolateForScripts(prefix, dirs, opts);
  };
  const wrappedRebuild = async function npmReflinkRebuild(options = {}) {
    let session = null;
    let args = options;
    let nodes = null;
    if (options && options.nodes && typeof options.nodes[Symbol.iterator] === 'function') {
      nodes = Array.isArray(options.nodes) ? options.nodes : [...options.nodes];
      args = nodes === options.nodes ? options : { ...options, nodes };
    }
    if (
      buildCacheEnabled &&
      !x.activeBuild &&
      options &&
      options.handleOptionalFailure === true &&
      nodes
    ) {
      try {
        if (
          pendingResolutions.size > 0 &&
          !buildCacheOff(this) &&
          nodes.some(mayRunBuildScripts)
        ) {
          const started = Date.now();
          const waiting = pendingResolutions.size;
          await x.client.hold(() => settleAll(pendingResolutions));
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
    const prefix = path.resolve((typeof this.path === 'string' && this.path) || process.cwd());
    const opts = this.options || {};
    if (!session) {
      await isolatePendingNodes(this, nodes, null);
      try {
        return await originalRebuild.call(this, args);
      } finally {
        if (!x.activeArborist) {
          await x.renewOwnFiles(prefix, opts);
        }
      }
    }
    const quietly = async (what, task) => {
      try {
        await task();
      } catch (err) {
        debugLog(`build ${what} failed: ${err && err.message}`);
      }
    };
    x.activeBuild = session;
    x.buildSessions.push(session);
    try {
      await quietly('restore', () => session.serve());
      await isolatePendingNodes(this, nodes, session.hitDirs);
      const result = await originalRebuild.call(this, args);
      x.buildsRead = quietly('save', () => session.save());
      session.checkHits();
      return result;
    } finally {
      x.activeBuild = null;
      if (!savesDuringReify) {
        await buildsPublished(x);
      }
      if (!x.activeArborist) {
        await x.renewOwnFiles(prefix, opts);
      }
    }
  };
  wrappedRebuild.npmReflinkRebuildHook = true;
  proto.rebuild = wrappedRebuild;
}

async function buildsPublished(x) {
  await x.buildsRead;
  for (const session of x.buildSessions.splice(0)) {
    await session.published();
    session.report();
  }
}

function saveBuildsDuringReify(x, proto) {
  const undoBuild = Symbol.for('rollbackMoveBackRetiredUnchanged');
  const removeTrash = Symbol.for('removeTrash');
  const { reify, [undoBuild]: originalUndo, [removeTrash]: originalRemoveTrash } = proto;
  if ([reify, originalUndo, originalRemoveTrash].some((method) => typeof method !== 'function')) {
    return false;
  }
  proto[undoBuild] = async function npmReflinkUndoBuild(...args) {
    await x.buildsRead;
    return originalUndo.apply(this, args);
  };
  proto[removeTrash] = async function npmReflinkRemoveTrash(...args) {
    const trash = this[Symbol.for('trashList')];
    if (!(trash instanceof Set) || x.buildSessions.some((session) => session.overlaps(trash))) {
      await x.buildsRead;
    }
    return originalRemoveTrash.apply(this, args);
  };
  proto.reify = async function npmReflinkSavingReify(...args) {
    try {
      return await reify.apply(this, args);
    } finally {
      await buildsPublished(x);
    }
  };
  proto.reify.npmReflinkReifyHook = true;
  return true;
}
