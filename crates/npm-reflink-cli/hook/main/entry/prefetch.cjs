function attachPrefetch(h) {
  const { spawn, fs, path, bin, probedSources, ui, listenForInterrupt } = h;
  const prefetchWorker = (ctx) =>
    createWorkerClient({
      spawn,
      fs,
      path,
      bin,
      cacheDir: typeof ctx.opts.cache === 'string' ? ctx.opts.cache : null,
    });

  const fetchIntoStore = async (ctx, worker, req, onDownloaded) => {
    if (req.cacheOnly) {
      try {
        await fetchIntoCache(ctx.pacote, `${req.name}@${req.resolved}`, {
          ...ctx.opts,
          resolved: req.resolved,
          integrity: req.integrity || null,
          ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
          retry: { ...ctx.opts.retry, retries: 0 },
        });
      } catch (err) {
        if (err && err.code) {
          throw err;
        }
        throw new Error(`${req.location}: ${err && err.message}`);
      } finally {
        onDownloaded();
      }
      noteTimeline('lastStored');
      return false;
    }
    try {
      const how = await downloadIntoStore({
        spawn,
        bin,
        pacote: ctx.pacote,
        worker,
        spec: `${req.name}@${req.resolved}`,
        opts: {
          ...ctx.opts,
          resolved: req.resolved,
          ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
          ...(req.isRoot ? { _isRoot: true } : {}),
          retry: { ...ctx.opts.retry, retries: 0 },
        },
        integrity: req.integrity,
        onDownloaded,
      });
      noteTimeline('lastStored');
      return how === 'streamed';
    } catch (err) {
      fastPathFailed.add(req.integrity);
      if (err && err.code) {
        throw err;
      }
      throw new Error(`${req.location}: ${err && err.message}`);
    }
  };

  const probeGitSources = async (ctx, probes, fetchers, keys, allowMissing) => {
    const probeStart = Date.now();
    const answers = await Promise.all(
      probes.map(async (probe) => {
        const known = fetchers.get(probe.location);
        const source = known
          ? await probeHostedTarball(
              { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack },
              known.fetcher,
              known.tarballUrl,
            )
          : null;
        if (known && source) {
          probedSources.set(known.fetcher.resolved, source);
        }
        return { probe, source };
      }),
    );
    debugLog(`git probes: ${probes.length} in ${Date.now() - probeStart}ms`);
    for (const { probe, source } of answers) {
      if (!source) {
        return { fallback: `git probe failed for ${probe.location}` };
      }
      const recorded = Array.isArray(probe.sources) && probe.sources.includes(source);
      if (!recorded && !allowMissing) {
        return { fallback: `git-miss: no record of the ${source} for ${probe.location}` };
      }
      keys.nodes[probe.location].source = source;
    }
    return {};
  };

  const prefetchInGitSession = async (ctx, answer, nodes, fetchers, keys, aside) => {
    const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
    const prepares = Array.isArray(answer.gitPrepare) ? answer.gitPrepare : [];
    const probes = Array.isArray(answer.gitProbe) ? answer.gitProbe : [];
    if (requests.length + prepares.length + probes.length === 0) {
      return { fallback: 'status=prefetch with nothing to fetch' };
    }
    const byLocation = new Map(nodes.map((node) => [node.location, node]));
    let preparation = null;
    if (prepares.length > 0) {
      try {
        preparation = ctx.gitPreparation();
      } catch (err) {
        return { fallback: `git-prepare: ${err && err.message}` };
      }
      for (const req of prepares) {
        if (!byLocation.has(req.location) || !keys.nodes[req.location]) {
          return { fallback: `git-prepare: ${req.location} is not a Git dependency of the plan` };
        }
      }
      if (ctx.command === 'ci') {
        const prefix = ctx.captured && ctx.captured.config && ctx.captured.config.localPrefix;
        const projectDir = typeof prefix === 'string' && prefix ? prefix : process.cwd();
        try {
          const moved = aside.move(await ciTreeDirs(path, ctx.npmDir, projectDir));
          if (moved > 0) {
            debugLog(`git prepare: moved ${moved} node_modules aside, as npm ci empties them`);
          }
        } catch (err) {
          return {
            fallback: `git-prepare: could not empty node_modules as npm ci does` +
              ` (${err && (err.code || err.message)})`,
          };
        }
      }
    }
    const prefetchStart = Date.now();
    const worker = prefetchWorker(ctx);
    if (ctx.opts.progress === false && ui) {
      ui.close();
    }
    const progress = prefetchProgress(requests.length, prepares.length);
    let streamed = 0;
    const prepareOne = async (req) => {
      const node = byLocation.get(req.location);
      const entry = keys.nodes[req.location];
      let prepared;
      try {
        prepared = await prepareGitDependency(
          preparation,
          `${node.name}@${node.resolved}`,
          {
            ...ctx.opts,
            resolved: node.resolved,
            integrity: null,
            _isRoot: Boolean(node.rootDependency),
          },
          Boolean(entry.hosted),
        );
      } catch (err) {
        const failures = failedGitPreparations.get(node.resolved) || [];
        failures.push(err);
        failedGitPreparations.set(node.resolved, failures);
        const message = String((err && (err.code || err.message)) || err).split('\n')[0];
        throw new Error(`git prepare failed for ${req.location} (${message})`);
      }
      if (!prepared.integrity) {
        throw new Error(`git prepare failed for ${req.location} (no SHA-512)`);
      }
      const ingested = await worker.request({
        op: 'git-ingest',
        key: { ...entry.key, source: prepared.source },
        integrity: prepared.integrity,
        packWarnings: prepared.warnings,
      });
      if (!ingested || !ingested.ok || !ingested.recorded) {
        const why = ingested ? ingested.error || ingested.ingested : 'worker unavailable';
        throw new Error(`git ingest failed for ${req.location} (${why})`);
      }
      debugLog(`git prepared ${prepared.source} ${req.location}`);
      if (entry.hosted) {
        entry.source = prepared.source;
        const known = fetchers.get(req.location);
        if (known) {
          probedSources.set(known.fetcher.resolved, prepared.source);
        }
      }
      progress.tickGit();
    };
    const stopListening = listenForInterrupt(answer);
    const run = async () => {
      const [fetched, others] = await Promise.all([
        settleBounded(
          requests,
          prefetchLimit(ctx.opts),
          (req) => requestOrigin(req.resolved),
          async (req, release) => {
            const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
            streamed += wasStreamed ? 1 : 0;
            progress.tick(req.name);
          },
        ),
        Promise.allSettled([
          ...(probes.length > 0
            ? [
                probeGitSources(ctx, probes, fetchers, keys, true).then((res) => {
                  if (res.fallback) {
                    throw new Error(res.fallback);
                  }
                }),
              ]
            : []),
          ...prepares.map(prepareOne),
        ]),
      ]);
      return [...fetched, ...others];
    };
    const outcomes = prepares.length > 0 ? await withProcessEnv(ctx.env, run) : await run();
    stopListening();
    progress.done();
    debugLog(
      `prefetch: ${requests.length} packages (${streamed}` +
        ` streamed), ${prepares.length} Git prepared, ${probes.length}` +
        ` probed in ${Date.now() - prefetchStart}ms`,
    );
    logPrefetchTimeline(prefetchStart, requests.length);
    const failed = outcomes.find((outcome) => outcome.status === 'rejected');
    if (failed) {
      const err = failed.reason;
      const message = (err && (err.code || err.message)) || String(err);
      return {
        fallback: /^git (?:prepare|ingest|probe) failed|^git-miss/.test(message)
          ? message
          : `prefetch failed (${message})`,
      };
    }
    return { downloaded: requests.length, prepared: prepares.length };
  };
  Object.assign(h, {
    probeGitSources,
    prefetchInGitSession,
    prefetchWorker,
    fetchIntoStore,
  });
}
