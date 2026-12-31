function attachGitExtract(x) {
  const {
    getFetcher,
    pacote,
    ensureClonesTracked,
    tarballFallsBack,
    npmConfig,
    stats,
    npmVersion,
    ensureClient,
    probedSources,
    fs,
    path,
    needsMutableForProjectScripts,
    recordStoreDest,
    clonedSpecs,
  } = x;
  function extractPrepared(spec, dest, opts) {
    const finished = takeGitPreparation(finishedGitPreparations, opts && opts.resolved);
    if (!finished) {
      return null;
    }
    debugLog(`git prepare already ran, not repeated: ${dest}`);
    const fetcher = getFetcher(spec, opts);
    Object.assign(fetcher, { integrity: finished.integrity, preferOnline: false });
    return fetcher.extract(dest).then((result) => {
      for (const args of finished.warnings) {
        process.emit('log', 'warn', ...args);
      }
      return result;
    });
  }
  function gitExtract(spec, dest, opts) {
    const fetcher = getFetcher(spec, opts);
    const { cacheable, hosted, tarballUrl } = gitFetchFacts(
      pacote,
      fetcher,
      process.env,
      ensureClonesTracked() && Boolean(tarballFallsBack),
    );
    const config = cacheable ? gitChildConfig(npmConfig, fetcher, process.env) : null;
    if (!config) {
      if (cacheable) {
        debugLog(`git cache off: npm config unavailable ${dest}`);
      }
      stats.bypass += 1;
      return fetcher.extract(dest);
    }

    const key = gitMemoKey({
      npmVersion,
      env: process.env,
      resolved: opts.resolved,
      ignoreScripts: opts.ignoreScripts,
      config,
    });
    const worker = ensureClient(opts);
    const umask = opts.umask;
    return (async () => {
      let source = 'clone';
      let reason = null;
      let answered = false;
      if (hosted) {
        const found = await worker.request({ op: 'git-lookup', key });
        answered = Boolean(found);
        const recorded = found && found.ok && Array.isArray(found.sources) ? found.sources : [];
        const probed = probedSources.get(fetcher.resolved);
        if (recorded.length && !probed) {
          stats.gitProbe += 1;
        }
        source = recorded.length
          ? probed ||
            (await probeHostedTarball(
              { fs, path, pacote, fallsBack: tarballFallsBack },
              fetcher,
              tarballUrl,
            ))
          : null;
        if (!found || !found.ok) {
          reason = found ? found.error : 'worker unavailable';
        } else if (!recorded.length) {
          reason = 'not-recorded';
        } else if (!source) {
          reason = 'probe failed';
        } else if (!recorded.includes(source)) {
          reason = `not-recorded for ${source}`;
          source = null;
        }
      }
      if (source) {
        const mutable = await needsMutableForProjectScripts(opts);
        const res = await worker.request({
          op: 'git-extract',
          key: { ...key, source },
          dest,
          mutable,
        ignoreScripts: x.scriptsSkipped(dest, opts),
          umask,
        });
        answered = Boolean(res);
        if (res && res.ok && res.hit) {
          stats.gitHit += 1;
          recordStoreDest(dest);
          debugLog(`git hit (${res.source}${res.mutable ? ', mutable' : ''}, ${source}) ${dest}`);
          for (const args of packWarningsOf(res)) {
            process.emit('log', 'warn', ...args);
          }
          return {
            resolved: fetcher.resolved,
            integrity: res.integrity,
            from: fetcher.from,
          };
        }
        reason = res ? res.reason || res.error : 'worker unavailable';
      }
      stats.gitMiss += 1;
      debugLog(`git miss (${reason}) ${dest}`);
      const prepared = extractPrepared(spec, dest, opts);
      if (prepared) {
        return prepared;
      }
      clonedSpecs.delete(fetcher.spec);
      const { value: result, warnings } = await collectPackWarnings(() => fetcher.extract(dest));
      const produced = clonedSpecs.has(fetcher.spec) || !hosted ? 'clone' : 'tarball';
      const integrity = pickSha512(result && result.integrity);
      if (answered && integrity && !worker.dead) {
        worker
          .request(
            {
              op: 'git-ingest',
              key: { ...key, source: produced },
              integrity,
              packWarnings: warnings,
            },
            { background: true },
          )
          .then((ingested) => {
            debugLog(
              `git ingest ${produced} ${
                ingested
                  ? ingested.ok
                    ? `${ingested.ingested} recorded=${ingested.recorded}`
                    : `failed: ${ingested.error}`
                  : 'skipped (worker unavailable)'
              }` + ` ${dest}`,
            );
          });
      }
      return result;
    })();
  }
  Object.assign(x, { gitExtract, extractPrepared });
}
