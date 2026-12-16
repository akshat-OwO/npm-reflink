function startResolutionPrefetch(ctx, arb, options) {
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
  let retaining = true;
  let settled = false;
  let packumentsInFlight = 0;

  const keyFor = (fetcher) => `${fetcher.fullMetadata ? 'full' : 'corgi'}:${fetcher.packumentUrl}`;

  function packumentFor(spec) {
    let fetcher;
    try {
      fetcher = new pacote.RegistryFetcher(spec, { ...fetchOpts, signal: packumentAbort.signal });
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
    packumentsInFlight += 1;
    entry.promise = request.then(
      (packument) => {
        packumentsInFlight -= 1;
        local.fetched += adopted ? 0 : 1;
        if (!retaining || settled || heapTooFull()) {
          retaining = false;
          local.dropped += 1;
          packuments.delete(key);
        } else {
          entry.value = packument;
        }
        pump();
        return packument;
      },
      (err) => {
        packumentsInFlight -= 1;
        local.failed += adopted ? 0 : 1;
        packuments.delete(key);
        if (!settled && !adopted) {
          debugLog(`resolution prefetch: packument ${spec.name}: ${err && (err.code || err.message)}`);
        }
        pump();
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
      if (settled || packuments.has(key) || (inner && inner.has(key))) {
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

  let locked = null;
  let overrides = new Map();
  let workspaceNames = new Set();
  const updateAll = opts.update === true || Boolean(opts.update && opts.update.all);
  const updateNames = new Set(
    Array.isArray(opts.update)
      ? opts.update
      : opts.update && Array.isArray(opts.update.names)
        ? opts.update.names
        : [],
  );

  function lockedSatisfies(location, name, spec) {
    if (!locked || updateAll || updateNames.has(name)) {
      return false;
    }
    const prefix = location ? `${location}/` : '';
    const entry = locked[`${prefix}node_modules/${name}`] || locked[`node_modules/${name}`];
    if (!entry || entry.link || typeof entry.version !== 'string') {
      return false;
    }
    if (spec.type === 'tag') {
      return true;
    }
    try {
      return deps.semver.satisfies(entry.version, spec.fetchSpec, true);
    } catch {
      return false;
    }
  }

  const versions = new Map();

  function overrideFor(name, mani) {
    const list = overrides.get(name);
    if (!list) {
      return null;
    }
    for (const { range, value } of list) {
      if (!range) {
        return value;
      }
      if (mani && deps.semver.satisfies(mani.version, range, true)) {
        return value;
      }
    }
    return null;
  }

  async function resolveEdge(name, raw, flags, location) {
    if (settled || typeof raw !== 'string' || workspaceNames.has(name)) {
      return;
    }
    let spec = registrySpec(name, raw);
    if (!spec || lockedSatisfies(location, name, spec)) {
      return;
    }
    const direct = overrides.get(name);
    if (direct && direct.some((o) => !o.range)) {
      spec = registrySpec(name, overrideFor(name, null));
      if (!spec) {
        return;
      }
    }
    let packument = await packumentFor(spec);
    if (!packument || settled) {
      return;
    }
    let mani = pick(packument, spec);
    if (mani && direct) {
      const value = overrideFor(name, mani);
      const overridden = value ? registrySpec(name, value) : null;
      if (overridden && overridden.raw !== spec.raw) {
        spec = overridden;
        packument = await packumentFor(spec);
        if (!packument || settled) {
          return;
        }
        mani = pick(packument, spec);
      }
    }
    if (mani) {
      visit(mani, name !== mani.name && !sameRegistry(name, mani.name) ? flags | DEP_CROSS_REGISTRY : flags);
    }
  }

  function installable(mani) {
    if (!mani.os && !mani.cpu && !mani.libc) {
      return true;
    }
    try {
      deps.checkPlatform(mani, false, platform);
      return true;
    } catch {
      return false;
    }
  }

  function visit(mani, flags) {
    const id = `${mani.name}@${mani.version}`;
    let node = versions.get(id);
    if (!installable(mani)) {
      flags &= ~DEP_INSTALLABLE;
    }
    if (node) {
      const merged = node.flags | flags;
      if (merged === node.flags) {
        return;
      }
      node.flags = merged;
    } else {
      node = { flags, mani, tarball: false };
      versions.set(id, node);
      local.versions += 1;
    }
    walk(mani, node.flags & ~DEP_CROSS_REGISTRY, null, false);
    considerTarball(node);
  }

  function walk(mani, flags, location, isRoot) {
    const edges = new Map();
    const add = (field, edgeFlags) => {
      const map = mani[field];
      if (!map || typeof map !== 'object') {
        return;
      }
      for (const [name, raw] of Object.entries(map)) {
        edges.set(name, [raw, edgeFlags]);
      }
    };
    if (!legacyPeerDeps) {
      const meta = mani.peerDependenciesMeta || {};
      const peers = mani.peerDependencies;
      if (peers && typeof peers === 'object') {
        for (const [name, raw] of Object.entries(peers)) {
          if (!(meta[name] && meta[name].optional)) {
            edges.set(name, [raw, flags & ~DEP_NOT_PEER]);
          }
        }
      }
    }
    if (isRoot) {
      add('devDependencies', flags & ~DEP_PROD);
    }
    add('dependencies', flags);
    add('optionalDependencies', flags & ~DEP_REQUIRED);
    const bundled = mani.bundleDependencies || mani.bundledDependencies;
    const bundledNames = isRoot
      ? new Set()
      : new Set(Array.isArray(bundled) ? bundled : bundled === true ? Object.keys(mani.dependencies || {}) : []);
    for (const [name, [raw, edgeFlags]] of edges) {
      if (!bundledNames.has(name)) {
        resolveEdge(name, raw, edgeFlags, location).catch(() => {});
      }
    }
  }

  const queue = [];
  const running = new Map();

  function considerTarball(node) {
    if (!tarballs || settled || node.tarball) {
      return;
    }
    const { flags, mani } = node;
    if (
      !(flags & DEP_INSTALLABLE) ||
      (omit.has('dev') && !(flags & DEP_PROD)) ||
      (omit.has('optional') && !(flags & DEP_REQUIRED)) ||
      (omit.has('peer') && !(flags & DEP_NOT_PEER))
    ) {
      return;
    }
    node.tarball = true;
    queueTarball(
      mani.name,
      mani.dist && typeof mani.dist.tarball === 'string' ? mani.dist.tarball : null,
      pickSha512(mani.dist && mani.dist.integrity),
      () => !(node.flags & DEP_CROSS_REGISTRY),
    );
  }

  function registryFor(name) {
    try {
      return new URL(deps.pickRegistry(name, opts));
    } catch {
      return null;
    }
  }

  function sameRegistry(a, b) {
    const ra = registryFor(a);
    const rb = registryFor(b);
    return Boolean(ra && rb && ra.href === rb.href);
  }

  function registryResolved(job) {
    const registryEdges =
      typeof job.registryEdges === 'function' ? job.registryEdges() : job.registryEdges;
    return registryExemption(job.name, job.resolved, registryEdges, opts, deps.pickRegistry);
  }

  const queuedIntegrity = new Set();
  function queueTarball(name, resolved, integrity, registryEdges) {
    if (!tarballs || settled || !integrity || !resolved || queuedIntegrity.has(integrity)) {
      return;
    }
    if (ctx.inflight.has(integrity) || fastPathFailed.has(integrity)) {
      return;
    }
    queuedIntegrity.add(integrity);
    tally.queued += 1;
    queue.push({ name, resolved, integrity, registryEdges });
    pump();
  }

  async function queueLockedTarballs(lock) {
    if (!tarballs || updateAll || !lock || lock.hidden) {
      return;
    }
    let installed = null;
    let nodeModules = false;
    if (!ci) {
      try {
        const text = await fs.promises.readFile(
          path.join(root, 'node_modules', '.package-lock.json'),
          'utf8',
        );
        const hidden = JSON.parse(text);
        installed = hidden && typeof hidden.packages === 'object' ? hidden.packages : null;
      } catch {
        installed = null;
      }
      nodeModules = !installed && fs.existsSync(path.join(root, 'node_modules'));
    }
    const installs = lockedInstallSet(lock.packages, installable, (name, spec) => {
      try {
        return typeof spec === 'string' && Boolean(deps.npa.resolve(name, spec, root).registry);
      } catch {
        return false;
      }
    });
    for (const [location, entry] of Object.entries(lock.packages)) {
      if (settled) {
        return;
      }
      const at = location.lastIndexOf('node_modules/');
      if (at === -1 || !entry || typeof entry !== 'object' || entry.link || entry.inBundle) {
        continue;
      }
      const name = location.slice(at + 'node_modules/'.length);
      const integrity = pickSha512(entry.integrity);
      if (
        !integrity ||
        typeof entry.resolved !== 'string' ||
        !/^https?:\/\//.test(entry.resolved) ||
        updateNames.has(name) ||
        (omit.has('dev') && entry.dev) ||
        (omit.has('optional') && entry.optional) ||
        (omit.has('dev') && omit.has('optional') && entry.devOptional) ||
        (omit.has('peer') && entry.peer) ||
        !installs.reached.has(location)
      ) {
        continue;
      }
      if (installed && installed[location] && installed[location].integrity === entry.integrity) {
        continue;
      }
      if (nodeModules && fs.existsSync(path.join(root, location, 'package.json'))) {
        continue;
      }
      queueTarball(name, entry.resolved, integrity, !installs.nonRegistry.has(location));
    }
  }

  function pump() {
    const resolvingLimit = Math.min(RESOLVE_TARBALLS_RESOLVING, idleTarballs);
    while (!settled && queue.length > 0) {
      const limit = packumentsInFlight > 0 ? resolvingLimit : idleTarballs;
      if (running.size >= limit) {
        return;
      }
      startTarball(queue.shift());
    }
  }

  function startTarball(job) {
    if (ctx.inflight.has(job.integrity)) {
      return;
    }
    const abort = new AbortController();
    let looked;
    const lookup = new Promise((resolve) => {
      looked = resolve;
    });
    const task = (async () => {
      let worker;
      try {
        worker = ctx.ensureClient(opts);
        const found = await worker.request({ op: 'ingest-cached', integrity: job.integrity });
        if (!found || !found.ok) {
          throw new Error(found ? found.error : 'worker unavailable');
        }
        if (found.ingested === 'present' || found.ingested === 'cacache') {
          tally.stored += 1;
          return;
        }
        if (ctx.downloading) {
          ctx.downloading.add(job.integrity);
        }
      } finally {
        looked();
      }
      const how = await downloadIntoStore({
        spawn: ctx.spawn,
        bin: ctx.bin,
        pacote,
        worker,
        spec: `${job.name}@${job.resolved}`,
        opts: {
          ...baseOpts,
          resolved: job.resolved,
          ...(registryResolved(job) ? { allowRemote: 'all' } : {}),
          signal: abort.signal,
        },
        integrity: job.integrity,
      });
      tally.downloaded += 1;
      tally.streamed += how === 'streamed' ? 1 : 0;
      ctx.prefetched.add(job.integrity);
    })();
    const done = task
      .catch((err) => {
        if (abort.signal.aborted) {
          tally.cancelled += 1;
        } else {
          tally.failed += 1;
          debugLog(`resolution prefetch: tarball ${job.name}: ${err && (err.code || err.message)}`);
        }
      })
      .finally(() => {
        running.delete(job.integrity);
        if (ctx.inflight.get(job.integrity) === done) {
          ctx.inflight.delete(job.integrity);
        }
        if (ctx.lookups && ctx.lookups.get(job.integrity) === lookup) {
          ctx.lookups.delete(job.integrity);
        }
        if (ctx.downloading) {
          ctx.downloading.delete(job.integrity);
        }
        pump();
      });
    running.set(job.integrity, abort);
    ctx.inflight.set(job.integrity, done);
    if (ctx.lookups) {
      ctx.lookups.set(job.integrity, lookup);
    }
  }

  let lockSeeded;
  const lockSeeding = new Promise((resolve) => {
    lockSeeded = resolve;
  });

  (async () => {
    const rm = new Set(Array.isArray(opts.rm) ? opts.rm : []);
    let pkg = null;
    if (!opts.global) {
      try {
        pkg = JSON.parse(await fs.promises.readFile(path.join(root, 'package.json'), 'utf8'));
      } catch {
        pkg = null;
      }
    }
    if (pkg && typeof pkg === 'object') {
      overrides = rootOverrides(deps.npa, pkg);
      const lock = await readLockedPackages(fs, path, root);
      locked = lock ? lock.packages : null;
      await queueLockedTarballs(lock);
      lockSeeded();
      let workspaces = new Map();
      if (pkg.workspaces) {
        try {
          workspaces = await deps.mapWorkspaces({ cwd: root, pkg });
        } catch {
          workspaces = new Map();
        }
      }
      workspaceNames = new Set(workspaces.keys());
      if (settled) {
        return;
      }
      const rootPkg = { ...pkg };
      for (const field of DEP_FIELDS) {
        if (rootPkg[field] && rm.size) {
          rootPkg[field] = Object.fromEntries(
            Object.entries(rootPkg[field]).filter(([name]) => !rm.has(name)),
          );
        }
      }
      walk(rootPkg, DEP_ALL, '', true);
      for (const dir of workspaces.values()) {
        let wsPkg;
        try {
          wsPkg = JSON.parse(await fs.promises.readFile(path.join(dir, 'package.json'), 'utf8'));
        } catch {
          continue;
        }
        const location = path.relative(root, dir).split(path.sep).join('/');
        walk(wsPkg, DEP_ALL, location, true);
      }
    }
    for (const raw of Array.isArray(opts.add) ? opts.add : []) {
      let parsed;
      try {
        parsed = deps.npa(String(raw), root);
      } catch {
        continue;
      }
      if (parsed.name) {
        resolveEdge(parsed.name, parsed.rawSpec || '*', DEP_ALL, '').catch(() => {});
      }
    }
  })()
    .catch((err) => debugLog(`resolution prefetch: seeding failed (${err && err.message})`))
    .finally(() => lockSeeded());

  function settle(tree) {
    if (settled) {
      return;
    }
    settled = true;
    packumentAbort.abort();
    const needed = new Set();
    if (tree && tree.inventory && typeof tree.inventory.values === 'function') {
      for (const node of tree.inventory.values()) {
        const sha512 = node && pickSha512(node.integrity);
        if (sha512) {
          needed.add(sha512);
        }
      }
    }
    let kept = 0;
    let cancelled = 0;
    for (const [integrity, abort] of running) {
      if (needed.has(integrity)) {
        kept += 1;
      } else {
        cancelled += 1;
        abort.abort();
      }
    }
    const waiting = queue.splice(0).filter((job) => needed.has(job.integrity));
    for (const job of waiting) {
      startTarball(job);
    }
    packuments.clear();
    stats.resolvePackuments += local.fetched;
    stats.resolveVersions += local.versions;
    debugLog(
      `resolution prefetch: ${local.fetched}/${local.packuments} packuments (${local.failed} failed${local.dropped ? `, ${local.dropped} not kept in memory` : ''}${local.adopted ? `, ${local.adopted} joined from Arborist` : ''}), Arborist read ${local.served} from it, ${local.versions} versions walked, tarballs: ${tally.queued} queued, ${tally.stored} already stored, ${tally.downloaded} downloaded (${tally.streamed} streamed), ${kept} still downloading and ${waiting.length} starting for npm, ${cancelled} cancelled in ${Date.now() - startedAt}ms`,
    );
    process.once('exit', () => {
      if (tally.queued) {
        debugLog(
          `resolution prefetch: tarballs finally ${tally.downloaded} downloaded (${tally.streamed} streamed), ${tally.cancelled} cancelled, ${tally.failed} failed`,
        );
      }
    });
  }

  debugLog(`resolution prefetch: started${tarballs ? '' : ' (packuments only)'}`);
  return {
    async run(build) {
      const target = arb.options;
      target.packumentCache = shared;
      let tree = null;
      try {
        tree = await build();
        if (process.env.NPM_REFLINK_RESOLVE_PREFETCH_DRAIN === '1') {
          while (packumentsInFlight > 0 || queue.length > 0 || running.size > 0) {
            await new Promise((resolve) => setTimeout(resolve, 20));
          }
        }
        return tree;
      } finally {
        if (target.packumentCache === shared) {
          target.packumentCache = inner;
        }
        if (tree) {
          await lockSeeding;
        }
        settle(tree);
      }
    },
  };
}
