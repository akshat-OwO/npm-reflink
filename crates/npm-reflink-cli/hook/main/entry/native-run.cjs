function attachNativeRun(h) {
  const { nativeFetchMs, prefetchArgs, startedAt, spawn, bin, timeout, prepareRun, readRun } = h;

  const whenRunAnswers = (args, onNotice, onInterrupt) =>
    new Promise((resolve) => {
      const run = prepareRun(args);
      const [stdin, stdout, stderr, ...display] = run.stdio;
      let child;
      try {
        child = spawn(bin, run.args, {
          stdio: [stdin, stdout, stderr === 'pipe' ? 'ignore' : stderr, ...display],
          windowsHide: true,
        });
      } catch (error) {
        resolve(readRun(run, { error }));
        return;
      }
      let answer = '';
      let error;
      const stop = (reason) => {
        error ??= reason;
        child.kill('SIGTERM');
      };
      const timer = setTimeout(
        () => stop({ code: 'ETIMEDOUT' }),
        timeout + nativeFetchMs,
      );
      onInterrupt((signal) => child.kill(signal));
      child.once('error', (err) => {
        error ??= err;
        clearTimeout(timer);
        resolve(readRun(run, { error }));
      });
      child.stdout?.setEncoding('utf8').on('data', (chunk) => {
        answer += chunk;
        for (;;) {
          const notice = /^\{"notice":"([a-z-]+)"\}\n/.exec(answer);
          if (!notice) {
            break;
          }
          answer = answer.slice(notice[0].length);
          onNotice(notice[1]);
        }
        if (answer.length > MOST_ANSWER_BYTES) {
          stop({ code: 'ENOBUFS' });
        }
      });
      child.once('close', (status, signal) => {
        clearTimeout(timer);
        resolve(readRun(run, { error, status, signal, stdout: answer }));
      });
    });


  const runNatively = async () => {
    let forward = null;
    let modules = null;
    const args = [...prefetchArgs, '--native-fetch-ms', String(nativeFetchMs)];
    const answering = whenRunAnswers(
      args,
      (notice) => onNotice(notice),
      (send) => {
        forward = send;
      },
    );
    const onNotice = (notice) => {
      if (!canLoadLaterPart()) {
        return;
      }
      modules ??= laterPart().npmModulesInSteps(h);
      if (notice === 'checking-certificate') {
        modules.start();
      } else {
        modules.stop();
      }
    };
    const signal = 'SIGINT';
    let interrupted = false;
    const interrupt = () => {
      interrupted = true;
      if (forward) {
        forward(signal);
      }
    };
    process.on(signal, interrupt);
    const end = () => {
      process.removeListener(signal, interrupt);
      if (process.listenerCount(signal) === 0) {
        process.kill(process.pid, signal);
      }
    };
    const answer = await answering;
    if (modules) {
      modules.stop();
      h.npmModules = modules;
    }
    if (answer.result && answer.result.status === 'interrupted') {
      writeInterrupted(startedAt, 'node_modules unchanged', {
        color: answer.result.color !== false,
        silent: Boolean(answer.result.silent),
      });
      interrupted = true;
    }
    if (interrupted || answer.signal === signal) {
      end();
    }
    process.removeListener(signal, interrupt);
    return answer;
  };

  Object.assign(h, { runNatively });
}
