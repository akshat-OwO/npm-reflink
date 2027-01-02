const STATUSES_NPM_RETRIES = new Set([408, 420, 429]);
const BROKEN_CONNECTIONS = new Set(['ECONNRESET', 'ECONNREFUSED', 'EPIPE']);

function isWorthAnotherRequest(err) {
  if (typeof err?.statusCode === 'number') {
    return err.statusCode >= 500 || STATUSES_NPM_RETRIES.has(err.statusCode);
  }
  return BROKEN_CONNECTIONS.has(err?.code);
}

function attachPrefetchTarballs(p) {
  const {
    tarballs,
    omit,
    deps,
    opts,
    ctx,
    tally,
    updateAll,
    ci,
    fs,
    path,
    root,
    installable,
    updateNames,
    idleTarballs,
    pacote,
    baseOpts,
  } = p;
  const queue = [];
  const running = new Map();

  let linkedHidden = null;
  let hasBundles;

  function considerTarball(node, directEdge) {
    if (!tarballs || p.settled || node.tarball) {
      return;
    }
    if (!directEdge && linkedHidden) {
      hasBundles ??= Object.keys(linkedHidden).some(
        (key) =>
          !key.startsWith('node_modules/.store/') && linkedHidden[key]?.bundleDependencies?.length,
      );
      if (hasBundles) {
        return;
      }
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
    queueBeforeTree(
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
    return registryExemption(
      job.name,
      job.resolved,
      registryEdges,
      opts,
      deps.pickRegistry,
      deps.rewritesRegistryExemption(),
    );
  }

  const queuedIntegrity = new Set();
  let storeHolds = null;
  function queueTarball(name, resolved, integrity, registryEdges) {
    if (!tarballs || p.settled || !integrity || !resolved || queuedIntegrity.has(integrity)) {
      return;
    }
    if (ctx.inflight.has(integrity) || fastPathFailed.has(integrity)) {
      return;
    }
    queuedIntegrity.add(integrity);
    if (!storeHolds) {
      storeHolds = createStoreProbe(fs, path, storeRootOf(path));
    }
    if (storeHolds(integrity)) {
      tally.stored += 1;
      return;
    }
    tally.queued += 1;
    queue.push({ name, resolved, integrity, registryEdges });
    pump();
  }

  const held = new Set();

  function fetchedUrl(resolved) {
    return rewriteRegistryResolved(resolved, opts) || resolved;
  }

  function mayBeUrlOverride(name, resolved) {
    const { names, urls } = p.urlOverrides;
    if (!opts.allowRemote || opts.allowRemote === 'all' || names.size === 0) {
      return false;
    }
    return names.has(name) || [...urls].some((url) => fetchedUrl(url) === fetchedUrl(resolved));
  }

  function queueBeforeTree(name, resolved, integrity, registryEdges) {
    if (integrity && resolved && mayBeUrlOverride(name, resolved)) {
      held.add(integrity);
      return;
    }
    queueTarball(name, resolved, integrity, registryEdges);
  }

  function queueHeldTarballs(tree) {
    if (held.size === 0 || !tree?.inventory) {
      return;
    }
    const nodesByIntegrity = new Map();
    for (const node of tree.inventory.values()) {
      const integrity = pickSha512(node.integrity);
      if (held.has(integrity)) {
        const nodes = nodesByIntegrity.get(integrity) || [];
        nodesByIntegrity.set(integrity, [...nodes, node]);
      }
    }
    for (const [integrity, nodes] of nodesByIntegrity) {
      if (nodes.every((node) => node.isRegistryDependency)) {
        queueTarball(nodes[0].packageName, nodes[0].resolved, integrity, true);
      }
    }
  }

  async function queueLockedTarballs(lock) {
    if (lock?.hidden && opts.installStrategy === 'linked') {
      linkedHidden = lock.packages;
    }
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
    const linkedInstalled =
      installed && opts.installStrategy === 'linked' ? linkedStoreIntegrities(installed) : null;
    const installs = lockedInstallSet(lock.packages, installable, (name, spec) => {
      try {
        return typeof spec === 'string' && Boolean(deps.npa.resolve(name, spec, root).registry);
      } catch {
        return false;
      }
    });
    for (const [location, entry] of Object.entries(lock.packages)) {
      if (p.settled) {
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
      if (
        (installed && installed[location] && installed[location].integrity === entry.integrity) ||
        (linkedInstalled && linkedInstalled.has(integrity))
      ) {
        continue;
      }
      if (nodeModules && fs.existsSync(path.join(root, location, 'package.json'))) {
        continue;
      }
      queueBeforeTree(name, entry.resolved, integrity, !installs.nonRegistry.has(location));
    }
  }

  function pump() {
    const resolvingLimit = Math.min(RESOLVE_TARBALLS_RESOLVING, idleTarballs);
    while (!p.settled && queue.length > 0) {
      const limit = p.packumentsInFlight > 0 ? resolvingLimit : idleTarballs;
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
        await runningDownloads.get(job.resolved);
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
      const allowRemoteAll = registryResolved(job);
      const fetchUrl = deps.rewritesRegistryExemption()
        ? rewriteRegistryResolved(job.resolved, opts) || job.resolved
        : job.resolved;
      const how = await downloadIntoStore({
        spawn: ctx.spawn,
        bin: ctx.bin,
        pacote,
        worker,
        spec: `${job.name}@${fetchUrl}`,
        opts: {
          ...baseOpts,
          resolved: job.resolved,
          ...(allowRemoteAll ? { allowRemote: 'all' } : {}),
          retry: { ...baseOpts.retry, retries: 0 },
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
          if (!isWorthAnotherRequest(err)) {
            fastPathFailed.add(job.integrity);
          }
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
  Object.assign(p, {
    pump,
    sameRegistry,
    considerTarball,
    queueLockedTarballs,
    queueTarball,
    queueHeldTarballs,
    running,
    queue,
    startTarball,
  });
}
