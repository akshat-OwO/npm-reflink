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
  let clonesTrackedState = null;
  const ensureClonesTracked = () => {
    if (clonesTrackedState === null) {
      clonesTrackedState = gitCacheEnabled && trackGitClones(path, pacotePath, clonedSpecs);
    }
    return clonesTrackedState;
  };
  const tarballFallsBack = gitCacheEnabled ? gitTarballFallbackRule(fs, path, pacotePath) : null;
  const npmConfig = captureNpmConfig(path, npmDir);
  const npmQuestions =
    postResolve && mayUseNpmAnswer(postResolve) ? recordNpmQuestions(pacote) : null;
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
      if (
        process.env.NPM_REFLINK_HARDLINKS === '0' ||
        (fs.existsSync(path.join(resolved, 'node_modules')) &&
          (await needsMutableForProjectScripts(opts)))
      ) {
        await x.giveOwnFilesOnce(resolved, opts);
      }
    })();
    isolatedPrefixes.set(resolved, promise);
    return promise;
  }
  function treeNeedsNoIsolation(prefix) {
    isolatedPrefixes.set(path.resolve(prefix), Promise.resolve());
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
    ensureClonesTracked,
    tarballFallsBack,
    probedSources,
    recordStoreDest,
    clonedSpecs,
    gitCacheEnabled,
    originalExtract,
  });
  attachExtractClient(x);
  attachOwnFiles(x);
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
  const walk = (current, isRoot) => {
    for (const dirent of fs.readdirSync(current, { withFileTypes: true })) {
      if (isRoot && dirent.name === 'node_modules') {
        continue;
      }
      const full = path.join(current, dirent.name);
      if (dirent.isDirectory()) {
        walk(full, false);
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
  walk(dir, true);
  return detached;
}

function hasDacOverride(fs) {
  if (process.platform === 'linux') {
    try {
      const status = fs.readFileSync('/proc/self/status', 'utf8');
      const match = /^CapEff:\s*([0-9a-fA-F]+)/m.exec(status);
      if (match) {
        return (BigInt(`0x${match[1]}`) & 2n) !== 0n;
      }
    } catch {
    }
  }
  return typeof process.geteuid === 'function' && process.geteuid() === 0;
}

function isValidDepName(name) {
  if (!name || name.includes('\0') || name.includes('\\')) {
    return false;
  }
  const ok = (part) => part.length > 0 && part !== '.' && part !== '..';
  const slash = name.indexOf('/');
  if (slash === -1) {
    return ok(name);
  }
  const scope = name.slice(0, slash);
  const pkg = name.slice(slash + 1);
  return scope.startsWith('@') && scope.length > 1 && ok(scope) && !pkg.includes('/') && ok(pkg);
}

function detachScriptTargets(fs, path, cwd, scriptDirs, npmUmask) {
  let realCwd = path.resolve(cwd);
  try {
    realCwd = fs.realpathSync(realCwd);
  } catch {
  }
  const targets = new Set();
  const addTarget = (dir) => {
    try {
      const real = fs.realpathSync(dir);
      const rel = path.relative(realCwd, real);
      if (
        !rel ||
        rel.startsWith('..') ||
        path.isAbsolute(rel) ||
        !rel.split(path.sep).includes('node_modules')
      ) {
        return;
      }
      if (fs.lstatSync(real).isDirectory()) {
        targets.add(real);
      }
    } catch {
    }
  };
  for (const rawDir of scriptDirs) {
    addTarget(rawDir);
    let pkg;
    try {
      pkg = JSON.parse(fs.readFileSync(path.join(rawDir, 'package.json'), 'utf8'));
    } catch {
      continue;
    }
    const depNames = new Set();
    for (const field of [
      'dependencies',
      'optionalDependencies',
      'peerDependencies',
      'peerDependenciesMeta',
    ]) {
      if (pkg && pkg[field] && typeof pkg[field] === 'object') {
        for (const name of Object.keys(pkg[field])) {
          if (isValidDepName(name)) {
            depNames.add(name);
          }
        }
      }
    }
    let realFrom = path.resolve(rawDir);
    try {
      realFrom = fs.realpathSync(realFrom);
    } catch {
    }
    for (const name of depNames) {
      let cur = realFrom;
      while (true) {
        if (path.basename(cur) !== 'node_modules') {
          const candidate = path.join(cur, 'node_modules', name);
          try {
            const st = fs.lstatSync(candidate);
            if (st.isDirectory() || st.isSymbolicLink()) {
              addTarget(candidate);
            }
            break;
          } catch {
          }
        }
        if (cur === realCwd) {
          break;
        }
        const parent = path.dirname(cur);
        if (parent === cur) {
          break;
        }
        cur = parent;
      }
    }
  }
  let files = 0;
  for (const target of targets) {
    files += detachSharedFiles(fs, path, target, npmUmask);
  }
  return { dirs: targets.size, files };
}
