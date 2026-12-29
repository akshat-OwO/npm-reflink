function isBelowMinimumNpm(version) {
  const parts = version.split('.').map((part) => Number.parseInt(part, 10));
  const at = MINIMUM_NPM_VERSION.findIndex((minimum, i) => parts[i] !== minimum);
  return at !== -1 && parts[at] < MINIMUM_NPM_VERSION[at];
}

function unsupportedNpmSkip(version, major) {
  const optIn = 'To use this one anyway, set NPM_REFLINK_UNTESTED_NPM=1';
  if (isBelowMinimumNpm(version)) {
    return (
      `skip: npm ${version} is too old for npm-reflink ${HOOK_VERSION}, which needs npm` +
      ` ${MINIMUM_NPM_VERSION.join('.')} or later; npm runs unchanged. Update npm, for example` +
      ` with \`npm install -g npm@${MINIMUM_NPM_VERSION[0]}\`. ${optIn}`
    );
  }
  if (SUPPORTED_NPM_MAJORS.includes(major)) {
    return null;
  }
  return (
    `skip: npm ${version} is untested with npm-reflink ${HOOK_VERSION}, which supports` +
    ` npm ${SUPPORTED_NPM_MAJORS.join(', ')}; npm runs unchanged. A newer npm-reflink may` +
    ` support npm ${major}: update it, then run \`npm-reflink enable\`. ${optIn}`
  );
}

function hookContext() {
  if (process.env.NPM_REFLINK === '0') {
    return;
  }

  const rawEntry = process.argv[1];
  if (!rawEntry) {
    return;
  }

  const fs = require('node:fs');
  let realEntry;
  try {
    realEntry = fs.realpathSync(rawEntry);
  } catch {
    return;
  }

  const isWin = process.platform === 'win32';
  const normEntry = isWin ? realEntry.replace(/\\/g, '/').toLowerCase() : realEntry;
  if (!normEntry.endsWith('/npm/bin/npm-cli.js') && !normEntry.endsWith('/npm/lib/cli.js')) {
    return;
  }

  const path = require('node:path');
  const npmDir = path.dirname(path.dirname(realEntry));
  const argv = process.argv.slice(2);
  let parsed = parseNpmCommand(argv);
  if (!parsed && npmParsesUninstall(npmDir, argv)) {
    parsed = { command: 'uninstall' };
  }
  if (!parsed) {
    return;
  }

  const startedAt = Date.now();
  if (isDebugEnabled()) {
    debugLog(`timeline process=${Math.round(performance.timeOrigin)} hook=${startedAt}`);
    process.once('exit', () => debugLog(`timeline exit=${Date.now()}`));
  }
  let npmMajor = null;
  let npmVersion = null;
  try {
    const npmPkg = JSON.parse(fs.readFileSync(path.join(npmDir, 'package.json'), 'utf8'));
    if (!npmPkg || npmPkg.name !== 'npm' || typeof npmPkg.version !== 'string') {
      return;
    }
    npmVersion = npmPkg.version;
    const major = Number.parseInt(npmPkg.version.split('.')[0], 10);
    if (Number.isInteger(major) && major > 0) {
      npmMajor = major;
    }
  } catch {
    return;
  }
  if (npmMajor === null) {
    return;
  }
  const unsupported = unsupportedNpmSkip(npmVersion, npmMajor);
  if (unsupported && process.env.NPM_REFLINK_UNTESTED_NPM !== '1') {
    module.npmReflinkServed = true;
    debugLog(unsupported);
    return;
  }

  const cwd = process.cwd();
  let canonicalCwd;
  try {
    canonicalCwd = fs.realpathSync(cwd);
  } catch {
    return;
  }

  const rawActive = process.env.NPM_REFLINK_ACTIVE_DIRS || '';
  const activeDirs = rawActive ? rawActive.split(path.delimiter).filter(Boolean) : [];
  const normCwd = isWin ? canonicalCwd.toLowerCase() : canonicalCwd;
  const alreadyActive = activeDirs.some((entry) => {
    let resolved = entry;
    try {
      resolved = fs.realpathSync(entry);
    } catch {
    }
    return (isWin ? resolved.toLowerCase() : resolved) === normCwd;
  });
  if (alreadyActive) {
    debugLog(`skip: cwd already in NPM_REFLINK_ACTIVE_DIRS (${canonicalCwd})`);
    return;
  }

  const nextActiveDirs = activeDirs.concat(canonicalCwd).join(path.delimiter);
  process.env.NPM_REFLINK_ACTIVE_DIRS = nextActiveDirs;
  module.npmReflinkServed = true;

  const bin = resolveBinary(fs, path);
  if (parsed.command === 'rebuild' || parsed.command === 'uninstall') {
    laterPart().installExtractHook(fs, path, npmDir, bin, npmVersion);
    return;
  }
  const ui = progressWanted(npmDir, process.argv.slice(2))
    ? createInstallProgress(startedAt)
    : null;
  const installWithNpm = (note, probedSources, postResolve = null, rulesOutLinked = false) => {
    if (!canLoadLaterPart()) {
      if (ui) {
        ui.close();
      }
      return;
    }
    const stats = laterPart().installExtractHook(
      fs,
      path,
      npmDir,
      bin,
      npmVersion,
      probedSources,
      startedAt,
      postResolve,
      rulesOutLinked,
    );
    installNpmPathUi({ fs, path, npmDir, npmVersion, note, stats, startedAt });
    followNpmProgress(fs, path, npmDir, note);
  };
  if (parsed.extractOnly) {
    installWithNpm(null);
    return;
  }
  if (process.env.NPM_REFLINK_FAST_PATH === '0') {
    debugLog('fallback: NPM_REFLINK_FAST_PATH=0');
    installWithNpm('fast path off (NPM_REFLINK_FAST_PATH=0)');
    return;
  }

  const lifecycleEvents =
    npmMajor >= 12 ? POST_REIFY_ROOT_LIFECYCLE_EVENTS : ROOT_LIFECYCLE_EVENTS;
  const lifecycleApiAvailable = hasNpmLifecycleApi(fs, path, npmDir);
  if (!lifecycleApiAvailable) {
    debugLog('npm lifecycle API unavailable; enabled scripts require fallback');
  }

  const debug = isDebugEnabled();
  const counters = isCountersEnabled();
  const fpArgs = [
    'fast-path',
    '--cwd',
    cwd,
    '--command',
    parsed.command,
    '--os',
    process.platform,
    '--cpu',
    process.arch,
    '--node',
    process.execPath,
    '--node-version',
    process.version,
    '--npm-dir',
    npmDir,
    '--npm-major',
    String(npmMajor),
  ];
  if (!lifecycleApiAvailable) {
    fpArgs.push('--fallback-on-root-scripts');
  }
  if (parsed.rest.length > 0) {
    fpArgs.push('--', ...parsed.rest);
  }
  const prefetchArgs = process.env.NPM_REFLINK_PREFETCH === '0' ? [] : ['--prefetch'];

  const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_TIMEOUT_MS || '', 10);
  const hasCustomTimeout = Number.isFinite(timeoutRaw) && timeoutRaw > 0;
  const timeout = hasCustomTimeout ? timeoutRaw : 120_000;
  const fetchBudget = hasCustomTimeout ? Math.ceil(timeout / 2) : 600_000;

  const nativeFetchMs = prefetchArgs.length > 0 && canFetchNatively() ? fetchBudget : 0;

  const { spawn, spawnSync } = require('node:child_process');
  return {
    nativeFetchMs,
    fpArgs,
    ui,
    spawnSync,
    bin,
    debug,
    counters,
    timeout,
    installWithNpm,
    cwd,
    npmDir,
    parsed,
    prefetchArgs,
    path,
    spawn,
    fs,
    startedAt,
    npmVersion,
    npmMajor,
    lifecycleEvents,
  };
}
