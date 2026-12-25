const KNOWN_RUN_SCRIPT_MAJORS = new Set([8, 9, 10, 11]);
const SIGNALS_FOR_THE_SCRIPT = ['SIGINT', 'SIGTERM'];
const OWN_SIGNAL_GRACE_MS = 500;
const INTERRUPT_GRACE_MS = 100;

function npmScriptTools(path, npmDir) {
  const runScriptLib = path.dirname(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
  const { version } = require(path.join(runScriptLib, '..', 'package.json'));
  if (!KNOWN_RUN_SCRIPT_MAJORS.has(Number.parseInt(version, 10))) {
    throw new Error(`@npmcli/run-script ${version} is not known`);
  }
  return {
    runScriptLib,
    nodeGyp: require.resolve('node-gyp/bin/node-gyp.js', { paths: [runScriptLib] }),
    nodeGypBin: path.join(runScriptLib, 'node-gyp-bin'),
  };
}

function signalName(number) {
  const { signals } = require('node:os').constants;
  return Object.keys(signals).find((name) => signals[name] === number);
}

function scriptError(failure) {
  const { shell, command, scriptEvent, packageId, path, spawnErrno } = failure;
  const text = (output) => (output === null ? null : output.trim());
  let error;
  if (spawnErrno === null) {
    error = new Error('command failed');
  } else {
    const code = require('node:util').getSystemErrorName(-spawnErrno);
    const syscall = `spawn ${shell}`;
    error = new Error(`${syscall} ${code}`);
    Object.assign(error, { errno: -spawnErrno, code, syscall, path: shell });
    error.spawnargs = ['-c', command];
  }
  Object.assign(error, { cmd: shell, args: ['-c', command] });
  if (spawnErrno === null) {
    const signal = failure.signal === null ? null : signalName(failure.signal);
    Object.assign(error, { code: failure.code, signal });
  }
  const { stdout, stderr } = failure;
  return Object.assign(error, {
    stdout: text(stdout),
    stderr: text(stderr),
    event: scriptEvent,
    script: command,
    pkgid: packageId === null ? undefined : packageId,
    path,
  });
}

function forwardSignalsTo(pid) {
  const forward = (signal) => {
    try {
      process.kill(pid, signal);
    } catch (err) {
      debugLog(`scripts: could not send ${signal} to ${pid} (${err && err.message})`);
    }
  };
  for (const signal of SIGNALS_FOR_THE_SCRIPT) {
    process.on(signal, forward);
  }
  return () => {
    for (const signal of SIGNALS_FOR_THE_SCRIPT) {
      process.removeListener(signal, forward);
    }
  };
}

function dieAsTheScriptDid(number) {
  process.kill(process.pid, signalName(number));
  return new Promise((resolve) => {
    setTimeout(resolve, OWN_SIGNAL_GRACE_MS);
  });
}

function startScriptRunner({ spawn, bin, env, job, handlers }) {
  incHookCounter('spawn_stage2_scripts');
  const child = spawn(bin, ['run-scripts'], {
    stdio: ['inherit', 'inherit', 'inherit', 'pipe'],
    env,
  });
  const socket = child.stdio[3];
  let heard = false;
  let last = null;
  let stopForwarding = null;
  let working = Promise.resolve();
  const answer = () => socket.write('\n');
  const own = {
    running: ({ pid }) => {
      stopForwarding = forwardSignalsTo(pid);
    },
    exited: () => {
      if (stopForwarding) {
        stopForwarding();
        stopForwarding = null;
      }
    },
    'ended-by-signal': ({ signal }) => dieAsTheScriptDid(signal).then(answer),
  };
  const stop = () => {
    if (!stopForwarding && !last) {
      child.kill('SIGKILL');
    }
  };
  const finished = new Promise((resolve, reject) => {
    const receive = (message) => {
      heard = true;
      if (message.event === 'done' || message.event === 'failed') {
        last = message;
        return null;
      }
      const handle = own[message.event] || handlers[message.event];
      return handle(message, answer);
    };
    let buffered = '';
    socket.setEncoding('utf8');
    socket.on('data', (chunk) => {
      const lines = (buffered + chunk).split('\n');
      buffered = lines.pop();
      for (const line of lines) {
        try {
          const handling = receive(JSON.parse(line));
          if (handling) {
            working = Promise.all([working, handling]);
            working.catch((err) => {
              child.kill('SIGKILL');
              reject(err);
            });
          }
        } catch (err) {
          child.kill('SIGKILL');
          reject(err);
        }
      }
    });
    socket.on('error', (err) => debugLog(`scripts: runner socket ${err && err.message}`));
    child.on('error', (err) => resolve({ heard, last: null, reason: err.message }));
    child.on('close', (code, signal) => {
      own.exited();
      process.removeListener('exit', stop);
      const reason = `exited with ${signal || code}`;
      const ended = () => working.then(() => resolve({ heard, last, reason }), reject);
      if (!last && Object.hasOwn(INTERRUPT_SIGNALS, signal || '')) {
        setTimeout(ended, INTERRUPT_GRACE_MS);
      } else {
        ended();
      }
    });
  });
  process.once('exit', stop);
  socket.write(`${JSON.stringify(job)}\n`);
  return { finished, stop };
}
