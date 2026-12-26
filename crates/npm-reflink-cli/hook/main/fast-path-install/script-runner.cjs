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

function scriptEnd({ code, signal, spawnErrno }) {
  if (spawnErrno !== null) {
    return { code: require('node:util').getSystemErrorName(-spawnErrno), signal: undefined };
  }
  return { code, signal: signal === null ? null : signalName(signal) };
}

function logScriptRuns(log, runs, scriptPlan) {
  const ids = [];
  for (const { started, ended } of runs) {
    const { script } = started || ended;
    const { event, location } = scriptPlan[script];
    if (started) {
      ids[script] = started.packageId ?? undefined;
      log.info('run', ids[script], event, location, started.command);
    } else {
      log.info('run', ids[script], event, scriptEnd(ended));
    }
  }
}

function scriptError(failure) {
  const { shell, command, scriptEvent, packageId, path, spawnErrno } = failure;
  const text = (output) => (output === null ? null : output.trim());
  let error;
  if (spawnErrno === null) {
    error = new Error('command failed');
  } else {
    const { code } = scriptEnd(failure);
    const syscall = `spawn ${shell}`;
    error = new Error(`${syscall} ${code}`);
    Object.assign(error, { errno: -spawnErrno, code, syscall, path: shell });
    error.spawnargs = ['-c', command];
  }
  Object.assign(error, { cmd: shell, args: ['-c', command] });
  if (spawnErrno === null) {
    Object.assign(error, scriptEnd(failure));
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

function startScriptRunner({ spawn, bin, env, job, handlers, shouldDieOnSignal = () => true }) {
  incHookCounter('spawn_run_scripts');
  const child = spawn(bin, ['run-scripts'], {
    stdio: ['inherit', 'inherit', 'inherit', 'pipe'],
    env,
  });
  const socket = child.stdio[3];
  let heard = false;
  let last = null;
  let foregroundPid = null;
  let stopForwarding = null;
  let interruptedSignal = null;
  let working = Promise.resolve();
  const answer = () => socket.write('\n');
  const stop = () => {
    if (!last) {
      if (foregroundPid !== null) {
        try {
          process.kill(foregroundPid, 'SIGKILL');
        } catch {
        }
      }
      child.kill('SIGKILL');
    }
  };
  const own = {
    running: ({ pid }) => {
      foregroundPid = pid;
      stopForwarding = forwardSignalsTo(pid);
    },
    exited: () => {
      foregroundPid = null;
      if (stopForwarding) {
        stopForwarding();
        stopForwarding = null;
      }
      if (interruptedSignal !== null && !last) {
        child.kill('SIGKILL');
      }
    },
    'ended-by-signal': ({ signal }) => {
      if (interruptedSignal !== null || !shouldDieOnSignal()) {
        answer();
        return null;
      }
      return dieAsTheScriptDid(signal).then(answer);
    },
  };
  const deferSignal = (signal) => {
    if (foregroundPid !== null && SIGNALS_FOR_THE_SCRIPT.includes(signal)) {
      interruptedSignal = signal;
      return true;
    }
    return false;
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
    const parts = [];
    socket.setEncoding('utf8');
    socket.on('data', (chunk) => {
      if (!chunk.includes('\n')) {
        parts.push(chunk);
        return;
      }
      const combined = parts.length > 0 ? `${parts.join('')}${chunk}` : chunk;
      parts.length = 0;
      const lines = combined.split('\n');
      const tail = lines.pop();
      if (tail) {
        parts.push(tail);
      }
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
    child.on('error', (err) => {
      resolve({ heard, last: null, reason: err.message, interruptedSignal });
    });
    child.on('close', (code, signal) => {
      own.exited();
      process.removeListener('exit', stop);
      const reason = `exited with ${signal || code}`;
      const ended = () =>
        working.then(() => resolve({ heard, last, reason, interruptedSignal }), reject);
      if (!last && interruptedSignal === null && Object.hasOwn(INTERRUPT_SIGNALS, signal || '')) {
        setTimeout(ended, INTERRUPT_GRACE_MS);
      } else {
        ended();
      }
    });
  });
  process.once('exit', stop);
  socket.write(`${JSON.stringify(job)}\n`);
  return { finished, stop, deferSignal };
}
