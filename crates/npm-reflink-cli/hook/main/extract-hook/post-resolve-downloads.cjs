function postResolveRequestKey(req) {
  const sha512 = !req.cacheOnly && pickSha512(req.integrity);
  return sha512 || `${req.integrity}\0${req.spec || req.resolved}`;
}

function postResolveDownloads(x, arb, pending, fresh) {
  const { resolveInflight, resolvePrefetched, ensureClient, spawn, bin, pacote } = x;
  const opts = { ...arb.options, retry: { ...arb.options.retry, retries: 0 } };
  const packuments = { pacote, getFetcher: x.getFetcher, opts };
  const cached = new Set();
  const caching = new Set();
  const followed = new Set(pending.keys());
  let leftToNpm = false;

  const download = async (req, onDownloaded) => {
    const spec = req.spec || `${req.name}@${req.resolved}`;
    const requestOpts = {
      ...opts,
      resolved: req.resolved,
      ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
      ...(req.isRoot ? { _isRoot: true } : {}),
    };
    await askOncePerPackument(packuments, req);
    if (req.cacheOnly) {
      const cacheOpts = { ...requestOpts, integrity: req.integrity || null };
      const verified = await fetchIntoCache(x.getFetcher, spec, cacheOpts, req.sha1NpmIgnores);
      onDownloaded();
      if (!leftToNpm) {
        await unpackFromCache(ensureClient(opts), req.location, verified);
      }
      return;
    }
    await downloadIntoStore({
      spawn,
      bin,
      pacote,
      worker: ensureClient(opts),
      spec,
      opts: requestOpts,
      integrity: req.integrity,
      onDownloaded,
    });
  };

  const run = async ({ req, key, finish }, release) => {
    let downloaded = release;
    try {
      if (req.cacheOnly) {
        if (leftToNpm) {
          pending.delete(key);
          return;
        }
        caching.add(
          new Promise((resolve) => {
            downloaded = () => {
              release();
              resolve();
            };
          }),
        );
      }
      await download(req, downloaded);
      (req.cacheOnly ? cached : resolvePrefetched).add(key);
    } catch (err) {
      fastPathFailed.add(key);
      debugLog(`post-resolve fast-path: ${req.location}: ${err && (err.code || err.message)}`);
    } finally {
      downloaded();
      finish();
    }
  };

  const track = (job) => {
    const { req, key } = job;
    job.done = new Promise((resolve) => {
      job.finish = () => {
        if (resolveInflight.get(key) === job.done) {
          resolveInflight.delete(key);
        }
        resolve();
      };
    });
    if (!req.cacheOnly) {
      resolveInflight.set(key, job.done);
    }
    return job.done;
  };

  const followAndAskAgain = (job) => {
    const { req, key } = job;
    const settled = pending.get(key).then(() => {
      if (leftToNpm || resolvePrefetched.has(key) || fastPathFailed.has(key)) {
        return null;
      }
      debugLog(`post-resolve fast-path: ${req.location}: asking once more`);
      track(job);
      return run(job, () => {});
    });
    pending.set(key, settled);
  };

  const start = (requests) => {
    leftToNpm = false;
    const jobs = [];
    const queued = new Set();
    for (const req of requests) {
      const key = postResolveRequestKey(req);
      if (followed.delete(key)) {
        followAndAskAgain({ req, key });
        continue;
      }
      if (pending.has(key) || queued.has(key)) {
        continue;
      }
      queued.add(key);
      if (fastPathFailed.has(key)) {
        return `${req.location} failed to download`;
      }
      jobs.push({ req, key });
    }
    for (const job of jobs) {
      pending.set(job.key, track(job));
    }
    if (jobs.length > 0) {
      debugLog(`post-resolve fast-path: downloading ${jobs.length} missing packages`);
    }
    expectPackuments(
      packuments,
      ensureClient(opts),
      jobs.map(({ req }) => req),
    );
    const origin = ({ req }) => requestOrigin(req.resolved || req.packument);
    settleBounded(jobs, prefetchLimit(opts), origin, run);
    return null;
  };

  const stored = async (requests, onStored = () => {}) => {
    let failed = null;
    const waits = requests.map(async (req) => {
      const key = postResolveRequestKey(req);
      await pending.get(key);
      if (!cached.has(key) && !resolvePrefetched.has(key)) {
        failed = failed || `${req.location} failed to download`;
        throw new Error(failed);
      }
      onStored(req);
    });
    await Promise.all(waits).catch(() => {});
    return failed;
  };

  const leaveToNpm = async () => {
    leftToNpm = true;
    await Promise.all(caching);
  };

  return {
    allowed: process.env.NPM_REFLINK_PREFETCH !== '0' && !opts.offline,
    follows: () => fresh && pending.size > 0,
    count: () => pending.size,
    running: () => [...pending.keys()].filter((key) => resolveInflight.has(key)).length,
    all: () => Promise.all(pending.values()),
    start,
    stored,
    leaveToNpm,
  };
}

async function runPostResolveDownloading(x, r, input, { downloads, fresh }, git) {
  const asked = new Set();
  let hasPlannedAgain = false;
  for (;;) {
    const running = downloads.running();
    const answer = await runPostResolve(x, r, input, downloads, git);
    const round = answer.result;
    const lacksPackages =
      round && round.status === 'fallback' && round.reason === 'cache-miss';
    if (lacksPackages && running > 0 && !hasPlannedAgain) {
      hasPlannedAgain = true;
      debugLog(`post-resolve fast-path: planning again after ${running} downloads`);
      await downloads.all();
      continue;
    }
    if (!round || round.status !== 'prefetch') {
      if (!round || round.status === 'fallback') {
        await Promise.all([downloads.leaveToNpm(), git && git.leaveToNpm()]);
      }
      return answer;
    }
    let why = postResolveRoundDecline(round, { asked, fresh }) || downloads.start(round.prefetch);
    if (!why && !fresh) {
      why = await downloads.stored(round.prefetch);
    }
    if (why) {
      await downloads.leaveToNpm();
      return { error: why };
    }
  }
}

function postResolveRoundDecline(round, { asked, fresh, opening = false }) {
  const requests = Array.isArray(round.prefetch) ? round.prefetch : [];
  if (requests.length === 0 && !opening) {
    return 'status=prefetch without packages';
  }
  if (fresh && !round.earlyStaging) {
    return 'no node_modules and still downloading, without early staging';
  }
  const keys = requests.map(postResolveRequestKey);
  const again = keys.findIndex((key) => asked.has(key));
  if (again !== -1) {
    return `${requests[again].location} is still missing after downloading it`;
  }
  for (const key of keys) {
    asked.add(key);
  }
  return null;
}
