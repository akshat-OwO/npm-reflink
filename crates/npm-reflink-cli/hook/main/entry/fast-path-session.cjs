function attachFastPathSession(h) {
  const {
    prefetchArgs,
    fpArgs,
    path,
    cwd,
    spawn,
    bin,
    debug,
    counters,
    parseAnswer,
    showAnswerProgress,
    timeout,
    fs,
  } = h;
  const startGitSession = () => startSession(['--git-session', ...prefetchArgs]);

  const startSession = (flags, detached = false, stagingTag = null) => {
    const args = fpArgs.slice();
    const sep = args.indexOf('--');
    args.splice(sep === -1 ? args.length : sep, 0, ...flags);
    const answers = [];
    const waiting = [];
    const exitWaiting = [];
    let answered = 0;
    let buffered = '';
    let failure = null;
    let exit = null;
    let timer = null;
    const announced = new Set();
    let granted = false;
    let publishing = false;
    let withdrawn = false;
    const settle = () => {
      while (waiting.length > 0 && (answers.length > 0 || failure)) {
        waiting.shift()(answers.length > 0 ? answers.shift() : { error: failure });
      }
      if (waiting.length === 0 && timer) {
        clearTimeout(timer);
        timer = null;
      }
    };
    const fail = (reason) => {
      if (!failure) {
        failure = reason;
      }
      settle();
    };
    let child = null;
    const terminate = () => {
      if (publishing || !child || exit) {
        return;
      }
      withdrawn = true;
      child.kill('SIGTERM');
    };
    const onNotice = (notice) => {
      if (!stagingTag || !child) {
        return;
      }
      if (notice.notice === 'staging') {
        const abs = ownedStagingPath(path, cwd, notice.path, child.pid, stagingTag);
        if (abs) {
          announced.add(abs);
        } else {
          debugLog(`prefetch session: ignored a staging notice for ${JSON.stringify(notice.path)}`);
        }
      } else if (notice.notice === 'publishing' && !withdrawn && !exit) {
        granted = true;
        publishing = true;
        try {
          child.stdin.write('{"publish":true}\n');
        } catch (err) {
          fail(`write failed (${err && err.message})`);
        }
      }
    };
    try {
      incHookCounter('spawn_fast_path');
      child = spawn(bin, args, {
        stdio: ['pipe', 'pipe', debug || counters ? 'inherit' : 'ignore'],
        windowsHide: true,
        detached,
      });
    } catch (err) {
      fail(`spawn error (${err && (err.code || err.message)})`);
    }
    if (child) {
      child.on('error', (err) => fail(`spawn error (${err && (err.code || err.message)})`));
      child.on('close', (code, signal) => {
        exit = { code, signal };
        fail(
          signal
            ? `terminated by signal ${signal}`
            : code === 0
              ? 'fast-path exited without an answer'
              : `fast-path exited with status ${code}`,
        );
        for (const resolve of exitWaiting.splice(0)) {
          resolve();
        }
      });
      child.stdin.on('error', () => {});
      child.stdout.setEncoding('utf8');
      child.stdout.on('data', (chunk) => {
        buffered += chunk;
        let newline = buffered.indexOf('\n');
        while (newline !== -1) {
          const answer = parseAnswer(buffered.slice(0, newline));
          buffered = buffered.slice(newline + 1);
          newline = buffered.indexOf('\n');
          const result = answer.result;
          if (result && typeof result.notice === 'string' && !Object.hasOwn(result, 'status')) {
            onNotice(result);
            continue;
          }
          answered += 1;
          publishing = false;
          showAnswerProgress(result);
          answers.push(answer);
        }
        if (buffered.length > 64 * 1024 * 1024) {
          fail('fast-path answer too large (ENOBUFS)');
          child.kill();
        }
        settle();
      });
    }
    const exited = (force = true) => {
      if (exit || !child) {
        return Promise.resolve();
      }
      const killer = force ? setTimeout(terminate, timeout) : null;
      return new Promise((resolve) => exitWaiting.push(resolve)).finally(() => {
        if (killer) {
          clearTimeout(killer);
        }
      });
    };
    return {
      get answered() {
        return answered;
      },
      get ended() {
        return Boolean(exit) || failure !== null;
      },
      get failure() {
        return failure;
      },
      get publishing() {
        return publishing;
      },
      next() {
        return new Promise((resolve) => {
          waiting.push(resolve);
          if (!timer && child && !exit) {
            timer = setTimeout(() => {
              timer = null;
              terminate();
            }, timeout);
          }
          settle();
        });
      },
      send(keys) {
        try {
          child.stdin.write(`${JSON.stringify(keys)}\n`);
        } catch (err) {
          fail(`write failed (${err && err.message})`);
        }
      },
      async finish() {
        await exited();
        if (!exit) {
          return { error: failure || 'fast-path did not start' };
        }
        if (exit.signal) {
          return { error: `terminated by signal ${exit.signal}` };
        }
        return exit.code === 0 ? {} : { error: `fast-path exited with status ${exit.code}` };
      },
      close() {
        if (timer) {
          clearTimeout(timer);
          timer = null;
        }
        if (child && !exit) {
          try {
            child.stdin.end();
            terminate();
          } catch {
          }
        }
      },
      release() {
        if (timer) {
          clearTimeout(timer);
          timer = null;
        }
        if (child && !exit) {
          withdrawn = true;
          try {
            child.stdin.end();
          } catch {
          }
        }
      },
      async stop(kill) {
        if (kill) {
          this.close();
        } else {
          this.release();
        }
        await exited(kill);
        this.reclaim();
      },
      whenExited() {
        return exited(false);
      },
      interrupt(signal) {
        if (child && !exit && !publishing) {
          withdrawn = true;
          try {
            child.kill(signal);
          } catch {
          }
        }
      },
      reclaim() {
        if (!child || !exit || granted || announced.size === 0) {
          return 0;
        }
        return reclaimStaging(fs, path, announced, bin, 'prefetch session');
      },
    };
  };
  Object.assign(h, { startGitSession, startSession });
}
