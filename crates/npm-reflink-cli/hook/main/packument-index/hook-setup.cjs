const RAW_PACKUMENT = Symbol('npmReflinkRawPackument');
const RUST_PACKUMENT_STORE = Symbol('npmReflinkRustPackumentStore');

let packumentIndexState = null;

function installPackumentIndexHook(fs, path, npmDir) {
  if (process.env.NPM_REFLINK_PACKUMENT_INDEX === '0') {
    return null;
  }
  if (packumentIndexState) {
    return packumentIndexState;
  }
  const storeRoot = storeRootOf(path);
  if (!storeRoot) {
    return null;
  }
  let pacoteDir;
  try {
    pacoteDir = path.dirname(require.resolve('pacote', { paths: [npmDir] }));
  } catch {
    return null;
  }
  const searchPaths = [pacoteDir, npmDir];
  const resolveAll = (modName) => {
    const out = new Set();
    for (const base of searchPaths) {
      try {
        out.add(require.resolve(modName, { paths: [base] }));
      } catch {
      }
    }
    return [...out];
  };

  const pickPaths = resolveAll('npm-pick-manifest');
  const fetchPaths = resolveAll('npm-registry-fetch');
  if (pickPaths.length === 0 || fetchPaths.length === 0) {
    return null;
  }
  let normalizeBin = null;
  try {
    normalizeBin = require(
      require.resolve('npm-normalize-package-bin', {
        paths: [path.dirname(pickPaths[0]), npmDir],
      }),
    );
  } catch {
    return null;
  }
  if (typeof normalizeBin !== 'function') {
    return null;
  }

  const crypto = require('node:crypto');
  const state = {
    stats: { hit: 0, miss: 0, fallback: 0, ingested: 0 },
    queueIndex: null,
    ingestRawPackument: null,
    queued: new Map(),
    pendingQueue: [],
  };

  const enqueueIndex = (sha512, cachePath, force) => {
    const prev = state.queued.get(sha512);
    if (prev === true || (prev === false && !force)) {
      return;
    }
    state.queued.set(sha512, Boolean(force));
    if (state.queueIndex) {
      state.queueIndex(sha512, cachePath, Boolean(force));
    } else {
      state.pendingQueue.push([sha512, cachePath, Boolean(force)]);
    }
  };

  const makeIndexedCallbacks = (sha512, cachePath, cacheKey, indexPath) => ({
    onFallback: () => {
      state.stats.fallback += 1;
      enqueueIndex(sha512, cachePath, true);
    },
    onCorruptBody: (errCode) => {
      state.stats.fallback += 1;
      try {
        fs.unlinkSync(indexPath);
      } catch {
      }
      if ((errCode === 'ENOENT' || errCode === 'EINTEGRITY') && cacheKey) {
        try {
          const keyHash = crypto.createHash('sha256').update(cacheKey).digest('hex');
          const bucketPath = path.join(
            cachePath,
            'index-v5',
            keyHash.slice(0, 2),
            keyHash.slice(2, 4),
            keyHash.slice(4),
          );
          fs.rmSync(bucketPath, { recursive: true, force: true });
        } catch {
        }
      }
    },
  });
  const pk = {
    path,
    npmDir,
    state,
    enqueueIndex,
    fs,
    crypto,
    makeIndexedCallbacks,
    normalizeBin,
    storeRoot,
  };
  packumentResponseHelpers(pk);
  installColdPackumentIngest(pk, fetchPaths);
  if (!wrapPickManifest(pk, pickPaths) || !wrapRegistryFetch(pk, fetchPaths)) {
    return null;
  }

  packumentIndexState = state;
  debugLog('packument index hook installed');
  return state;
}
