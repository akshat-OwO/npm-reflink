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
    recordExtractedDir,
    resolvePrefetched,
    packumentIndex,
  } = x;
  const recordOnResolve = (promise, dest) =>
    promise.then((result) => {
      recordExtractedDir(dest);
      return result;
    });
  const extract = function npmReflinkExtract(spec, dest, opts) {
    const failures =
      opts && typeof opts === 'object' && typeof opts.resolved === 'string'
        ? failedGitPreparations.get(opts.resolved)
        : null;
    if (failures && failures.length > 0) {
      const err = failures.shift();
      if (failures.length === 0) {
        failedGitPreparations.delete(opts.resolved);
      }
      debugLog(`git prepare already failed, not repeated: ${dest}`);
      return Promise.reject(err);
    }
    if (
      gitCacheEnabled &&
      opts &&
      typeof opts === 'object' &&
      typeof opts.resolved === 'string' &&
      /^git(?:\+[a-z]+)?:\/\//.test(opts.resolved) &&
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
        return recordOnResolve(originalExtract.apply(this, arguments), dest);
      }
      return fetcher.extract(dest).then((result) => {
        recordExtractedDir(dest);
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
      return recordOnResolve(originalExtract.apply(this, arguments), dest);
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
          return recordOnResolve(originalExtract.apply(self, args), dest);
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
        recordExtractedDir(dest);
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
      recordExtractedDir(dest);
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
