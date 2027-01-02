const VALUE_TAKING_PRE_FLAGS = new Set([
  '--loglevel',
  '--omit',
  '--include',
  '--install-strategy',
]);
const KNOWN_PRE_FLAGS = new Set([
  '--ignore-scripts',
  '--no-ignore-scripts',
  '--rebuild-bundle',
  '--no-rebuild-bundle',
  '--legacy-peer-deps',
  '--no-legacy-peer-deps',
  '--engine-strict',
  '--no-engine-strict',
  '--no-audit',
  '--audit',
  '--no-fund',
  '--fund',
  '--prefer-offline',
  '--no-prefer-offline',
  '--prefer-online',
  '--no-prefer-online',
  '--timing',
  '--no-timing',
  '--offline',
  '--no-offline',
  '--loglevel',
  '--silent',
  '-s',
  '--quiet',
  '-q',
  '--omit',
  '--include',
  '--install-strategy',
  '--production',
  '--no-production',
  '--no-save',
  '--save',
  '-S',
  '-D',
  '--save-dev',
  '--no-save-dev',
  '-E',
  '--save-exact',
  '--no-save-exact',
  '-O',
  '--save-optional',
  '--no-save-optional',
  '-P',
  '--save-prod',
  '--no-save-prod',
  '--save-peer',
  '--no-save-peer',
  '-B',
  '--save-bundle',
  '--no-save-bundle',
  '--no-progress',
  '--progress',
  '--foreground-scripts',
  '--no-foreground-scripts',
  '--strict-allow-scripts',
  '--no-strict-allow-scripts',
  '--dangerously-allow-all-scripts',
  '--no-dangerously-allow-all-scripts',
]);

const EXTRACT_ONLY_COMMANDS = new Set(['update', 'up', 'upgrade', 'udpate']);

const REBUILD_ONLY_PREFIX_FLAGS = new Set(['--prefix', '-C']);

function isUninstallCommand(arg) {
  return (
    arg === 'r' || arg === 'rm' ||
    (arg.length >= 2 && ('uninstall'.startsWith(arg) || 'unlink'.startsWith(arg))) ||
    (arg.length >= 3 && 'remove'.startsWith(arg))
  );
}

function npmParsesUninstall(npmDir, argv) {
  if (!argv[0]?.startsWith('-') || !argv.some(isUninstallCommand)) {
    return false;
  }
  const { config } = createNpmConfig(require('node:path'), npmDir, { ...process.env });
  config.loadDefaults();
  config.loadCLI();
  const [command] = config.parsedArgv.remain;
  return Boolean(command && isUninstallCommand(command));
}

const ROOT_LIFECYCLE_EVENTS = [
  'preinstall',
  'install',
  'postinstall',
  'prepublish',
  'preprepare',
  'prepare',
  'postprepare',
];

const POST_REIFY_ROOT_LIFECYCLE_EVENTS = [
  'install',
  'postinstall',
  'prepublish',
  'preprepare',
  'prepare',
  'postprepare',
];

function isDebugEnabled() {
  const val = process.env.NPM_REFLINK_DEBUG;
  return Boolean(val && val !== '0');
}

function isCountersEnabled() {
  return process.env.NPM_REFLINK_COUNTERS === '1';
}

function initHookCounters() {
  if (!isCountersEnabled() || process.env.NPM_REFLINK === '0') {
    return;
  }
  const load = Array.isArray(module.npmReflinkLoad) ? module.npmReflinkLoad : null;
  let bundleBytes = load ? load[0] : 0;
  if (!load && typeof __filename === 'string') {
    try {
      bundleBytes = require('node:fs').statSync(__filename).size;
    } catch {
    }
  }
  const cacheHit = load && load[2] === 1 ? 1 : 0;
  const bag = {
    source: 'hook',
    hook_bundle_bytes: bundleBytes,
    hook_v8_cache_bytes: load ? load[1] : 0,
    hook_v8_cache_hit: cacheHit,
    hook_v8_cache_miss: cacheHit ? 0 : 1,
    hook_compiled: 1,
    spawn_fast_path: 0,
    spawn_worker: 0,
    spawn_ingest_stream: 0,
    spawn_reap_trash: 0,
    spawn_relink_bins: 0,
    spawn_rollback_publication: 0,
    spawn_run_scripts: 0,
  };
  module.npmReflinkCounters = bag;
  process.once('exit', () => {
    try {
      process.stderr.write(`[npm-reflink] counters ${JSON.stringify(bag)}\n`);
    } catch {
    }
  });
}

function incHookCounter(name, delta = 1) {
  const bag = module.npmReflinkCounters;
  if (bag && Object.hasOwn(bag, name)) {
    bag[name] += delta;
  }
}

function forwardCounterLines(stderr) {
  if (!isCountersEnabled() || typeof stderr !== 'string' || !stderr) {
    return;
  }
  for (const line of stderr.split('\n')) {
    if (line.startsWith('[npm-reflink] counters ')) {
      try {
        process.stderr.write(`${line}\n`);
      } catch {
      }
    }
  }
}

const prefetchTimeline = { lastByte: 0, lastStored: 0 };

function noteTimeline(field) {
  if (isDebugEnabled()) {
    prefetchTimeline[field] = Math.max(prefetchTimeline[field], Date.now());
  }
}

function logPrefetchTimeline(start, count) {
  if (isDebugEnabled()) {
    debugLog(
      `timeline prefetch start=${start} last_byte=${prefetchTimeline.lastByte}` +
        ` last_stored=${prefetchTimeline.lastStored} settled=${Date.now()}` +
        ` packages=${count}`,
    );
  }
}

function prefetchLimit(opts) {
  const sockets = opts && opts.maxSockets;
  if (typeof sockets !== 'number' || !(sockets > 0)) {
    return 30;
  }
  return Number.isFinite(sockets) ? Math.ceil(sockets) * 2 : Infinity;
}

function requestOrigin(url) {
  try {
    return new URL(url).origin;
  } catch {
    return '';
  }
}

async function settleBounded(items, limit, keyOf, task, { stopOnFailure = false } = {}) {
  const outcomes = new Array(items.length);
  const running = [];
  let stopped = false;
  let stop;
  const failure = new Promise((resolve) => {
    stop = () => {
      stopped = true;
      resolve();
    };
  });
  const groups = new Map();
  items.forEach((item, i) => {
    const key = keyOf(item);
    const group = groups.get(key);
    if (group) {
      group.push(i);
    } else {
      groups.set(key, [i]);
    }
  });
  const lanes = [];
  for (const indices of groups.values()) {
    let next = 0;
    const lane = async () => {
      while (next < indices.length && !stopped) {
        const i = indices[next++];
        let release;
        const released = new Promise((resolve) => {
          release = () => resolve();
        });
        const settled = (async () => task(items[i], release))().then(
          (value) => {
            outcomes[i] = { status: 'fulfilled', value };
          },
          (reason) => {
            outcomes[i] = { status: 'rejected', reason };
            if (stopOnFailure) {
              stop();
            }
          },
        );
        running.push(settled);
        await Promise.race([released, settled]);
      }
    };
    for (let n = Math.min(limit, indices.length); n > 0; n--) {
      lanes.push(lane());
    }
  }
  await Promise.race([Promise.all(lanes).then(() => Promise.all(running)), failure]);
  return outcomes;
}

function debugLog(msg) {
  if (isDebugEnabled()) {
    try {
      process.stderr.write(`[npm-reflink] hook ${msg}\n`);
    } catch {
    }
  }
}

function shellQuote(arg) {
  if (/^[A-Za-z0-9_@%+=:,./-]+$/.test(arg)) {
    return arg;
  }
  if (process.platform === 'win32') {
    return `"${arg.replace(/"/g, '""')}"`;
  }
  return `'${arg.replace(/'/g, "'\\''")}'`;
}

function parseNpmCommand(rawArgv) {
  let command = null;
  let prefixed = false;
  const rest = [];

  for (let i = 0; i < rawArgv.length; i += 1) {
    const arg = rawArgv[i];
    if (command !== null) {
      rest.push(arg);
      continue;
    }

    if (arg === '--') {
      return null;
    }

    if (arg.startsWith('-')) {
      if (VALUE_TAKING_PRE_FLAGS.has(arg)) {
        rest.push(arg);
        if (i + 1 < rawArgv.length) {
          i += 1;
          rest.push(rawArgv[i]);
        }
        continue;
      }

      const eqIdx = arg.indexOf('=');
      const name = eqIdx === -1 ? arg : arg.slice(0, eqIdx);
      if (REBUILD_ONLY_PREFIX_FLAGS.has(name)) {
        prefixed = true;
        rest.push(arg);
        if (eqIdx === -1 && i + 1 < rawArgv.length) {
          i += 1;
          rest.push(rawArgv[i]);
        }
        continue;
      }
      if (!KNOWN_PRE_FLAGS.has(name)) {
        return null;
      }
      rest.push(arg);
    } else {
      command = arg;
    }
  }

  if (command === 'rebuild' || command === 'rb') {
    return { command: 'rebuild', rest };
  }
  if (command && isUninstallCommand(command)) {
    return { command: 'uninstall', rest };
  }
  if (prefixed) {
    return null;
  }
  if (command === 'ci' || command === 'clean-install') {
    return { command: 'ci', rest };
  }
  if (command === 'install' || command === 'i' || command === 'add') {
    return { command: 'install', rest };
  }
  if (EXTRACT_ONLY_COMMANDS.has(command)) {
    return { command: 'update', rest, extractOnly: true };
  }
  return null;
}

function formatDuration(ms) {
  const abs = Math.abs(ms);
  if (abs >= 86_400_000) return `${Math.round(ms / 86_400_000)}d`;
  if (abs >= 3_600_000) return `${Math.round(ms / 3_600_000)}h`;
  if (abs >= 60_000) return `${Math.round(ms / 60_000)}m`;
  if (abs >= 1_000) return `${Math.round(ms / 1_000)}s`;
  return `${Math.round(ms)}ms`;
}

function resolveBinary(fs, path) {
  if (process.env.NPM_REFLINK_BIN) {
    return process.env.NPM_REFLINK_BIN;
  }
  if (
    RECORDED_BIN &&
    !RECORDED_BIN.startsWith('__NPM_REFLINK_') &&
    fs.existsSync(RECORDED_BIN)
  ) {
    return RECORDED_BIN;
  }
  const exeName = process.platform === 'win32' ? 'npm-reflink.exe' : 'npm-reflink';
  const sibling = path.join(__dirname, exeName);
  if (fs.existsSync(sibling)) {
    return sibling;
  }
  return 'npm-reflink';
}

function isWebUrl(url) {
  try {
    const { protocol, host } = new URL(url);
    return (protocol === 'https:' || protocol === 'http:') && Boolean(host);
  } catch {
    return false;
  }
}

function plannedFundingCount({ count = 0, unchecked = [] } = {}) {
  return count + unchecked.filter((urls) => urls.every(isWebUrl)).length;
}

function formatFunding(count) {
  const are = count === 1 ? 'package is' : 'packages are';
  return `\n${count} ${are} looking for funding\n  run \`npm fund\` for details`;
}

function formatSummaryLine(added, startedAt, removed = 0, changed = 0) {
  const dur = formatDuration(Math.max(0, Date.now() - startedAt));
  if (added === 0 && removed === 0 && changed === 0) {
    return `\nup to date in ${dur}`;
  }
  const plural = (n) => `${n} package${n === 1 ? '' : 's'}`;
  let msg = '\n';
  if (added) {
    msg += `added ${plural(added)}`;
  }
  if (removed) {
    if (added) {
      msg += ', ';
    }
    if (added && !changed) {
      msg += 'and ';
    }
    msg += `removed ${plural(removed)}`;
  }
  if (changed) {
    if (added || removed) {
      msg += ', and ';
    }
    msg += `changed ${plural(changed)}`;
  }
  return `${msg} in ${dur}`;
}
