function createPrefetchPackuments(ctx, arb, options) {
  const { fs, path, pacote, deps, stats } = ctx;
  const opts = { ...(arb.options || {}), ...(options || {}) };
  if (opts.offline) {
    debugLog('resolution prefetch off: offline');
    return null;
  }
  const root = typeof arb.path === 'string' ? arb.path : null;
  if (!root) {
    return null;
  }
  const inner = arb.options && arb.options.packumentCache ? arb.options.packumentCache : null;
  const tarballs = !opts.dryRun && !opts.packageLockOnly;
  const omit = new Set(Array.isArray(opts.omit) ? opts.omit : []);
  const platform = { os: opts.os, cpu: opts.cpu, libc: opts.libc };
  const legacyPeerDeps = Boolean(opts.legacyPeerDeps);
  const idleTarballs =
    Number.isInteger(opts.maxSockets) && opts.maxSockets > 0 ? opts.maxSockets : 15;
  const ci = process.env.npm_command === 'ci';
  const startedAt = Date.now();

  const packumentAbort = new AbortController();
  const baseOpts = { ...opts };
  delete baseOpts.signal;
  delete baseOpts.packumentCache;
  delete baseOpts.add;
  delete baseOpts.rm;
  delete baseOpts.update;
  const fetchOpts = { ...baseOpts, fullMetadata: true, packumentCache: null };
  const local = {
    packuments: 0,
    fetched: 0,
    failed: 0,
    served: 0,
    versions: 0,
    dropped: 0,
    adopted: 0,
  };
  const tally = {
    streamed: 0,
    queued: 0,
    stored: 0,
    downloaded: 0,
    cancelled: 0,
    failed: 0,
  };

  const packuments = new Map();
  const heapLimit = (() => {
    try {
      return require('node:v8').getHeapStatistics().heap_size_limit;
    } catch {
      return 0;
    }
  })();
  const p = {};
  let retaining = true;
  p.settled = false;
  p.packumentsInFlight = 0;

  const keyFor = (fetcher) => `${fetcher.fullMetadata ? 'full' : 'corgi'}:${fetcher.packumentUrl}`;

  function packumentFor(spec) {
    let fetcher;
    try {
      fetcher = new pacote.RegistryFetcher(spec, {
        ...fetchOpts,
        retry: { ...fetchOpts.retry, retries: 0 },
        signal: packumentAbort.signal,
      });
    } catch {
      return Promise.resolve(null);
    }
    const key = keyFor(fetcher);
    const known = packuments.get(key);
    if (known) {
      return known.value !== undefined ? Promise.resolve(known.value) : known.promise;
    }
    if (inner && typeof inner.has === 'function' && inner.has(key)) {
      return Promise.resolve(inner.get(key)).catch(() => null);
    }
    return track(key, spec, fetcher.packument(), false).catch(() => null);
  }

  function track(key, spec, request, adopted) {
    const entry = { spec, value: undefined, promise: null };
    local.packuments += adopted ? 0 : 1;
    local.adopted += adopted ? 1 : 0;
    p.packumentsInFlight += 1;
    entry.promise = request.then(
      (packument) => {
        p.packumentsInFlight -= 1;
        local.fetched += adopted ? 0 : 1;
        if (!retaining || p.settled || heapTooFull()) {
          retaining = false;
          local.dropped += 1;
          packuments.delete(key);
        } else {
          entry.value = packument;
        }
        p.pump();
        return packument;
      },
      (err) => {
        p.packumentsInFlight -= 1;
        local.failed += adopted ? 0 : 1;
        packuments.delete(key);
        if (!p.settled && !adopted) {
          debugLog(
            `resolution prefetch: packument ${spec.name}: ${err && (err.code || err.message)}`,
          );
        }
        p.pump();
        throw err;
      },
    );
    entry.promise.catch(() => {});
    packuments.set(key, entry);
    return entry.promise;
  }

  function heapTooFull() {
    if (!heapLimit) {
      return false;
    }
    try {
      return process.memoryUsage().heapUsed > heapLimit * RESOLVE_HEAP_SHARE;
    } catch {
      return false;
    }
  }

  const shared = {
    has(key) {
      return packuments.has(key) || Boolean(inner && inner.has(key));
    },
    get(key) {
      const entry = packuments.get(key);
      if (!entry) {
        return inner ? inner.get(key) : undefined;
      }
      local.served += 1;
      if (entry.value !== undefined) {
        return entry.value;
      }
      return entry.promise.catch(() =>
        new pacote.RegistryFetcher(entry.spec, { ...fetchOpts, packumentCache: inner }).packument(),
      );
    },
    set(key, value, ...rest) {
      return inner ? inner.set(key, value, ...rest) : undefined;
    },
    delete(key) {
      packuments.delete(key);
      return inner ? inner.delete(key) : false;
    },
    npmReflinkShare(fetcher, fetch) {
      const key = keyFor(fetcher);
      if (p.settled || packuments.has(key) || (inner && inner.has(key))) {
        return fetch();
      }
      return track(key, fetcher.spec, fetch(), true);
    },
  };

  function registrySpec(name, raw) {
    let spec;
    try {
      spec = deps.npa.resolve(name, raw, root);
    } catch {
      return null;
    }
    if (spec.type === 'alias' && spec.subSpec) {
      spec = spec.subSpec;
    }
    if (!spec.registry || !['version', 'range', 'tag'].includes(spec.type)) {
      return null;
    }
    return spec;
  }

  function beforeFor(spec) {
    const before = opts.before;
    if (!before || !deps.releaseAge || !opts.minReleaseAgeExclude) {
      return before;
    }
    try {
      const { isReleaseAgeExcluded, trustedSpecName } = deps.releaseAge;
      return isReleaseAgeExcluded(trustedSpecName(spec), opts.minReleaseAgeExclude) ? null : before;
    } catch {
      return before;
    }
  }

  function pick(packument, spec) {
    try {
      return deps.pickManifest(packument, spec.fetchSpec, {
        ...fetchOpts,
        defaultTag: opts.defaultTag || 'latest',
        before: beforeFor(spec),
      });
    } catch {
      return null;
    }
  }
  Object.assign(p, {
    opts,
    deps,
    registrySpec,
    packumentFor,
    pick,
    platform,
    local,
    legacyPeerDeps,
    tarballs,
    omit,
    ctx,
    tally,
    ci,
    fs,
    path,
    root,
    idleTarballs,
    pacote,
    baseOpts,
    packumentAbort,
    packuments,
    stats,
    startedAt,
    shared,
    inner,
  });
  return p;
}
