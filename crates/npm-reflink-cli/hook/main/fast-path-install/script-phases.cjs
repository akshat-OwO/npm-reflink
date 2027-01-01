function npmScriptConcurrency(path, npmDir, foregroundScripts) {
  if (foregroundScripts) {
    return 1;
  }
  const os = require('node:os');
  const cpus =
    typeof os.availableParallelism === 'function'
      ? os.availableParallelism()
      : os.cpus().length;
  let major = 2;
  try {
    const pkgPath = require.resolve('promise-call-limit/package.json', { paths: [npmDir] });
    major = Number.parseInt(String(require(pkgPath).version).split('.')[0], 10) || major;
  } catch (err) {
    debugLog(`scripts: promise-call-limit unresolved (${err && err.message})`);
  }
  return Math.max(1, major < 2 ? cpus : cpus - 1);
}

function scriptPhaseBatches(scriptPlan, binPhases) {
  const cuts = new Set(binPhases.map((phase) => phase.before));
  const batches = [];
  for (const [index, item] of scriptPlan.entries()) {
    const prev = scriptPlan[index - 1];
    const startsBatch =
      index === 0 ||
      cuts.has(index) ||
      prev.event !== item.event ||
      Boolean(prev.linksPass) !== Boolean(item.linksPass);
    if (startsBatch) {
      batches.push({ start: index, items: [] });
    }
    batches[batches.length - 1].items.push(item);
  }
  return batches;
}

async function runScriptsLimited(items, limit, start, onOtherFailures) {
  let next = 0;
  let failure = null;
  const others = [];
  const worker = async () => {
    while (failure === null && next < items.length) {
      const index = next;
      next += 1;
      try {
        await start(items[index]);
      } catch (err) {
        if (failure === null) {
          failure = { err };
        } else {
          others[index] = err;
        }
      }
    }
  };
  const workers = [];
  for (let i = 0; i < Math.min(limit, items.length); i += 1) {
    workers.push(worker());
  }
  await Promise.all(workers);
  if (failure !== null) {
    onOtherFailures(others.filter(Boolean));
    throw failure.err;
  }
}

async function runPlannedScripts(scriptPlan, binPhases, opts) {
  const { limit, trashedLocations, isBuilt, linkBins, saveBuilds, run } = opts;
  const { onOptionalFailure, onOtherFailures, onSkipped } = opts;
  let nextBinPhase = 0;
  const linkBinPhasesBefore = (upTo) => {
    while (nextBinPhase < binPhases.length && binPhases[nextBinPhase].before <= upTo) {
      linkBins(binPhases[nextBinPhase]);
      nextBinPhase += 1;
    }
  };
  let buildSaved = !saveBuilds;
  for (const batch of scriptPhaseBatches(scriptPlan, binPhases)) {
    linkBinPhasesBefore(batch.start);
    if (!buildSaved && batch.items.some((item) => item.isWorkspace)) {
      buildSaved = true;
      const unbuilt = new Set(trashedLocations);
      for (const item of scriptPlan.slice(batch.start)) {
        if (!item.isWorkspace) {
          unbuilt.add(item.location);
        }
      }
      await saveBuilds(unbuilt);
    }
    const queue = batch.items.filter((item) => !isBuilt(item));
    const start = async (item) => {
      if (trashedLocations.has(item.location)) {
        onSkipped(item);
        return;
      }
      try {
        await run(item);
      } catch (err) {
        if (!item.optional) {
          throw err;
        }
        onOptionalFailure(item, err);
      }
    };
    await runScriptsLimited(queue, limit, start, onOtherFailures);
  }
  linkBinPhasesBefore(Infinity);
  if (!buildSaved) {
    saveBuilds(trashedLocations);
  }
}

function trashFailedOptional(item, where, path, log, trashed) {
  const toTrash =
    Array.isArray(item.optionalRemovePaths) && item.optionalRemovePaths.length > 0
      ? item.optionalRemovePaths
      : [item.location];
  for (const loc of toTrash) {
    log.verbose('reify', 'failed optional dependency', path.resolve(where, loc));
    trashed.locations.add(loc);
  }
  for (const loc of item.optionalRemoveUncountedPaths || []) {
    trashed.uncounted.add(loc);
  }
  for (const binRel of item.optionalRemoveBins || []) {
    trashed.bins.add(binRel);
  }
}

function dependencyScriptEnv(item, pkgDir, where, path) {
  const env = {
    npm_package_json: path.join(pkgDir, 'package.json'),
    npm_package_optional: boolEnv(item.optional),
    npm_package_dev: boolEnv(item.dev),
    npm_package_peer: boolEnv(item.peer),
    npm_package_dev_optional: boolEnv(item.devOptional && !item.dev && !item.optional),
    npm_package_resolved: item.resolvedUnset ? undefined : (item.resolved ?? null),
    npm_package_integrity: item.integrity ?? null,
  };
  if (typeof item.nodePath === 'string' && item.nodePath !== '') {
    env.NODE_PATH = [path.resolve(where, item.nodePath), process.env.NODE_PATH]
      .filter(Boolean)
      .join(path.delimiter);
  }
  return env;
}

function requireManifestReader(npmDir) {
  const from = { paths: [npmDir] };
  try {
    const readJson = require(require.resolve('read-package-json-fast', from));
    return (path, dir) => readJson(path.join(dir, 'package.json'));
  } catch {
    const PackageJson = require(require.resolve('@npmcli/package-json', from));
    return async (path, dir) => (await PackageJson.normalize(dir)).content;
  }
}

async function readLinkedPackage(h, dir) {
  const { fs, path, npmDir } = h;
  try {
    return await requireManifestReader(npmDir)(path, dir);
  } catch {
    return readScriptPackage(fs, path, dir);
  }
}

async function packagesBeforeScripts(h, where, items) {
  const packages = new Map();
  for (const item of items) {
    if (!packages.has(item.cwdRel)) {
      packages.set(item.cwdRel, await packageForScript(h, item, where));
    }
  }
  return packages;
}

function packageForScript(h, item, where) {
  const { fs, path, npmDir } = h;
  if (item.bundledManifestDir) {
    return readLinkedPackage(h, item.bundledManifestDir);
  }
  if (item.cwdRel === '') {
    return readRootPackage(npmDir, where);
  }
  const pkgDir = path.resolve(where, item.cwdRel);
  if (!item.manifest) {
    return readLinkedPackage(h, pkgDir);
  }
  const { scripts, gypfile } = readScriptPackage(fs, path, pkgDir);
  const { name, version } = item.manifest;
  const id = name && version ? { _id: `${name}@${version}` } : {};
  return { ...item.manifest, ...id, scripts, gypfile };
}

function readScriptPackage(fs, path, pkgDir) {
  let pkg;
  try {
    pkg = readLifecycleManifest(fs, path, pkgDir);
  } catch {
    pkg = {};
  }
  if (!pkg._id && pkg.name && pkg.version) {
    pkg._id = `${pkg.name}@${pkg.version}`;
  }
  return pkg;
}
