function belowStoreLink(tree, dest, path) {
  if (!tree?.children?.get || typeof dest !== 'string' || !path.isAbsolute(dest)) {
    return null;
  }
  const location = path.relative(tree.path, dest);
  if (location.startsWith('..' + path.sep) || path.isAbsolute(location)) {
    return null;
  }
  const nested = path.sep + 'node_modules' + path.sep;
  for (let at = location.indexOf(nested); at >= 0; at = location.indexOf(nested, at + 1)) {
    const loc = location.slice(0, at);
    if (tree.children.get(loc)?.isStoreLink) {
      return path.join(tree.path, loc);
    }
  }
  return null;
}

function installPacoteExtract(x) {
  const {
    gitCacheEnabled,
    path,
    gitExtract,
    linkedIntegrity,
    stats,
    bridgeableFetcher,
    originalExtract,
    bridgeExtracted,
    getFetcher,
    pacote,
    ensureClient,
    requestCacheUrl,
    needsMutableForProjectScripts,
    resolveInflight,
    recordStoreDest,
    resolvePrefetched,
    packumentIndex,
  } = x;
  const extract = function npmReflinkExtract(spec, dest, opts) {
    const resolved = opts && typeof opts === 'object' ? opts.resolved : null;
    const failure = takeGitPreparation(failedGitPreparations, resolved);
    if (failure) {
      debugLog(`git prepare already failed, not repeated: ${dest}`);
      return Promise.reject(failure);
    }
    const storeLink =
      opts?.installStrategy === 'linked'
        ? belowStoreLink(x.activeArborist?.idealTree, dest, path)
        : null;
    if (storeLink) {
      stats.bypass += 1;
      const pending = x.pendingStoreLinks?.get(storeLink);
      if (pending) {
        return pending.then(() => originalExtract.apply(this, arguments));
      }
      return originalExtract.apply(this, arguments);
    }
    const unrecorded = takeGitPreparation(unrecordedGitPreparations, resolved);
    if (unrecorded) {
      debugLog(`git prepare already ran, not repeated: ${dest}`);
      const prepared = getFetcher(spec, opts);
      Object.assign(prepared, { integrity: unrecorded.integrity, preferOnline: false });
      return prepared.extract(dest).then((result) => {
        for (const args of unrecorded.warnings) {
          process.emit('log', 'warn', ...args);
        }
        return result;
      });
    }
    if (
      gitCacheEnabled &&
      opts &&
      typeof opts === 'object' &&
      isGitResolved(opts.resolved) &&
      typeof dest === 'string' &&
      path.isAbsolute(dest) &&
      !(x.client && x.client.dead)
    ) {
      return gitExtract(spec, dest, opts);
    }
    const integrity =
      typeof dest === 'string' && path.isAbsolute(dest) && opts && typeof opts === 'object'
        ? pickSha512(opts.integrity) ||
          (typeof opts.resolved === 'string' && linkedIntegrity.get(opts.resolved)) ||
          null
        : null;
    if (!integrity || (x.client && x.client.dead)) {
      stats.bypass += 1;
      const fetcher = !integrity ? bridgeableFetcher(spec, dest, opts) : null;
      if (!fetcher) {
        return originalExtract.apply(this, arguments);
      }
      return fetcher.extract(dest).then((result) => {
        try {
          bridgeExtracted(fetcher, dest, result, opts);
        } catch (err) {
          debugLog(`bridge skipped: ${err && err.message} ${dest}`);
        }
        return result;
      });
    }

    const fetcher = getFetcher(spec, opts);
    const byManifest = fetcher instanceof pacote.RegistryFetcher;
    if (
      (!byManifest && !(fetcher instanceof pacote.RemoteFetcher)) ||
      (byManifest && fetcher.resolved)
    ) {
      stats.bypass += 1;
      return originalExtract.apply(this, arguments);
    }

    ensureClient(opts);

    const self = this;
    const args = arguments;
    const umask = opts.umask;
    return (async () => {
      let manifestBins;
      let manifestKey;
      if (byManifest) {
        let manifest;
        try {
          manifest = await fetcher.manifest();
        } catch {
          stats.bypass += 1;
          return originalExtract.apply(self, args);
        }
        manifestBins = packageBinTargets(manifest);
        if (
          typeof fetcher.packumentUrl === 'string' &&
          manifest &&
          typeof manifest.version === 'string' &&
          manifest.version.length > 0
        ) {
          manifestKey = {
            packument: requestCacheUrl(fetcher.packumentUrl),
            version: manifest.version,
          };
        }
      }
      const mutable = await needsMutableForProjectScripts(opts);
      const prefetching = resolveInflight.get(integrity);
      if (prefetching) {
        await prefetching;
      }
      const res = await x.client.request({
        op: 'extract',
        integrity,
        dest,
        mutable,
        ignoreScripts: x.scriptsSkipped(dest, opts),
        umask,
        ...(byManifest ? { manifestBins, ...(manifestKey ? { manifestKey } : {}) } : {}),
      });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        recordStoreDest(dest);
        if (resolvePrefetched.has(integrity)) {
          stats.prefetched += 1;
        }
        debugLog(`extract hit (${res.source}${res.mutable ? ', mutable' : ''}) ${dest}`);
        return {
          resolved: fetcher.resolved,
          integrity: fetcher.integrity && String(fetcher.integrity),
          from: fetcher.from,
        };
      }
      stats.miss += 1;
      debugLog(
        `extract miss (${res ? res.reason || res.error : 'worker unavailable'}) ${dest}`,
      );
      const result = await originalExtract.apply(self, args);
      if (res && res.ok && pickSha512(result && result.integrity) === integrity) {
        const ingested = await x.client.request(
          byManifest
            ? {
                op: 'ingest-cached',
                integrity,
                manifestBins,
                ...(manifestKey ? { manifestKey } : {}),
              }
            : { op: 'ingest', integrity, src: dest, umask },
        );
        debugLog(
          `ingest ${
            ingested
              ? ingested.ingested || `failed: ${ingested.error}`
              : 'skipped (worker unavailable)'
          }` + ` ${dest}`,
        );
      }
      return result;
    })();
  };
  extract.npmReflinkExtractHook = true;
  pacote.extract = extract;
  process.once('exit', () => {
    debugLog(
      `extract hook: hits=${stats.hit}` +
        `${stats.prefetched ? ` (` +
        `${stats.prefetched} prefetched)` : ''}` +
        ` misses=${stats.miss} bypassed=${stats.bypass}` +
          `${stats.memo ? ` memos=` +
          `${stats.memo}` : ''}` +
        `${stats.bridge ? ` bridged=${stats.bridge}` : ''}${
          stats.gitHit || stats.gitMiss
            ? ` git-hits=${stats.gitHit} git-misses=${stats.gitMiss}` +
              ` git-probes=${stats.gitProbe}`
            : ''
        }`,
    );
    if (
      packumentIndex &&
      (packumentIndex.stats.hit ||
        packumentIndex.stats.miss ||
        packumentIndex.stats.fallback ||
        packumentIndex.stats.ingested)
    ) {
      debugLog(
        `packument index: hits=${packumentIndex.stats.hit}` +
          ` misses=${packumentIndex.stats.miss} fallbacks=${packumentIndex.stats.fallback}` +
          `${packumentIndex.stats.ingested ? ` ingested=${packumentIndex.stats.ingested}` : ''}`,
      );
    }
  });
  debugLog('extract hook installed');
}
