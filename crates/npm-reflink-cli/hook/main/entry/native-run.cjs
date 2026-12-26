const CERTIFICATE_CHECK_MS = 20_000;
const NPM_MODULES_IN_LOAD_ORDER = [
  'proc-log',
  'semver',
  'graceful-fs',
  'minipass',
  'ssri',
  'minizlib',
  'glob',
  '@npmcli/fs',
  'cacache',
  'tar',
  '@npmcli/redact',
  '@npmcli/config',
  '@npmcli/config/lib/definitions',
  '@npmcli/package-json',
  '@npmcli/git',
  '@npmcli/run-script',
  'minipass-fetch',
  '@npmcli/agent',
  'make-fetch-happen',
  'npm-registry-fetch',
  'pacote',
  'bin-links',
  'postcss-selector-parser',
  '@npmcli/query',
  '@npmcli/metavuln-calculator',
  'npm-audit-report',
];

function npmModulesInSteps({ fs, path, npmDir }) {
  const steps = [
    () => readNpmCompileCache(npmDir),
    () => findNpmModulesFaster(npmDir),
    () => loadRareModulesWhenUsed(npmDir),
    () => installPackumentIndexHook(fs, path, npmDir),
    () => installResolutionWrappers(path, npmDir),
    () => require('node:https'),
    ...NPM_MODULES_IN_LOAD_ORDER.map(
      (name) => () => require(require.resolve(name, { paths: [npmDir] })),
    ),
  ];
  let running = false;
  const step = () => {
    if (!running || steps.length === 0) {
      return;
    }
    try {
      steps.shift()();
    } catch {
    }
    setImmediate(step);
  };
  return {
    start() {
      if (!running) {
        running = true;
        setImmediate(step);
      }
    },
    stop() {
      running = false;
    },
  };
}

function recordNodeTrusts(record) {
  if (!record) {
    return;
  }
  const fs = require('node:fs');
  const path = require('node:path');
  const folder = path.dirname(record);
  const staged = path.join(folder, `.tmp-${require('node:crypto').randomUUID()}`);
  try {
    fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
    fs.writeFileSync(staged, `${Math.floor(Date.now() / 1000)}\n`, { mode: 0o600 });
    fs.renameSync(staged, record);
  } catch (err) {
    debugLog(`native fetch: could not record that Node trusts the server (${err && err.message})`);
    try {
      fs.rmSync(staged, { force: true });
    } catch {
    }
  }
}

function nodeVerdictOn(origin) {
  const tls = require('node:tls');
  const net = require('node:net');
  const { hostname, port } = new URL(origin);
  const host = hostname.replace(/^\[|\]$/g, '');
  return new Promise((resolve) => {
    let socket;
    const settle = () => {
      const { authorizationError, authorized } = socket;
      socket.destroy();
      resolve({
        isTrusted: authorized === true,
        error: authorizationError ? String(authorizationError) : null,
      });
    };
    socket = tls.connect({
      host,
      port: Number(port) || 443,
      servername: net.isIP(host) ? undefined : host,
      ALPNProtocols: ['http/1.1'],
    });
    socket.setTimeout(CERTIFICATE_CHECK_MS, settle);
    socket.once('secureConnect', settle);
    socket.once('error', settle);
    socket.once('close', settle);
  });
}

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

  let modules = null;

  const runNatively = async () => {
    let forward = null;
    const args = [...prefetchArgs, '--native-fetch-ms', String(nativeFetchMs)];
    const answering = whenRunAnswers(
      args,
      (notice) => onNotice(notice),
      (send) => {
        forward = send;
      },
    );
    const onNotice = (notice) => {
      modules ??= npmModulesInSteps(h);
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

  const rejectedByNode = async ({ origin, certificates, nodeTrustedRecord }) => {
    if (isRejectedByBuiltInRoots(certificates)) {
      return 'untrusted certificate';
    }
    modules ??= npmModulesInSteps(h);
    modules.start();
    const { isTrusted, error } = await nodeVerdictOn(origin);
    modules.stop();
    if (isTrusted) {
      recordNodeTrusts(nodeTrustedRecord);
    }
    return error;
  };
  Object.assign(h, { runNatively, rejectedByNode });
}
