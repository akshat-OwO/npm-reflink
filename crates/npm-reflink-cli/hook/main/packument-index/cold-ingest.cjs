function installColdPackumentIngest(pk, fetchPaths) {
  const {
    path,
    npmDir,
    state,
    decodeMinipassResponse,
    restoreCompressedResponse,
    buildCacheMetadata,
    enqueueIndex,
    createdTmpDirs,
    fs,
    crypto,
    makeIndexedCallbacks,
  } = pk;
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
            const tmpFile = path.join(tmpDir, `npm-reflink-pk-${process.pid}-${++pk.coldSeq}.tmp`);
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
                  const idxRes = await laterPart().readPackumentIndexFile(fs, out.indexPath);
                  if (
                    idxRes.kind === 'ok' &&
                    laterPart().validatePackumentIndex(idxRes.data, out.integrity, out.size)
                  ) {
                    state.stats.ingested += 1;
                    return laterPart().createIndexedPackument({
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
        pk.coldHelpers = helpers;
        debugLog('cold packument rust ingest hook installed');
      }
    }
  } catch (err) {
    debugLog(`cold packument rust ingest hook disabled: ${err && err.message}`);
  }
}
