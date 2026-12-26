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

async function rejectedByNode(h, { origin, certificates, nodeTrustedRecord }) {
  if (isRejectedByBuiltInRoots(certificates)) {
    return 'untrusted certificate';
  }
  const modules = h.npmModules || npmModulesInSteps(h);
  modules.start();
  const { isTrusted, error } = await nodeVerdictOn(origin);
  modules.stop();
  if (isTrusted) {
    recordNodeTrusts(nodeTrustedRecord);
  }
  return error;
}
