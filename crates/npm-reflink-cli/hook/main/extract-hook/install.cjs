function installExtractHook(
  fs,
  path,
  npmDir,
  bin,
  npmVersion,
  probedSources = new Map(),
  startedAt = Date.now(),
  postResolve = null,
  rulesOutLinked = false,
) {
  fillNpmCompileCache(npmDir);
  findNpmModulesFaster(npmDir);
  loadRareModulesWhenUsed(npmDir);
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
  const npmQuestions =
    postResolve && postResolve.ifUnchanged && postResolve.ifUnchanged.confirmable
      ? recordNpmQuestions(pacote)
      : null;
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
  const x = {};
  x.client = null;
  x.projectMutablePromise = null;
  x.activeBuild = null;
  x.buildsRead = null;
  x.buildSessions = [];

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
      if (x.client && !x.client.dead) {
        await x.client.request({
          op: 'isolate-tree',
          cwd: resolved,
          umask: typeof opts.umask === 'number' ? opts.umask : undefined,
        });
      }
    })();
    isolatedPrefixes.set(resolved, promise);
    return promise;
  }
  function treeNeedsNoIsolation(prefix) {
    isolatedPrefixes.set(path.resolve(prefix), Promise.resolve());
  }

  const isolatedPackages = new Map();
  function isolatePackageOnce(prefix, dir, opts) {
    const resolvedDir = path.resolve(dir);
    if (!resolvedDir.split(path.sep).includes('node_modules')) {
      return Promise.resolve();
    }
    if (isolatedPackages.has(resolvedDir)) {
      return isolatedPackages.get(resolvedDir);
    }
    const promise = (async () => {
      if (!fs.existsSync(resolvedDir)) {
        return;
      }
      let cwd = path.resolve(prefix);
      let pkgDir = resolvedDir;
      if (!pkgDir.startsWith(`${cwd}${path.sep}`)) {
        cwd = fs.realpathSync(cwd);
        pkgDir = fs.realpathSync(pkgDir);
      }
      const umask = typeof opts.umask === 'number' ? opts.umask : undefined;
      let failure = 'worker unavailable';
      try {
        ensureClient(opts);
        if (x.client && !x.client.dead) {
          const res = await x.client.request({ op: 'isolate-package', cwd, dir: pkgDir, umask });
          if (res && res.ok) {
            if (res.isolated) {
              debugLog(`isolated hardlinked package before its scripts: ${pkgDir}`);
            }
            return;
          }
          failure = res ? res.error : 'no answer';
        }
      } catch (err) {
        failure = err && err.message;
      }
      const detached = detachSharedFiles(fs, path, pkgDir, umask);
      debugLog(`isolate-package failed for ${pkgDir} (${failure}); detached ${detached} files`);
    })();
    isolatedPackages.set(resolvedDir, promise);
    return promise;
  }

  let arboristLib = null;
  let rebuildUnloaded = false;
  x.reifyInterrupted = null;
  try {
    arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    rebuildUnloaded = !require.cache[path.join(arboristLib, 'arborist', 'rebuild.js')];
  } catch {
  }
  Object.assign(x, {
    npmDir,
    arboristLib,
    path,
    npmConfig,
    npmQuestions,
    isolateTreeOnce,
    treeNeedsNoIsolation,
    isolatePackageOnce,
    rebuildUnloaded,
    storeExtractedDirs,
    fs,
    postResolve,
    resolveDownloading,
    resolveLookups,
    resolveInflight,
    spawn,
    bin,
    extractedIntegrity,
    pacote,
    stats,
    resolvePrefetched,
    startedAt,
    npmVersion,
    linkedIntegrity,
    pendingResolutions,
    getFetcher,
    packumentIndex,
    clonesTracked,
    tarballFallsBack,
    probedSources,
    recordStoreDest,
    clonedSpecs,
    gitCacheEnabled,
    originalExtract,
  });
  attachExtractClient(x);
  const { needsMutableForProjectScripts, ensureClient } = x;
  x.runScriptHooked = patchRunScript(x);
  patchBinLinksFixBin(x);
  if (!rulesOutLinked) {
    preloadIsolatedReifier(fs, path, npmDir);
  }
  patchCreateIsolatedTree(npmDir, linkedIntegrity);
  patchArboristReify(x);
  patchArboristBuildIdealTree(x);
  interruptReifyAtOnce(x);
  patchArboristRebuild(x);
  x.attachIndex();
  attachGitExtract(x);
  installPacoteExtract(x);
  return stats;
}

function detachSharedFiles(fs, path, dir, npmUmask) {
  const mask = typeof npmUmask === 'number' ? npmUmask & 0o777 : 0o022;
  let detached = 0;
  let attempt = 0;
  const walk = (current) => {
    for (const dirent of fs.readdirSync(current, { withFileTypes: true })) {
      if (dirent.name === 'node_modules') {
        continue;
      }
      const full = path.join(current, dirent.name);
      if (dirent.isDirectory()) {
        walk(full);
        continue;
      }
      if (!dirent.isFile()) {
        continue;
      }
      const stat = fs.lstatSync(full);
      if (stat.nlink < 2) {
        continue;
      }
      let tmp = null;
      while (tmp === null) {
        const candidate = path.join(current, `.npm-reflink-iso-${process.pid}-${attempt}`);
        attempt += 1;
        try {
          fs.copyFileSync(full, candidate, fs.constants.COPYFILE_EXCL);
          tmp = candidate;
        } catch (err) {
          if (!err || err.code !== 'EEXIST') {
            throw err;
          }
        }
      }
      try {
        fs.chmodSync(tmp, ((0o666 | (stat.mode & 0o111)) & ~mask) | 0o600);
        fs.renameSync(tmp, full);
      } catch (err) {
        fs.rmSync(tmp, { force: true });
        throw err;
      }
      detached += 1;
    }
  };
  walk(dir);
  return detached;
}
