function wrapRegistryFetch(pk, fetchPaths) {
  const {
    restoreCompressedResponse,
    path,
    storeRoot,
    fs,
    state,
    enqueueIndex,
    crypto,
    makeIndexedCallbacks,
  } = pk;
  let fetchWrapped = false;
  for (const fetchPath of fetchPaths) {
    let origFetch;
    try {
      origFetch = require(fetchPath);
    } catch {
      continue;
    }
    if (typeof origFetch !== 'function') {
      continue;
    }
    if (origFetch.npmReflinkPackumentIndex) {
      fetchWrapped = true;
      continue;
    }
    const wrappedFetch = function npmReflinkRegFetch(uri, opts) {
      const promise = origFetch.apply(this, arguments);
      const isPackument = Boolean(
        opts && opts.headers && opts.headers['pacote-req-type'] === 'packument',
      );
      if (!isPackument) {
        return promise;
      }
      return promise.then((res) => {
        if (res && res[RAW_PACKUMENT] && !res[RUST_PACKUMENT_STORE]) {
          res = restoreCompressedResponse(res, pk.coldHelpers);
        }
        if (!res || !res.headers || typeof res.json !== 'function') {
          return res;
        }
        const status = res.headers.get('x-local-cache-status');
        const rawCache = res.headers.get('x-local-cache');
        if (!rawCache || !canLoadLaterPart()) {
          return res;
        }
        let cachePath;
        try {
          cachePath = decodeURIComponent(rawCache);
        } catch {
          return res;
        }
        if (status === 'hit' || status === 'stale' || status === 'revalidated') {
          const rawHash = res.headers.get('x-local-cache-hash');
          const rawKey = res.headers.get('x-local-cache-key');
          let cacheHash = null;
          let cacheKey = null;
          try {
            cacheHash = rawHash ? decodeURIComponent(rawHash) : null;
          } catch {
            cacheHash = null;
          }
          try {
            cacheKey = rawKey ? decodeURIComponent(rawKey) : null;
          } catch {
            cacheKey = null;
          }
          const sha512 = pickSha512(cacheHash);
          const hex = laterPart().sha512HexOf(sha512);
          if (!sha512 || !hex) {
            return res;
          }
          const indexPath = path.join(storeRoot, 'v2', 'packument', hex.slice(0, 2), hex.slice(2));
          const bodyPath = path.join(
            cachePath,
            'content-v2',
            'sha512',
            hex.slice(0, 2),
            hex.slice(2, 4),
            hex.slice(4),
          );
          const origJson = res.json.bind(res);
          res.json = async function npmReflinkPackumentJson() {
            const [indexResult, bodyStat] = await Promise.all([
              laterPart().readPackumentIndexFile(fs, indexPath),
              fs.promises.stat(bodyPath).catch(() => null),
            ]);
            if (indexResult.kind === 'missing') {
              state.stats.miss += 1;
              const full = await origJson();
              enqueueIndex(sha512, cachePath, false);
              return full;
            }
            if (
              indexResult.kind !== 'ok' ||
              !bodyStat ||
              !bodyStat.isFile() ||
              !laterPart().validatePackumentIndex(indexResult.data, sha512, bodyStat.size)
            ) {
              state.stats.fallback += 1;
              const full = await origJson();
              enqueueIndex(sha512, cachePath, true);
              return full;
            }
            if (
              typeof indexResult.mtimeMs === 'number' &&
              Date.now() - indexResult.mtimeMs > PACKUMENT_LRU_TOUCH_MS
            ) {
              const now = new Date();
              fs.promises.utimes(indexPath, now, now).catch(() => {});
            }
            state.stats.hit += 1;
            const rawLen = res.headers.get('content-length');
            return laterPart().createIndexedPackument({
              fs,
              crypto,
              index: indexResult.data,
              sha512,
              bodyPath,
              indexPath,
              contentLength: rawLen ? Number(rawLen) : null,
              ...makeIndexedCallbacks(sha512, cachePath, cacheKey, indexPath),
            });
          };
        } else if (
          !res[RUST_PACKUMENT_STORE] &&
          (status === 'miss' || status === 'updated') &&
          res.body &&
          typeof res.body.once === 'function'
        ) {
          let writtenIntegrity = null;
          res.body.once('integrity', (i) => {
            writtenIntegrity = pickSha512(String(i));
          });
          const origJson = res.json.bind(res);
          res.json = async function npmReflinkPackumentMissJson() {
            const full = await origJson();
            if (writtenIntegrity) {
              enqueueIndex(writtenIntegrity, cachePath, false);
            }
            return full;
          };
        }
        return res;
      });
    };
    Object.assign(wrappedFetch, origFetch);
    wrappedFetch.npmReflinkPackumentIndex = true;
    if (require.cache[fetchPath]) {
      require.cache[fetchPath].exports = wrappedFetch;
      fetchWrapped = true;
    }
  }
  return fetchWrapped;
}

function attachPackumentIndexRuntime(state, queueIndex, ingestRawPackument) {
  if (!state) {
    return;
  }
  state.queueIndex = queueIndex;
  state.ingestRawPackument = typeof ingestRawPackument === 'function' ? ingestRawPackument : null;
  if (state.pendingQueue.length > 0) {
    const queued = state.pendingQueue.splice(0);
    for (const [sha512, cachePath, force] of queued) {
      queueIndex(sha512, cachePath, force);
    }
  }
}
