async function downloadIntoStore({
  spawn,
  bin,
  pacote,
  worker,
  spec,
  opts,
  integrity,
  onDownloaded,
  fetcher,
}) {
  let streaming = null;
  const handler = (stream) =>
    new Promise((resolve, reject) => {
      let buffered = [];
      let size = 0;
      let child = null;
      let sink = null;
      let paused = false;
      const unpause = () => {
        if (paused) {
          paused = false;
          stream.resume();
        }
      };
      const detach = () => {
        sink = null;
        unpause();
      };
      const start = () => {
        let out = '';
        try {
          incHookCounter('spawn_ingest_stream');
          child = spawn(bin, ['ingest-stream', '--integrity', integrity], {
            stdio: ['pipe', 'pipe', isCountersEnabled() ? 'inherit' : 'ignore'],
            windowsHide: true,
          });
        } catch {
          child = null;
          streaming = null;
          return;
        }
        sink = child.stdin;
        sink.on('error', detach);
        sink.on('close', detach);
        streaming = new Promise((done) => {
          child.stdout.setEncoding('utf8');
          child.stdout.on('data', (chunk) => {
            out += chunk;
          });
          child.on('error', () => {
            detach();
            done(null);
          });
          child.on('close', () => {
            detach();
            try {
              done(JSON.parse(out.trim()));
            } catch {
              done(null);
            }
          });
        });
        for (const chunk of buffered) {
          if (sink) {
            sink.write(chunk);
          }
        }
        buffered = null;
      };
      stream.on('data', (chunk) => {
        if (sink) {
          if (!sink.write(chunk) && sink) {
            paused = true;
            stream.pause();
            sink.once('drain', unpause);
          }
          return;
        }
        if (!buffered) {
          return;
        }
        buffered.push(chunk);
        size += chunk.length;
        if (size > STREAM_INGEST_BYTES) {
          start();
        }
      });
      stream.on('end', () => {
        noteTimeline('lastByte');
        if (sink) {
          sink.end();
        }
        resolve();
      });
      stream.on('error', (err) => {
        if (child) {
          child.stdin.destroy();
        }
        reject(err);
      });
    });
  try {
    if (fetcher) {
      await fetcher.tarballStream(handler);
    } else {
      await pacote.tarball.stream(spec, handler, { ...opts, integrity });
    }
  } finally {
    if (onDownloaded) {
      onDownloaded();
    }
  }
  const streamed = streaming ? await streaming : null;
  if (
    streamed &&
    streamed.ok &&
    (streamed.ingested === 'streamed' || streamed.ingested === 'present')
  ) {
    return streamed.ingested;
  }
  const res = await worker.request({ op: 'ingest-cached', integrity });
  if (!res || !res.ok || (res.ingested !== 'cacache' && res.ingested !== 'present')) {
    throw new Error(`ingest: ${res ? res.error || res.ingested : 'worker unavailable'}`);
  }
  return res.ingested;
}

async function fetchIntoCache(getFetcher, spec, opts, sha1 = null) {
  const fetcher = getFetcher(spec, opts);
  let contents;
  await fetcher.tarballStream(
    (stream) =>
      new Promise((resolve, reject) => {
        if (sha1) {
          contents = require('node:crypto').createHash('sha1');
          stream.on('data', (chunk) => contents.update(chunk));
        }
        stream.on('end', () => {
          noteTimeline('lastByte');
          resolve();
        });
        stream.on('error', reject);
        stream.resume();
      }),
  );
  if (sha1 && `sha1-${contents.digest('base64')}` !== sha1) {
    throw new Error("the lockfile's sha1 belongs to other contents");
  }
  return fetcher.integrity && String(fetcher.integrity);
}

async function unpackFromCache(worker, location, verified) {
  const sha512 = pickSha512(verified);
  const sha1 = sha512 ? null : sha1OnlyIntegrity(verified);
  if (!sha512 && !sha1) {
    return;
  }
  const res = await worker.request(
    sha512 ? { op: 'ingest-cached', integrity: sha512 } : { op: 'bridge', integrity: sha1 },
  );
  if (!res || !res.ok || res.ingested === 'not-cached') {
    debugLog(
      `prefetch: ${location} not unpacked yet` +
        ` (${res ? res.error || res.ingested : 'worker unavailable'})`,
    );
  }
}

async function withProcessEnv(env, fn) {
  const saved = { ...process.env };
  const apply = (target) => {
    for (const name of Object.keys(process.env)) {
      if (!Object.hasOwn(target, name)) {
        delete process.env[name];
      }
    }
    for (const [name, value] of Object.entries(target)) {
      if (value !== undefined && process.env[name] !== String(value)) {
        process.env[name] = String(value);
      }
    }
  };
  apply(env);
  try {
    return await fn();
  } finally {
    apply(saved);
  }
}

async function prepareGitDependency({ getFetcher, Arborist, clonedSpecs }, spec, opts, hosted) {
  const fetcher = getFetcher(spec, { ...opts, Arborist });
  const pack = () =>
    fetcher.tarballStream(
      (stream) =>
        new Promise((resolve, reject) => {
          stream.on('error', reject);
          stream.on('end', resolve);
          stream.resume();
        }),
    );
  const { warnings } = await collectPackWarnings(pack, { aheadOfNpm: true });
  const source = !hosted || clonedSpecs.has(fetcher.spec) ? 'clone' : 'tarball';
  const integrity = pickSha512(fetcher.integrity && String(fetcher.integrity));
  return { integrity, source, warnings };
}

async function prepareIntoGitMemo(
  { preparation, opts, worker, keys, fetchers, probedSources },
  node,
) {
  const { location, resolved } = node;
  const entry = keys.nodes[location];
  let prepared;
  try {
    prepared = await prepareGitDependency(
      preparation,
      `${node.name}@${resolved}`,
      { ...opts, resolved, integrity: null, _isRoot: Boolean(node.rootDependency) },
      Boolean(entry.hosted),
    );
  } catch (err) {
    leaveGitPreparation(failedGitPreparations, resolved, err);
    const message = String((err && (err.code || err.message)) || err).split('\n')[0];
    throw new Error(`git prepare failed for ${location} (${message})`);
  }
  const { integrity, source, warnings } = prepared;
  if (!integrity) {
    throw new Error(`git prepare failed for ${location} (no SHA-512)`);
  }
  const ingested = await worker.request({
    op: 'git-ingest',
    key: { ...entry.key, source },
    integrity,
    packWarnings: warnings,
  });
  const notCached = ingested && ingested.ok && !ingested.recorded;
  if (!notCached) {
    leaveGitPreparation(finishedGitPreparations, resolved, { integrity, warnings });
  }
  if (!ingested || !ingested.ok || !ingested.recorded) {
    const why = ingested ? ingested.error || ingested.ingested : 'worker unavailable';
    throw new Error(`git ingest failed for ${location} (${why})`);
  }
  debugLog(`git prepared ${source} ${location}`);
  if (entry.hosted) {
    entry.source = source;
    const known = fetchers.get(location);
    if (known) {
      probedSources.set(known.fetcher.resolved, source);
    }
  }
}
