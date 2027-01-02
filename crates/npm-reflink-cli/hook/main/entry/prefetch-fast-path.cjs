function attachPrefetchFastPath(h) {
  const {
    startSession,
    prefetchArgs,
    fs,
    path,
    npmDir,
    npmVersion,
    parsed,
    prefetchWorker,
    ui,
    listenForInterrupt,
    fetchIntoStore,
    forwardInterrupts,
    debug,
    runFastPath,
    reportReasons,
    postResolveRun,
  } = h;
  const prefetchFastPath = async (first) => {
    if (!Array.isArray(first.prefetch) || first.prefetch.length === 0) {
      return { fallback: 'status=prefetch without packages' };
    }
    const prefetchStart = Date.now();
    const stagingTag = first.earlyStaging
      ? require('node:crypto').randomBytes(8).toString('hex')
      : null;
    const session = stagingTag
      ? startSession(
          ['--prefetch-session', '--staging-tag', stagingTag, ...prefetchArgs],
          true,
          stagingTag,
        )
      : null;
    let following = Boolean(session);
    let running = false;
    try {
      let ctx;
      try {
        ctx = await loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command });
      } catch (err) {
        return { fallback: `prefetch: npm config unavailable (${err && err.message})` };
      }
      const worker = prefetchWorker(ctx);
      const asked = new Set();
      let answer = first;
      let downloaded = first.downloaded || 0;
      let rounds = 0;
      for (;;) {
        const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
        if (requests.length === 0) {
          return { fallback: 'status=prefetch without packages' };
        }
        for (const req of requests) {
          const key = `${req.location}\0${req.spec || req.resolved}`;
          if (asked.has(key)) {
            return { fallback: `prefetch: ${req.location} is still missing after fetching it` };
          }
          asked.add(key);
        }
        const roundStart = Date.now();
        let streamed = 0;
        if (ctx.opts.progress === false && ui) {
          ui.close();
        }
        expectPackuments(ctx, worker, requests);
        const progress = prefetchProgress(requests.length);
        const stopListening = listenForInterrupt(answer);
        let waiting = true;
        const outcomes = await settleBounded(
          requests,
          prefetchLimit(ctx.opts),
          (req) => requestOrigin(req.resolved || req.packument),
          async (req, release) => {
            const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
            streamed += wasStreamed ? 1 : 0;
            if (following && !req.cacheOnly) {
              session.send({ stored: req.integrity });
            }
            if (waiting) {
              progress.tick(req.name);
            }
          },
          { stopOnFailure: true },
        );
        waiting = false;
        stopListening();
        progress.done();
        debugLog(
          `prefetch: ${requests.length} packages in ${Date.now() - roundStart}` +
            `ms (${streamed} streamed)`,
        );
        logPrefetchTimeline(roundStart, requests.length);
        const failed = outcomes.find((outcome) => outcome && outcome.status === 'rejected');
        if (failed) {
          const err = failed.reason;
          return { fallback: `prefetch failed (${err && (err.code || err.message)})` };
        }
        downloaded += requests.length;
        rounds += 1;
        const mayNeedMore = answer.readsBundles || requests.some((req) => req.cacheOnly);
        if (following && session.ended) {
          following = false;
          debugLog(`prefetch: session ended early (${session.failure}), running` +
            ` the Fast-Path again`);
          session.reclaim();
        }
        let res;
        if (following) {
          if (ui) {
            ui.start('Installing from store');
          }
          const runStart = Date.now();
          running = true;
          session.send(mayNeedMore ? { fetched: true, cacheOnly: true } : { fetched: true });
          const stopForwarding = forwardInterrupts(session);
          res = await session.next();
          stopForwarding();
          running = false;
          if (debug) {
            const runStatus =
              res.result && typeof res.result.status === 'string' ? res.result.status : 'error';
            debugLog(`timeline fast-path start=${runStart} end=${Date.now()} status=${runStatus}`);
          }
        } else {
          res = runFastPath(mayNeedMore ? prefetchArgs : []);
        }
        if (!res.result) {
          return { fallback: res.error };
        }
        const { status } = res.result;
        if (status === 'done' || status === 'noop') {
          if (following) {
            const exited = await session.finish();
            if (exited.error) {
              return { fallback: exited.error };
            }
          }
          if (rounds > 1) {
            debugLog(`prefetch: ${downloaded} packages in ${Date.now() - prefetchStart}ms in all`);
          }
          return { result: res.result, warnings: [], downloaded };
        }
        if (mayNeedMore && status === 'prefetch') {
          answer = res.result;
          continue;
        }
        reportReasons(res.result);
        return {
          fallback: `status=${status} reason=${res.result.reason || 'unknown'}`,
          postResolve: postResolveRun(res.result),
        };
      }
    } finally {
      if (session) {
        await session.stop(running);
      }
    }
  };
  Object.assign(h, { prefetchFastPath });
}
