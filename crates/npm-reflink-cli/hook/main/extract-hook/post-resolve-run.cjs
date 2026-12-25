function runPostResolve(x, r, input, pending = new Map(), git = null) {
  const { postResolve, spawn, bin, path, fs, resolvePrefetched } = x;
  const following = pending.size > 0;
  return new Promise((resolve) => {
    const debug = isDebugEnabled();
    const counters = isCountersEnabled();
    const spawnedAt = Date.now();
    let settled = false;
    const finish = (answer) => {
      if (settled) {
        return;
      }
      settled = true;
      if (debug) {
        const status =
          answer.result && typeof answer.result.status === 'string'
            ? answer.result.status
            : answer.unsettled
              ? 'unsettled'
              : 'error';
        debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
      }
      resolve(answer);
    };
    let publishing = false;
    let rolledBack = false;
    const fail = (why) => {
      if (publishing && !rolledBack) {
        finish({ unsettled: why });
      } else {
        finish({ error: rolledBack ? `${why}, rolled back` : why });
      }
    };
    const stagingTag = require('node:crypto').randomBytes(16).toString('hex');
    const args = postResolve.args.slice();
    const sep = args.indexOf('--');
    args.splice(
      sep === -1 ? args.length : sep,
      0,
      '--staging-tag',
      stagingTag,
      ...(following ? ['--prefetch-session', '--prefetch'] : []),
      ...(git ? ['--git-session'] : []),
    );
    const announced = new Set();
    let child;
    try {
      incHookCounter('spawn_fast_path');
      child = spawn(bin, args, {
        stdio: ['pipe', 'pipe', debug || counters ? 'inherit' : 'ignore'],
        windowsHide: true,
      });
    } catch (err) {
      finish({ error: `spawn error (${err && (err.code || err.message)})` });
      return;
    }
    let answerText = '';
    let partial = '';
    let size = 0;
    let overflow = false;
    let killer = null;
    const end = () => {
      child.stdin.end();
      if (!killer) {
        killer = setTimeout(() => child.kill('SIGTERM'), 1000);
      }
    };
    let opened = false;
    let sessionWhy = null;
    const send = (event) => {
      if (!child.stdin.writableEnded && !child.stdin.destroyed) {
        child.stdin.write(`${JSON.stringify(event)}\n`);
      }
    };
    const followSession = async (line) => {
      let opening = null;
      try {
        opening = JSON.parse(line);
      } catch {
      }
      noteStoreRepairs(opening);
      if (!opening || opening.status !== 'prefetch') {
        answerText += `${line}\n`;
        return;
      }
      const requests = Array.isArray(opening.prefetch) ? opening.prefetch : [];
      const waits = [];
      for (const req of requests) {
        const sha512 = req && !req.cacheOnly ? pickSha512(req.integrity) : null;
        const inflight = sha512 && pending.get(sha512);
        if (!inflight) {
          sessionWhy = `no node_modules and ${req && req.location} is not downloading`;
          break;
        }
        waits.push(
          inflight.then(() => {
            if (resolvePrefetched.has(sha512)) {
              send({ stored: req.integrity });
            }
          }),
        );
      }
      if (!sessionWhy && !opening.earlyStaging) {
        sessionWhy = 'no node_modules and still downloading, without early staging';
      }
      if (sessionWhy) {
        end();
        return;
      }
      if (opening.readsBundles) {
        waits.push(...pending.values());
      }
      const waitStart = Date.now();
      debugLog(
        `post-resolve fast-path: staging while ${waits.length} of ${pending.size}` +
          ' downloads finish',
      );
      await Promise.all(waits);
      debugLog(`post-resolve fast-path: downloads finished in ${Date.now() - waitStart}ms`);
      send({ fetched: true });
    };
    const followGitSession = async (line) => {
      let question = null;
      try {
        question = JSON.parse(line);
      } catch {
      }
      if (!git.asks(question)) {
        answerText += `${line}\n`;
        return;
      }
      let reply;
      gate.pause();
      try {
        reply = await git.reply(question);
      } catch (err) {
        reply = { fallback: `git session failed (${err && err.message})` };
      }
      if (reply.fallback) {
        sessionWhy = reply.fallback;
        end();
        return;
      }
      gate.resume();
      send(reply.keys);
    };
    const gate = postResolveGrant({
      timeout: postResolve.timeout,
      grant: () => {
        publishing = true;
        child.stdin.end('{"publish":true}\n');
      },
      refuse: end,
    });
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      size += chunk.length;
      if (size > 64 * 1024 * 1024) {
        if (!overflow && gate.withdraw()) {
          end();
        }
        overflow = true;
        return;
      }
      const lines = (partial + chunk).split('\n');
      partial = lines.pop();
      for (const line of lines) {
        const trimmed = line.trim();
        if (trimmed === '{"notice":"publishing"}') {
          gate.ask();
        } else if (trimmed === '{"notice":"rolledBack"}') {
          rolledBack = true;
        } else if (trimmed.startsWith('{"notice":"staging"')) {
          let notice = null;
          try {
            notice = JSON.parse(trimmed);
          } catch {
          }
          const abs =
            notice && notice.notice === 'staging'
              ? ownedStagingPath(path, postResolve.cwd, notice.path, child.pid, stagingTag)
              : null;
          if (abs) {
            announced.add(abs);
          } else {
            debugLog(
              `post-resolve fast-path: ignored a staging notice ${JSON.stringify(trimmed)}`,
            );
          }
        } else if (following && !opened) {
          opened = true;
          followSession(trimmed);
        } else if (git) {
          followGitSession(trimmed);
        } else {
          answerText += `${line}\n`;
        }
      }
    });
    const stop = () => {
      gate.withdraw();
      clearTimeout(killer);
      child.stdin.destroy();
    };
    child.on('error', (err) => {
      stop();
      fail(`spawn error (${err && (err.code || err.message)})`);
    });
    child.on('close', (code, signal) => {
      stop();
      if (!publishing && announced.size > 0) {
        reclaimStaging(fs, path, announced, bin, 'post-resolve fast-path');
      }
      if (overflow) {
        fail('fast-path answer too large');
      } else if (sessionWhy && !publishing) {
        fail(sessionWhy);
      } else if (gate.timedOut && (signal || code !== 0)) {
        fail(`fast-path timed out after ${postResolve.timeout} ms`);
      } else if (signal) {
        fail(`terminated by signal ${signal}`);
      } else if (code !== 0) {
        fail(`fast-path exited with status ${code}`);
      } else {
        let parsed;
        try {
          parsed = JSON.parse((answerText + partial).trim());
        } catch (err) {
          fail(`invalid JSON (${err && err.message})`);
          return;
        }
        if (!parsed || typeof parsed !== 'object') {
          fail('non-object JSON response');
          return;
        }
        noteStoreRepairs(parsed);
        if (
          publishing &&
          !rolledBack &&
          parsed.status !== 'done' &&
          parsed.status !== 'noop'
        ) {
          fail(`status=${parsed.status} after it began publishing`);
        } else {
          finish({ result: parsed });
        }
      }
    });
    child.stdin.on('error', () => {});
    child.stdin.write(`${Buffer.byteLength(input)}\n`);
    child.stdin.write(input);
  });
}
