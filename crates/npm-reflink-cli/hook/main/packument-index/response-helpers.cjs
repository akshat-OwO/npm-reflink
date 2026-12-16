function packumentResponseHelpers(pk) {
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

  pk.coldHelpers = null;
  pk.coldSeq = 0;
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
  Object.assign(pk, {
    decodeMinipassResponse,
    restoreCompressedResponse,
    buildCacheMetadata,
    createdTmpDirs,
  });
}
