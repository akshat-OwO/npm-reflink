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

  const RAW_PACKUMENT = Symbol('npmReflinkRawPackument');
  const RUST_PACKUMENT_STORE = Symbol('npmReflinkRustPackumentStore');
  const KEEP_CACHE_REQ_HEADERS = [
    'accept-charset',
    'accept-encoding',
    'accept-language',
    'accept',
    'cache-control',
  ];
  const KEEP_CACHE_RES_HEADERS = [
    'cache-control',
    'content-encoding',
    'content-language',
    'content-type',
    'date',
    'etag',
    'expires',
    'last-modified',
    'link',
    'location',
    'pragma',
    'vary',
  ];
  const buildCacheMetadata = (request, response, options) => {
    const metadata = {
      time: Date.now(),
      url: request.url,
      reqHeaders: {},
      resHeaders: {},
      options: {
        compress: options.compress != null ? options.compress : request.compress,
      },
    };
    if (response.status !== 200 && response.status !== 304) {
      metadata.status = response.status;
    }
    for (const name of KEEP_CACHE_REQ_HEADERS) {
      if (request.headers.has(name)) {
        metadata.reqHeaders[name] = request.headers.get(name);
      }
    }
    const host = request.headers.get('host');
    try {
      const parsedUrl = new URL(request.url);
      if (host && parsedUrl.host !== host) {
        metadata.reqHeaders.host = host;
      }
    } catch {
    }
    if (response.headers.has('vary')) {
      const vary = response.headers.get('vary');
      if (vary !== '*') {
        for (const name of vary.trim().toLowerCase().split(/\s*,\s*/)) {
          if (request.headers.has(name)) {
            metadata.reqHeaders[name] = request.headers.get(name);
          }
        }
      }
    }
    for (const name of KEEP_CACHE_RES_HEADERS) {
      if (response.headers.has(name)) {
        metadata.resHeaders[name] = response.headers.get(name);
      }
    }
    if (Array.isArray(options.cacheAdditionalHeaders)) {
      for (const name of options.cacheAdditionalHeaders) {
        if (response.headers.has(name)) {
          metadata.resHeaders[name] = response.headers.get(name);
        }
      }
    }
    return metadata;
  };

  let coldHelpers = null;
  let coldSeq = 0;
  const createdTmpDirs = new Set();

  const responseInitFrom = (res) => ({
    url: res.url,
    status: res.status,
    statusText: res.statusText,
    headers: res.headers,
    size: res.size,
    timeout: res.timeout,
    counter: res.redirected ? 1 : 0,
    trailer: res.trailer,
  });

  const decodeMinipassResponse = (res, helpers) => {
    if (!res || !res.body || !helpers || res.status === 204 || res.status === 304) {
      return res;
    }
    const codings = res.headers ? res.headers.get('content-encoding') : null;
    if (codings === null) {
      return res;
    }
    if (codings === 'gzip' || codings === 'x-gzip') {
      const unzip = new helpers.minizlib.Gunzip({
        flush: helpers.minizlib.constants.Z_SYNC_FLUSH,
        finishFlush: helpers.minizlib.constants.Z_SYNC_FLUSH,
      });
      res.body.on('error', (er) => unzip.emit('error', er));
      return new helpers.origMpFetch.Response(res.body.pipe(unzip), responseInitFrom(res));
    }
    if (codings === 'deflate' || codings === 'x-deflate') {
      return new Promise((resolve) => {
        let settled = false;
        res.body.once('data', (chunk) => {
          if (settled) {
            return;
          }
          settled = true;
          const dec =
            (chunk[0] & 0x0f) === 0x08
              ? new helpers.minizlib.Inflate()
              : new helpers.minizlib.InflateRaw();
          res.body.on('error', (er) => dec.emit('error', er));
          dec.write(chunk);
          res.body.pipe(dec);
          resolve(new helpers.origMpFetch.Response(dec, responseInitFrom(res)));
        });
        res.body.once('end', () => {
          if (!settled) {
            settled = true;
            resolve(res);
          }
        });
        res.body.once('error', (er) => {
          if (!settled) {
            settled = true;
            const errBody = new helpers.Minipass();
            errBody.once('resume', () => errBody.emit('error', er));
            resolve(new helpers.origMpFetch.Response(errBody, responseInitFrom(res)));
          }
        });
      });
    }
    if (codings === 'br') {
      const dec = new helpers.minizlib.BrotliDecompress();
      res.body.on('error', (er) => dec.emit('error', er));
      return new helpers.origMpFetch.Response(res.body.pipe(dec), responseInitFrom(res));
    }
    return res;
  };

  const restoreCompressedResponse = (res, helpers) => {
    const rawInfo = res && res[RAW_PACKUMENT];
    if (!rawInfo || !helpers) {
      return res;
    }
    delete res[RAW_PACKUMENT];
    return decodeMinipassResponse(res, helpers);
  };

  try {
    const fetchBase = path.dirname(fetchPaths[0]);
    const mfhPath = require.resolve('make-fetch-happen', { paths: [fetchBase, npmDir] });
    const mfhDir = path.dirname(mfhPath);
    const mpFetchPath = require.resolve('minipass-fetch', { paths: [mfhDir, fetchBase, npmDir] });
    const cacachePath = require.resolve('cacache', { paths: [mfhDir, fetchBase, npmDir] });
    const minizlibPath = require.resolve('minizlib', {
      paths: [path.dirname(mpFetchPath), mfhDir, npmDir],
    });
    const minipassPath = require.resolve('minipass', {
      paths: [mfhDir, path.dirname(mpFetchPath), npmDir],
    });
    const mpFlushPath = require.resolve('minipass-flush', { paths: [mfhDir, npmDir] });
    const entryPath = path.join(mfhDir, 'cache', 'entry.js');
    const policyPath = path.join(mfhDir, 'cache', 'policy.js');
    const pipelinePath = path.join(mfhDir, 'pipeline.js');

    const origMpFetch = require(mpFetchPath);
    const cacacheMod = require(cacachePath);
    const minizlibMod = require(minizlibPath);
    const { Minipass } = require(minipassPath);
    const MinipassFlush = require(mpFlushPath);
    const CachePolicy = require(policyPath);
    const CachingMinipassPipeline = require(pipelinePath);

    const helpers = {
      origMpFetch,
      cacacheMod,
      minizlib: minizlibMod,
      Minipass,
      MinipassFlush,
      CachePolicy,
      CachingMinipassPipeline,
    };

    const isDefaultSha512 = (algos) =>
      !algos || (Array.isArray(algos) && algos.length === 1 && algos[0] === 'sha512');

    if (
      typeof origMpFetch === 'function' &&
      typeof origMpFetch.Headers === 'function' &&
      typeof origMpFetch.Response === 'function' &&
      typeof origMpFetch.FetchError === 'function' &&
      typeof cacacheMod.put === 'function' &&
      typeof cacacheMod.put.stream === 'function' &&
      cacacheMod.index &&
      typeof cacacheMod.index.insert === 'function' &&
      typeof CachePolicy.storable === 'function'
    ) {
      if (!origMpFetch.npmReflinkColdPackument) {
        const wrappedMpFetch = function npmReflinkMinipassFetch(req, opts) {
          const eligible =
            Boolean(state.ingestRawPackument) &&
            req &&
            typeof req === 'object' &&
            req.headers &&
            typeof req.headers.get === 'function' &&
            req.method === 'GET' &&
            req.compress === true &&
            req.headers.get('pacote-req-type') === 'packument' &&
            opts &&
            typeof opts.cachePath === 'string' &&
            opts.cachePath.length > 0 &&
            !opts.integrity &&
            isDefaultSha512(opts.algorithms) &&
            CachePolicy.storable(req, opts);
          if (!eligible) {
            return origMpFetch.apply(this, arguments);
          }
          const nextHeaders = new origMpFetch.Headers(req.headers);
          if (!nextHeaders.has('accept-encoding')) {
            nextHeaders.set('accept-encoding', 'gzip,deflate');
          }
          const nextOpts = { ...opts, headers: nextHeaders, compress: false };
          return origMpFetch.call(this, req, nextOpts).then((res) => {
            if (!res || !res.body) {
              return res;
            }
            if (res.status === 200) {
              const codings = res.headers ? res.headers.get('content-encoding') : null;
              if (
                codings === null ||
                codings === 'gzip' ||
                codings === 'x-gzip' ||
                (codings !== 'deflate' && codings !== 'x-deflate' && codings !== 'br')
              ) {
                res[RAW_PACKUMENT] = {
                  encoding: codings === 'gzip' || codings === 'x-gzip' ? codings : 'identity',
                  rawBody: res.body,
                };
                return res;
              }
            }
            return decodeMinipassResponse(res, helpers);
          });
        };
        Object.assign(wrappedMpFetch, origMpFetch);
        wrappedMpFetch.npmReflinkColdPackument = true;
        if (require.cache[mpFetchPath]) {
          require.cache[mpFetchPath].exports = wrappedMpFetch;
        }
      }

      const CacheEntry = require(entryPath);
      if (
        CacheEntry &&
        CacheEntry.prototype &&
        typeof CacheEntry.prototype.store === 'function' &&
        !CacheEntry.prototype.store.npmReflinkColdPackument
      ) {
        const origStore = CacheEntry.prototype.store;
        CacheEntry.prototype.store = async function npmReflinkCacheEntryStore(status) {
          const rawInfo = this.response && this.response[RAW_PACKUMENT];
          if (
            !rawInfo ||
            !state.ingestRawPackument ||
            !isDefaultSha512(this.options && this.options.algorithms) ||
            this.request.method !== 'GET' ||
            this.response.status !== 200 ||
            !this.policy.storable()
          ) {
            if (rawInfo) {
              const restored = restoreCompressedResponse(this.response, helpers);
              const freshEntry = new this.constructor({
                request: this.request,
                response: restored,
                options: this.options,
              });
              return origStore.call(freshEntry, status);
            }
            return origStore.call(this, status);
          }

          delete this.response[RAW_PACKUMENT];
          const metadata = buildCacheMetadata(this.request, this.response, this.options);
          const cachePath = this.options.cachePath;
          const cacheKey = this.key;
          const rawBody = rawInfo.rawBody;
          const encoding = rawInfo.encoding;
          const respUrl = this.response.url;
          const respTimeout = this.response.timeout || 0;
          const cacheSizeHeader = this.response.headers.get('content-length');
          const cacheOpts = {
            algorithms: this.options.algorithms,
            metadata,
            size: cacheSizeHeader,
            integrity: this.options.integrity,
          };

          this.response.headers.set('x-local-cache', encodeURIComponent(cachePath));
          this.response.headers.set('x-local-cache-key', encodeURIComponent(cacheKey));
          this.response.headers.set('x-local-cache-mode', 'stream');
          this.response.headers.set('x-local-cache-status', status);
          this.response.headers.set('x-local-cache-time', new Date().toISOString());

          let bodyClaimed = false;
          let rawError = null;
          rawBody.on('error', (er) => {
            if (!rawError) {
              rawError = er;
            }
          });

          let cacheWriteResolve;
          let cacheWriteReject;
          const cacheWritePromise = new Promise((resolve, reject) => {
            cacheWriteResolve = resolve;
            cacheWriteReject = reject;
          }).catch((err) => {
            fallbackBody.emit('error', err);
          });
          const fallbackBody = new CachingMinipassPipeline(
            { events: ['integrity', 'size'] },
            new MinipassFlush({
              flush() {
                return cacheWritePromise;
              },
            }),
          );
          fallbackBody.hasIntegrityEmitter = true;

          const onFallbackResume = () => {
            if (bodyClaimed) {
              return;
            }
            bodyClaimed = true;
            if (rawError) {
              fallbackBody.emit('error', rawError);
              return;
            }
            const decoded =
              encoding === 'gzip' || encoding === 'x-gzip'
                ? (() => {
                    const unzip = new minizlibMod.Gunzip({
                      flush: minizlibMod.constants.Z_SYNC_FLUSH,
                      finishFlush: minizlibMod.constants.Z_SYNC_FLUSH,
                    });
                    rawBody.on('error', (er) => unzip.emit('error', er));
                    return rawBody.pipe(unzip);
                  })()
                : rawBody;
            const tee = new Minipass();
            const cacheStream = cacacheMod.put.stream(cachePath, cacheKey, cacheOpts);
            cacheStream.on('integrity', (i) => fallbackBody.emit('integrity', i));
            cacheStream.on('size', (s) => fallbackBody.emit('size', s));
            tee.pipe(cacheStream);
            cacheStream.promise().then(cacheWriteResolve, cacheWriteReject);
            fallbackBody.unshift(tee);
            fallbackBody.unshift(decoded);
          };
          fallbackBody.once('resume', onFallbackResume);
          fallbackBody.once('end', () => fallbackBody.removeListener('resume', onFallbackResume));

          const res = new origMpFetch.Response(fallbackBody, {
            url: respUrl,
            status: this.response.status,
            headers: this.response.headers,
            counter: this.options.counter,
            timeout: respTimeout,
          });
          res[RUST_PACKUMENT_STORE] = true;

          const parseJsonOrThrow = (text) => {
            try {
              return JSON.parse(text);
            } catch (er) {
              throw new origMpFetch.FetchError(
                `invalid json response body at ${respUrl} reason: ${er.message}`,
                'invalid-json',
              );
            }
          };

          const jsFallbackFromRawBuf = async (rawBuf) => {
            let uncompressed = rawBuf;
            if (encoding === 'gzip' || encoding === 'x-gzip') {
              try {
                uncompressed = await new Promise((resolve, reject) => {
                  const unzip = new minizlibMod.Gunzip({
                    flush: minizlibMod.constants.Z_SYNC_FLUSH,
                    finishFlush: minizlibMod.constants.Z_SYNC_FLUSH,
                  });
                  unzip.on('error', reject);
                  unzip.concat().then(resolve, reject);
                  unzip.end(rawBuf);
                });
              } catch (er) {
                throw new origMpFetch.FetchError(
                  `Invalid response body while trying to fetch ${respUrl}: ${er.message}`,
                  'system',
                  er,
                );
              }
            }
            try {
              const written = await cacacheMod.put(cachePath, cacheKey, uncompressed, {
                algorithms: this.options.algorithms,
                metadata,
                size: uncompressed.length,
              });
              const sha512 = pickSha512(written && String(written));
              if (sha512) {
                enqueueIndex(sha512, cachePath, false);
              }
            } catch {
            }
            return parseJsonOrThrow(uncompressed.toString('utf8'));
          };

          res.json = async function npmReflinkRustColdJson() {
            if (bodyClaimed || res.bodyUsed) {
              throw new TypeError(`body used already for: ${respUrl}`);
            }
            bodyClaimed = true;
            fallbackBody.removeListener('resume', onFallbackResume);
            if (rawError) {
              if (rawError.name === 'AbortError' || rawError.name === 'FetchError') {
                throw rawError;
              }
              throw new origMpFetch.FetchError(
                `Invalid response while trying to fetch ${respUrl}: ${rawError.message}`,
                'system',
                rawError,
              );
            }

            let resTimer = null;
            if (respTimeout > 0 && rawBody.writable) {
              resTimer = setTimeout(() => {
                rawBody.emit(
                  'error',
                  new origMpFetch.FetchError(
                    `Response timeout while trying to fetch ${respUrl} (over ${respTimeout}ms)`,
                    'body-timeout',
                  ),
                );
              }, respTimeout);
              if (resTimer.unref) {
                resTimer.unref();
              }
            }

            let rawBuf;
            try {
              rawBuf = await rawBody.concat();
            } catch (er) {
              if (er && (er.name === 'AbortError' || er.name === 'FetchError')) {
                throw er;
              }
              throw new origMpFetch.FetchError(
                `Invalid response body while trying to fetch ${respUrl}: ${er && er.message}`,
                'system',
                er,
              );
            } finally {
              if (resTimer) {
                clearTimeout(resTimer);
              }
            }

            const tmpDir = path.join(cachePath, 'tmp');
            const tmpFile = path.join(tmpDir, `npm-reflink-pk-${process.pid}-${++coldSeq}.tmp`);
            let wroteTmp = false;
            try {
              if (!createdTmpDirs.has(tmpDir)) {
                await fs.promises.mkdir(tmpDir, { recursive: true });
                createdTmpDirs.add(tmpDir);
              }
              try {
                await fs.promises.writeFile(tmpFile, rawBuf, { mode: 0o600 });
              } catch (err) {
                if (err && err.code === 'ENOENT') {
                  await fs.promises.mkdir(tmpDir, { recursive: true });
                  await fs.promises.writeFile(tmpFile, rawBuf, { mode: 0o600 });
                } else {
                  throw err;
                }
              }
              wroteTmp = true;

              const out = await state.ingestRawPackument(tmpFile, encoding, cachePath);
              if (out && out.ok && out.integrity && out.bodyPath) {
                wroteTmp = false;
                try {
                  await cacacheMod.index.insert(cachePath, cacheKey, out.integrity, {
                    size: out.size,
                    metadata,
                  });
                } catch {
                }
                if (out.indexed && out.indexPath) {
                  const idxRes = await readPackumentIndexFile(fs, out.indexPath);
                  if (
                    idxRes.kind === 'ok' &&
                    validatePackumentIndex(idxRes.data, out.integrity, out.size)
                  ) {
                    state.stats.ingested += 1;
                    return createIndexedPackument({
                      fs,
                      crypto,
                      index: idxRes.data,
                      sha512: out.integrity,
                      bodyPath: out.bodyPath,
                      indexPath: out.indexPath,
                      contentLength: out.size,
                      ...makeIndexedCallbacks(out.integrity, cachePath, cacheKey, out.indexPath),
                    });
                  }
                  state.stats.fallback += 1;
                  enqueueIndex(out.integrity, cachePath, true);
                }
                const rawJson = await fs.promises.readFile(out.bodyPath, 'utf8');
                return parseJsonOrThrow(rawJson);
              }
              if (out && out.code === 'EDECOMPRESS') {
                wroteTmp = false;
                state.stats.fallback += 1;
                debugLog(`cold packument rust decode fallback: ${out.error}`);
              }
            } catch (err) {
              if (err && (err.name === 'FetchError' || err.name === 'AbortError')) {
                throw err;
              }
              debugLog(`cold packument rust ingest fallback: ${err && err.message}`);
            } finally {
              if (wroteTmp) {
                fs.promises.unlink(tmpFile).catch(() => {});
              }
            }

            return jsFallbackFromRawBuf(rawBuf);
          };
          return res;
        };
        CacheEntry.prototype.store.npmReflinkColdPackument = true;
        coldHelpers = helpers;
        debugLog('cold packument rust ingest hook installed');
      }
    }
  } catch (err) {
    debugLog(`cold packument rust ingest hook disabled: ${err && err.message}`);
  }

  let pickWrapped = false;
  for (const pickPath of pickPaths) {
    let origPick;
    try {
      origPick = require(pickPath);
    } catch {
      continue;
    }
    if (typeof origPick !== 'function') {
      continue;
    }
    if (origPick.npmReflinkPackumentIndex) {
      pickWrapped = true;
      continue;
    }
    const wrappedPick = cachePicks((packument, wanted, opts) => {
      const idxState = packument && typeof packument === 'object' ? indexedPackuments.get(packument) : null;
      if (!idxState) {
        return origPick(packument, wanted, opts);
      }
      const pickedStandIn = origPick(idxState.getStandIn(), wanted, opts);
      const meta = pickedStandIn && pickedStandIn[STANDIN_META];
      if (!meta) {
        idxState.hydrateFullSync(true);
        return origPick(packument, wanted, opts);
      }
      const realManifest = idxState.loadVersion(meta.col, meta.key);
      if (idxState.isHydrated()) {
        return origPick(packument, wanted, opts);
      }
      if (pickedStandIn !== meta.orig) {
        const copy = { ...realManifest };
        for (const k of Object.keys(pickedStandIn)) {
          if (!Object.hasOwn(meta.orig, k)) {
            copy[k] = pickedStandIn[k];
          }
        }
        return normalizeBin(copy);
      }
      return normalizeBin(realManifest);
    });
    Object.assign(wrappedPick, origPick);
    wrappedPick.npmReflinkPackumentIndex = true;
    if (require.cache[pickPath]) {
      require.cache[pickPath].exports = wrappedPick;
      pickWrapped = true;
    }
  }
  if (!pickWrapped) {
    return null;
  }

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
          res = restoreCompressedResponse(res, coldHelpers);
        }
        if (!res || !res.headers || typeof res.json !== 'function') {
          return res;
        }
        const status = res.headers.get('x-local-cache-status');
        const rawCache = res.headers.get('x-local-cache');
        if (!rawCache) {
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
          const hex = sha512HexOf(sha512);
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
              readPackumentIndexFile(fs, indexPath),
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
              !validatePackumentIndex(indexResult.data, sha512, bodyStat.size)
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
            return createIndexedPackument({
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
  if (!fetchWrapped) {
    return null;
  }

  packumentIndexState = state;
  debugLog('packument index hook installed');
  return state;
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
