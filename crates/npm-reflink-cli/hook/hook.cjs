// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

const HOOK_VERSION = '__NPM_REFLINK_VERSION__';
const RECORDED_BIN = '__NPM_REFLINK_BIN__';

const VALUE_TAKING_PRE_FLAGS = new Set(['--loglevel', '--omit', '--include']);
const KNOWN_PRE_FLAGS = new Set([
  '--ignore-scripts',
  '--no-ignore-scripts',
  '--no-audit',
  '--audit',
  '--no-fund',
  '--fund',
  '--prefer-offline',
  '--no-prefer-offline',
  '--offline',
  '--no-offline',
  '--loglevel',
  '--silent',
  '-s',
  '--quiet',
  '-q',
  '--omit',
  '--include',
  '--production',
  '--no-production',
  '--no-save',
  '--save',
  '--no-progress',
  '--progress',
  '--foreground-scripts',
  '--no-foreground-scripts',
  '--strict-allow-scripts',
  '--no-strict-allow-scripts',
  '--dangerously-allow-all-scripts',
  '--no-dangerously-allow-all-scripts',
]);

// Commands that always reify through Arborist, so only the Extract Hook can help them.
const EXTRACT_ONLY_COMMANDS = new Set(['update', 'up', 'upgrade', 'udpate']);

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

function debugLog(msg) {
  if (isDebugEnabled()) {
    try {
      process.stderr.write(`[npm-reflink] hook ${msg}\n`);
    } catch {
      // Never crash npm on logging failures.
    }
  }
}

// Quotes `arg` for pasting into a shell: POSIX single quotes, or double quotes on Windows.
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
      if (!KNOWN_PRE_FLAGS.has(name)) {
        return null;
      }
      rest.push(arg);
    } else {
      command = arg;
    }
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

function formatSummaryLine(added, startedAt, quiet) {
  const elapsedMs = Math.max(0, Date.now() - startedAt);
  const dur = formatDuration(elapsedMs);
  let line =
    added === 0
      ? `\nup to date in ${dur}`
      : `\nadded ${added} package${added === 1 ? '' : 's'} in ${dur}`;
  const isInteractiveTty = Boolean(process.stdout && process.stdout.isTTY);
  if (isInteractiveTty && !quiet) {
    line += ' (npm-reflink)';
  }
  return line;
}

function hasRootLifecycleScripts(fs, path, cwd, events) {
  let pkg;
  try {
    pkg = JSON.parse(fs.readFileSync(path.join(cwd, 'package.json'), 'utf8'));
  } catch {
    return false;
  }
  if (!pkg || typeof pkg !== 'object') {
    return false;
  }

  const scripts = pkg.scripts;
  if (scripts && typeof scripts === 'object') {
    for (const event of events) {
      if (typeof scripts[event] === 'string' && scripts[event].length > 0) {
        return true;
      }
    }
  }

  // @npmcli/run-script synthesizes `node-gyp rebuild` on `install` if binding.gyp exists.
  if (pkg.gypfile !== false && fs.existsSync(path.join(cwd, 'binding.gyp'))) {
    return true;
  }
  return false;
}

// npm-internal modules the hook loads to run lifecycle scripts and render warnings the way npm
// does. Their paths and APIs are private and moved between npm releases (npm 10.0.0 ships
// `lib/utils/exit-handler.js` instead of `lib/cli/exit-handler.js`), so the hook only takes over
// when all of them exist.
const NPM_LIFECYCLE_API_FILES = [
  'lib/cli/exit-handler.js',
  'lib/npm.js',
  'lib/utils/error-message.js',
  'lib/utils/output-error.js',
];

function hasNpmLifecycleApi(fs, path, npmDir) {
  return NPM_LIFECYCLE_API_FILES.every((rel) => fs.existsSync(path.join(npmDir, rel)));
}

function loadNpmLifecycleApi(path, npmDir) {
  const ExitHandler = require(path.join(npmDir, 'lib/cli/exit-handler.js'));
  const Npm = require(path.join(npmDir, 'lib/npm.js'));
  const { log, output } = require(require.resolve('proc-log', { paths: [npmDir] }));
  const runScript = require(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
  const { getError } = require(path.join(npmDir, 'lib/utils/error-message.js'));
  const { outputError } = require(path.join(npmDir, 'lib/utils/output-error.js'));
  if (
    typeof ExitHandler !== 'function' ||
    typeof Npm !== 'function' ||
    !log ||
    typeof log.warn !== 'function' ||
    !output ||
    typeof output.standard !== 'function' ||
    typeof runScript !== 'function' ||
    typeof getError !== 'function' ||
    typeof outputError !== 'function'
  ) {
    throw new Error('unsupported npm lifecycle API');
  }
  return { ExitHandler, Npm, log, output, runScript, getError, outputError };
}

function boolEnv(b) {
  return b ? '1' : '';
}

function pruneTrashedOptionalDeps(fs, path, where, trashedLocations, trashedBins) {
  for (const binRel of trashedBins) {
    try {
      fs.rmSync(path.resolve(where, binRel), { recursive: true, force: true });
    } catch {
      // Best-effort cleanup.
    }
  }

  for (const loc of trashedLocations) {
    const absPath = path.resolve(where, loc);
    try {
      fs.rmSync(absPath, { recursive: true, force: true });
    } catch {
      // Best-effort cleanup.
    }
    const parentDir = path.dirname(absPath);
    if (path.basename(parentDir).startsWith('@')) {
      try {
        if (fs.readdirSync(parentDir).length === 0) {
          fs.rmdirSync(parentDir);
        }
      } catch {
        // Best-effort cleanup.
      }
    }
  }

  const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
  try {
    const hidden = JSON.parse(fs.readFileSync(hiddenLockPath, 'utf8'));
    if (hidden && hidden.packages && typeof hidden.packages === 'object') {
      for (const loc of trashedLocations) {
        delete hidden.packages[loc];
      }
      fs.writeFileSync(hiddenLockPath, `${JSON.stringify(hidden, null, 2)}\n`);
    }
  } catch (err) {
    debugLog(`failed to update hidden lockfile after optional failure: ${err && err.message}`);
  }
}

function emitUnreviewedScriptsWarning(log, npmMajor, unreviewedScripts) {
  if (!unreviewedScripts.length) {
    return;
  }
  const count = unreviewedScripts.length;
  const header =
    npmMajor >= 12
      ? `${count} ${count === 1 ? 'package had' : 'packages had'} install scripts blocked because they are not covered by allowScripts:`
      : `${count} ${count === 1 ? 'package has' : 'packages have'} install scripts not yet covered by allowScripts:`;

  const lines = unreviewedScripts.map((entry) => {
    const display = entry.name || '<unknown>';
    const ver = entry.version ? `@${entry.version}` : '';
    const events = (entry.scripts || []).map((s) => `${s.event}: ${s.cmd}`).join('; ');
    return `  ${display}${ver} (${events})`;
  });

  log.warn(
    'install-scripts',
    [
      header,
      ...lines,
      '',
      'Run `npm install-scripts ls` to review, or `npm install-scripts approve <pkg>` to allow.',
    ].join('\n'),
  );
}

// After a required dependency or workspace lifecycle script fails, ask Rust to restore what npm's
// reify rollback leaves behind, so a retry runs the scripts again instead of seeing a fresh Hidden
// Lockfile and reporting a no-op. Rust takes the project lock and rolls back only trees whose
// identity still matches this run's publication, so an overlapping install is never deleted.
function rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, command) {
  if (publishedTrees.length === 0) {
    return;
  }
  try {
    const res = spawnSync(bin, ['rollback-publication', '--cwd', where, '--command', command], {
      encoding: 'utf8',
      input: JSON.stringify(publishedTrees),
      stdio: ['pipe', 'pipe', 'pipe'],
      timeout: 120_000,
      windowsHide: true,
    });
    if (res.error || res.status !== 0) {
      debugLog(
        `rollback: failed (${(res.error && res.error.message) || `status ${res.status}`}): ${res.stderr || ''}`,
      );
      return;
    }
    debugLog(`rollback: ${(res.stdout || '').trim()}`);
  } catch (err) {
    debugLog(`rollback: failed: ${err && err.message}`);
  }
}

// Picks the single SHA-512 digest from an SRI string (`sha512-... sha1-...`). Returns `null` when
// there is none or more than one distinct SHA-512 digest.
function pickSha512(integrity) {
  if (!integrity) {
    return null;
  }
  const digests = new Set(
    String(integrity)
      .trim()
      .split(/\s+/)
      .map((token) => token.split('?')[0])
      .filter((token) => token.startsWith('sha512-')),
  );
  if (digests.size !== 1) {
    return null;
  }
  const [digest] = digests;
  return /^sha512-[A-Za-z0-9+/]{86}==$/.test(digest) ? digest : null;
}

// Talks to one lazily spawned `npm-reflink worker` over NDJSON. Every failure (spawn error, crash,
// timeout, closed pipe) marks the client dead and resolves pending and future requests with
// `null`, so callers fall back to npm's own `pacote.extract`. The child is unref'd while idle so
// it never keeps npm alive, and is killed when npm exits unless only memo writes are pending.
function createWorkerClient({ spawn, fs, path, bin, cacheDir }) {
  const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_WORKER_TIMEOUT_MS || '', 10);
  const timeoutMs = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 60_000;
  const pending = new Map();
  let child = null;
  let exited = false;
  let nextId = 1;
  let buffered = '';

  const client = { dead: false, request };

  function setRef(active) {
    for (const handle of [child, child && child.stdout, child && child.stdin]) {
      try {
        if (handle) {
          if (active) {
            handle.ref();
          } else {
            handle.unref();
          }
        }
      } catch {
        // Older handles may lack ref/unref; liveness then follows npm's own work.
      }
    }
  }

  // Resolves every pending request with `null` once the worker can no longer write, removing the
  // staging directory an interrupted extract may have left beside its destination.
  function settlePending() {
    for (const [id, entry] of pending) {
      clearTimeout(entry.timer);
      if (entry.msg.op === 'extract' && child && child.pid) {
        const staging = path.join(
          path.dirname(entry.msg.dest),
          `.npm-reflink-x-${child.pid}-${id}-${path.basename(entry.msg.dest)}`,
        );
        try {
          fs.rmSync(staging, { recursive: true, force: true });
        } catch {
          // Best-effort cleanup.
        }
      }
      entry.resolve(null);
    }
    pending.clear();
  }

  function markDead(reason) {
    if (!client.dead) {
      client.dead = true;
      debugLog(`extract worker unavailable (${reason}); using npm's extract`);
    }
    if (exited || !child || !child.pid) {
      settlePending();
      return;
    }
    try {
      child.kill('SIGKILL');
    } catch {
      // The exit handler settles pending requests.
    }
  }

  function onData(chunk) {
    buffered += chunk;
    let newline = buffered.indexOf('\n');
    while (newline !== -1) {
      const line = buffered.slice(0, newline);
      buffered = buffered.slice(newline + 1);
      newline = buffered.indexOf('\n');
      let res;
      try {
        res = JSON.parse(line);
      } catch {
        markDead('invalid response');
        return;
      }
      const entry = res && pending.get(res.id);
      if (entry) {
        pending.delete(res.id);
        clearTimeout(entry.timer);
        entry.resolve(res);
      }
    }
    if (pending.size === 0) {
      setRef(false);
    }
  }

  function start() {
    const args = ['worker'];
    if (cacheDir) {
      args.push('--cacache-dir', cacheDir);
    }
    child = spawn(bin, args, {
      stdio: ['pipe', 'pipe', isDebugEnabled() ? 'inherit' : 'ignore'],
      windowsHide: true,
    });
    child.on('error', (err) => markDead(`spawn error ${err && (err.code || err.message)}`));
    child.on('exit', (code, signal) => {
      exited = true;
      markDead(`worker exited with ${signal || code}`);
      settlePending();
    });
    child.stdin.on('error', (err) => markDead(`stdin ${err && (err.code || err.message)}`));
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', onData);
    process.once('exit', () => {
      try {
        // Integrity memo writes are fire-and-forget, so npm may exit with some still queued. The
        // worker answers every request it has read and exits once its stdin closes, which the OS
        // does as npm exits, so leave it running to record them. Anything else is killed.
        const memosOnly =
          pending.size > 0 && [...pending.values()].every((entry) => entry.msg.op === 'memo');
        if (!exited && !memosOnly) {
          child.kill();
        }
      } catch {
        // npm is exiting anyway.
      }
    });
  }

  function request(msg) {
    if (client.dead) {
      return Promise.resolve(null);
    }
    try {
      if (!child) {
        start();
      }
    } catch (err) {
      markDead(`spawn threw ${err && err.message}`);
      return Promise.resolve(null);
    }
    const id = nextId;
    nextId += 1;
    return new Promise((resolve) => {
      const timer = setTimeout(() => markDead(`request ${id} timed out after ${timeoutMs}ms`), timeoutMs);
      if (typeof timer.unref === 'function') {
        timer.unref();
      }
      pending.set(id, { resolve, timer, msg });
      setRef(true);
      try {
        child.stdin.write(`${JSON.stringify({ id, ...msg })}\n`);
      } catch (err) {
        markDead(`write failed ${err && err.message}`);
      }
    });
  }

  return client;
}

// `install-strategy=linked` reifies an isolated proxy tree whose `.store` nodes carry `resolved` but
// no `integrity`. Index `resolved -> sha512` from the ideal tree npm is about to swap out, so those
// extractions still have a content key. A URL seen with two different digests maps to `null`.
function indexIdealTreeIntegrity(tree, index) {
  if (!tree || !tree.inventory || typeof tree.inventory.values !== 'function') {
    return;
  }
  for (const node of tree.inventory.values()) {
    const resolved = node && node.resolved;
    const integrity = node && pickSha512(node.integrity);
    if (typeof resolved !== 'string' || !integrity) {
      continue;
    }
    if (!index.has(resolved)) {
      index.set(resolved, integrity);
    } else if (index.get(resolved) !== integrity) {
      index.set(resolved, null);
    }
  }
}

function patchCreateIsolatedTree(npmDir, index) {
  let Arborist;
  try {
    Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  } catch (err) {
    debugLog(`linked integrity index disabled: cannot load arborist (${err && err.message})`);
    return;
  }
  const proto = Arborist && Arborist.prototype;
  if (!proto) {
    return;
  }
  // npm 10.0.0 calls `this[Symbol.for('createIsolatedTree')](idealTree)`; later releases call
  // `this.createIsolatedTree()` and read `this.idealTree`.
  for (const key of ['createIsolatedTree', Symbol.for('createIsolatedTree')]) {
    const original = proto[key];
    if (typeof original !== 'function' || original.npmReflinkExtractHook) {
      continue;
    }
    const wrapped = function npmReflinkCreateIsolatedTree(...args) {
      try {
        indexIdealTreeIntegrity(args[0] || this.idealTree, index);
      } catch (err) {
        debugLog(`linked integrity index failed: ${err && err.message}`);
      }
      return original.apply(this, args);
    };
    wrapped.npmReflinkExtractHook = true;
    proto[key] = wrapped;
  }
}

// Extract Hook: wraps npm's bundled `pacote.extract` so registry tarballs with a SHA-512 integrity
// are served from the Package Store (or bridged from `_cacache`) by `npm-reflink worker`. On a
// miss, npm extracts the package itself and the worker ingests it before the promise resolves, so
// no lifecycle script has touched it yet. Everything else goes straight to the original function.
function installExtractHook(fs, path, npmDir, bin) {
  let pacote;
  let getFetcher;
  try {
    const pacotePath = require.resolve('pacote', { paths: [npmDir] });
    pacote = require(pacotePath);
    getFetcher = require(path.join(path.dirname(pacotePath), 'fetcher.js')).get;
  } catch (err) {
    debugLog(`extract hook disabled: cannot load npm's pacote (${err && err.message})`);
    return;
  }
  if (
    !pacote ||
    typeof pacote.extract !== 'function' ||
    typeof pacote.RegistryFetcher !== 'function' ||
    typeof pacote.RemoteFetcher !== 'function' ||
    typeof getFetcher !== 'function'
  ) {
    debugLog('extract hook disabled: unsupported pacote API');
    return;
  }
  if (pacote.extract.npmReflinkExtractHook) {
    return;
  }

  const { spawn } = require('node:child_process');
  const originalExtract = pacote.extract;
  const stats = { hit: 0, miss: 0, bypass: 0, memo: 0 };
  const linkedIntegrity = new Map();
  let client = null;
  patchCreateIsolatedTree(npmDir, linkedIntegrity);

  // A registry tarball whose lockfile entry has no integrity gets a memo key: the URL npm fetches
  // it from, or, without `resolved`, the packument URL and version npm asks the registry for.
  // After npm extracts it, the SHA-512 pacote verified (or computed) goes into the Package
  // Store's integrity memo, so the next Fast-Path Install finds it with one keyed lookup. The
  // worker writes a tarball record only when npm's cache holds a response npm would reuse for any
  // request for that URL (no `Vary` on a header npm sends). Entries with only a `sha1-` integrity
  // are left to the Fast-Path, which hashes the cached tarball.
  function integrityMemoKey(spec, dest, opts) {
    if (typeof dest !== 'string' || !path.isAbsolute(dest) || !opts || typeof opts !== 'object') {
      return null;
    }
    if (opts.integrity) {
      return null;
    }
    let fetcher;
    try {
      fetcher = getFetcher(spec, opts);
    } catch {
      return null;
    }
    if (typeof opts.resolved === 'string') {
      // `replace-registry-host` can send the fetch elsewhere than the lockfile's `resolved`:
      // Arborist rewrites the extract spec, and pacote's `RemoteFetcher` rewrites it again into
      // `fetcher.resolved`, the URL `make-fetch-happen` fetches and caches. Key by that URL.
      if (!(fetcher instanceof pacote.RemoteFetcher) || typeof fetcher.resolved !== 'string') {
        return null;
      }
      const url = requestCacheUrl(fetcher.resolved);
      return url ? { tarball: url } : null;
    }
    if (
      !(fetcher instanceof pacote.RegistryFetcher) ||
      typeof fetcher.packumentUrl !== 'string' ||
      !fetcher.spec ||
      fetcher.spec.type !== 'version' ||
      typeof fetcher.spec.fetchSpec !== 'string'
    ) {
      return null;
    }
    const url = requestCacheUrl(fetcher.packumentUrl);
    return url ? { packument: url, version: fetcher.spec.fetchSpec } : null;
  }

  // The URL as `make-fetch-happen` keys a request: the WHATWG href without credentials or
  // fragment (`lib/cache/key.js`).
  function requestCacheUrl(raw) {
    try {
      const url = new URL(raw);
      if (url.protocol !== 'https:' && url.protocol !== 'http:') {
        return null;
      }
      url.username = '';
      url.password = '';
      url.hash = '';
      return url.href;
    } catch {
      return null;
    }
  }

  // Fire and forget: npm never waits on the memo write, and a lost write only costs the next
  // install a packument lookup.
  function rememberIntegrity(key, result, opts) {
    const integrity = result && result.integrity ? String(result.integrity) : '';
    if (!pickSha512(integrity)) {
      return;
    }
    if (!client) {
      client = createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
      });
    }
    if (client.dead) {
      return;
    }
    stats.memo += 1;
    client.request({ op: 'memo', key, integrity }).then((res) => {
      if (!res || !res.ok) {
        debugLog(`integrity memo not written: ${res ? res.error : 'worker unavailable'}`);
      }
    });
  }

  const extract = function npmReflinkExtract(spec, dest, opts) {
    const integrity =
      typeof dest === 'string' && path.isAbsolute(dest) && opts && typeof opts === 'object'
        ? pickSha512(opts.integrity) ||
          (typeof opts.resolved === 'string' && linkedIntegrity.get(opts.resolved)) ||
          null
        : null;
    if (!integrity || (client && client.dead)) {
      stats.bypass += 1;
      const memoKey = !integrity ? integrityMemoKey(spec, dest, opts) : null;
      if (!memoKey) {
        return originalExtract.apply(this, arguments);
      }
      return originalExtract.apply(this, arguments).then((result) => {
        rememberIntegrity(memoKey, result, opts);
        return result;
      });
    }

    // Same synchronous spec parsing and npm 12 `allow-*` gates as `pacote.extract`, so a
    // rejected spec throws exactly as it would without the hook.
    const fetcher = getFetcher(spec, opts);
    if (!(fetcher instanceof pacote.RegistryFetcher) && !(fetcher instanceof pacote.RemoteFetcher)) {
      stats.bypass += 1;
      return originalExtract.apply(this, arguments);
    }

    if (!client) {
      client = createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
      });
    }

    const self = this;
    const args = arguments;
    // npm's `umask` config, which pacote applies to every extracted entry on top of the process
    // umask (`fetcher.js` `#entryMode`). JSON drops it when unset, and the worker then uses 0.
    const umask = opts.umask;
    return (async () => {
      const res = await client.request({ op: 'extract', integrity, dest, mutable: false, umask });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        debugLog(`extract hit (${res.source}${res.mutable ? ', mutable' : ''}) ${dest}`);
        return {
          resolved: fetcher.resolved,
          integrity: fetcher.integrity && String(fetcher.integrity),
          from: fetcher.from,
        };
      }
      stats.miss += 1;
      debugLog(
        `extract miss (${res ? res.reason || res.error : 'worker unavailable'}) ${dest}`,
      );
      const result = await originalExtract.apply(self, args);
      // pacote verified (or, without `opts.integrity`, computed) this digest while extracting, so
      // a linked-index digest that does not match the downloaded tarball is never ingested.
      if (res && res.ok && pickSha512(result && result.integrity) === integrity) {
        const ingested = await client.request({ op: 'ingest', integrity, src: dest, umask });
        debugLog(
          `ingest ${ingested ? ingested.ingested || `failed: ${ingested.error}` : 'skipped (worker unavailable)'} ${dest}`,
        );
      }
      return result;
    })();
  };
  extract.npmReflinkExtractHook = true;
  pacote.extract = extract;
  process.once('exit', () => {
    debugLog(
      `extract hook: hits=${stats.hit} misses=${stats.miss} bypassed=${stats.bypass}${stats.memo ? ` memos=${stats.memo}` : ''}`,
    );
  });
  debugLog('extract hook installed');
}

(function npmReflinkHook() {
  try {
    // 1. Explicit opt-out: zero requires, immediate return.
    if (process.env.NPM_REFLINK === '0') {
      return;
    }

    // 2. Main script guard: non-script invocations (`node -e 0`, REPL) exit with zero requires.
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

    // 3. Only intercept npm install/ci invocations; skip `npm exec`, `npm run`, `npm -v`, etc.
    const parsed = parseNpmCommand(process.argv.slice(2));
    if (!parsed) {
      return;
    }

    const startedAt = Date.now();
    const path = require('node:path');

    // 4. Read npm's own package.json to verify npm install dir and active major version.
    const npmDir = path.dirname(path.dirname(realEntry));
    let npmMajor = null;
    try {
      const npmPkg = JSON.parse(fs.readFileSync(path.join(npmDir, 'package.json'), 'utf8'));
      if (!npmPkg || npmPkg.name !== 'npm' || typeof npmPkg.version !== 'string') {
        return;
      }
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

    // 5. Recursion guard: canonical dir list delimited by `path.delimiter`.
    //    Keep NODE_OPTIONS intact so nested `cd sub && npm i` is accelerated.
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
        // Keep raw entry if it no longer exists.
      }
      return (isWin ? resolved.toLowerCase() : resolved) === normCwd;
    });
    if (alreadyActive) {
      debugLog(`skip: cwd already in NPM_REFLINK_ACTIVE_DIRS (${canonicalCwd})`);
      return;
    }

    const nextActiveDirs = activeDirs.concat(canonicalCwd).join(path.delimiter);
    process.env.NPM_REFLINK_ACTIVE_DIRS = nextActiveDirs;

    const bin = resolveBinary(fs, path);
    if (parsed.extractOnly) {
      installExtractHook(fs, path, npmDir, bin);
      return;
    }

    // 6. Lifecycle scripts and npm 12+ skip warnings run through npm's private lifecycle API after
    //    the Fast-Path. When npm lacks it, ask Rust to fall back before mutating `node_modules`
    //    unless effective `ignore-scripts` is on (or no scripts/warnings apply).
    const lifecycleEvents =
      npmMajor >= 12 ? POST_REIFY_ROOT_LIFECYCLE_EVENTS : ROOT_LIFECYCLE_EVENTS;
    const lifecycleApiAvailable = hasNpmLifecycleApi(fs, path, npmDir);
    if (!lifecycleApiAvailable) {
      debugLog('npm lifecycle API unavailable; enabled scripts require fallback');
    }

    // 7. Dispatch to `npm-reflink fast-path`.
    const debug = isDebugEnabled();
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

    const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_TIMEOUT_MS || '', 10);
    const timeout = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 120_000;

    const { spawnSync } = require('node:child_process');
    const spawnRes = spawnSync(bin, fpArgs, {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', debug ? 'inherit' : 'pipe'],
      timeout,
      maxBuffer: 1024 * 1024,
      windowsHide: true,
    });

    // npm reifies normally from here on; the Extract Hook still serves its tarball extraction.
    const fallBackToNpm = (reason) => {
      debugLog(`fallback: ${reason}`);
      installExtractHook(fs, path, npmDir, bin);
    };

    if (spawnRes.error) {
      debugLog(`fallback: spawn error (${spawnRes.error.code || spawnRes.error.message})`);
      return;
    }
    if (spawnRes.signal) {
      fallBackToNpm(`terminated by signal ${spawnRes.signal}`);
      return;
    }
    if (spawnRes.status !== 0) {
      fallBackToNpm(`fast-path exited with status ${spawnRes.status}`);
      return;
    }

    let result;
    try {
      result = JSON.parse((spawnRes.stdout || '').trim());
    } catch (err) {
      fallBackToNpm(`invalid JSON (${err && err.message})`);
      return;
    }

    if (!result || typeof result !== 'object') {
      fallBackToNpm('non-object JSON response');
      return;
    }
    if (result.status !== 'done' && result.status !== 'noop') {
      fallBackToNpm(`status=${result.status} reason=${result.reason || 'unknown'}`);
      // Under NPM_REFLINK_DEBUG=1 the binary also lists every reason it found, grouped. A single
      // reason is already on the line above.
      const count = typeof result.reasonCount === 'number' ? result.reasonCount : 0;
      if (count > 1 && Array.isArray(result.reasons)) {
        // Name this npm and Node explicitly: behind a version-manager shim, `plan` can't find
        // npm's package directory from `PATH` on its own.
        const planCmd = [
          'npm-reflink',
          'plan',
          '--all-reasons',
          '--json',
          '--node',
          process.execPath,
          '--npm-dir',
          npmDir,
          '--',
          parsed.command,
        ]
          .concat(parsed.rest)
          .map(shellQuote)
          .join(' ');
        debugLog(`fallback: ${count} reasons in all (\`${planCmd}\` lists every lockfile path):`);
        for (const line of result.reasons) {
          debugLog(`fallback:   - ${line}`);
        }
      }
      return;
    }

    const scriptPlan = Array.isArray(result.scriptPlan) ? result.scriptPlan : [];
    const unreviewedScripts = Array.isArray(result.unreviewedScripts)
      ? result.unreviewedScripts
      : [];
    const ignoreScripts = Boolean(result.ignoreScripts);
    const silent = Boolean(result.silent);
    const quiet = Boolean(result.quiet);
    const added = typeof result.added === 'number' && result.added >= 0 ? result.added : 0;
    const publishedTrees =
      result.status === 'done' && Array.isArray(result.publishedTrees) ? result.publishedTrees : [];

    debugLog(
      `dispatch version=${HOOK_VERSION} status=${result.status} added=${added} scripts=${scriptPlan.length} unreviewed=${unreviewedScripts.length} npmMajor=${npmMajor}`,
    );

    // 8. Short-circuit npm's main entrypoint. When dependency/workspace/root lifecycle scripts or
    //    npm 11.20+/12+ allowScripts warnings must run, load npm itself (`new Npm()`,
    //    `await npm.load()`, `ExitHandler`) so scripts receive npm's exact `set-envs` environment,
    //    `NODE_ENV`, display/log rendering across npm 10/11/12, and loglevel handling. Otherwise
    //    write the summary line directly without npm JS startup.
    const Module = require('node:module');
    const origLoad = Module._load;
    let intercepted = false;

    const hasAllowScriptsReporter =
      npmMajor >= 12 ||
      (npmMajor === 11 && fs.existsSync(path.join(npmDir, 'lib/utils/check-allow-scripts.js')));
    const reportableUnreviewed = hasAllowScriptsReporter ? unreviewedScripts : [];
    const needsRootLifecycle =
      !ignoreScripts && hasRootLifecycleScripts(fs, path, cwd, lifecycleEvents);
    const needsNpmApi =
      scriptPlan.length > 0 || needsRootLifecycle || reportableUnreviewed.length > 0;

    const finishFastPath = async (api) => {
      if (api) {
        const { ExitHandler, Npm, log, output, runScript, getError, outputError } = api;

        const exitHandler = new ExitHandler({ process });
        const npm = new Npm();
        exitHandler.setNpm(npm);
        exitHandler.registerUncaughtHandlers();

        let err;
        let handledByNpmLoad = false;
        try {
          try {
            await npm.load();
          } catch (loadErr) {
            handledByNpmLoad = true;
            throw loadErr;
          }

          process.env.npm_command = parsed.command;
          const where = npm.prefix || cwd;
          const effectiveScriptShell = npm.config.get('script-shell') || undefined;
          const foregroundScripts = Boolean(npm.config.get('foreground-scripts'));
          const depStdio = foregroundScripts ? 'inherit' : 'pipe';

          const trashedLocations = new Set();
          const trashedBins = new Set();

          // 8a. Run dependency and workspace lifecycle scripts in rebuild.js order.
          for (const item of scriptPlan) {
            if (trashedLocations.has(item.location)) {
              continue;
            }

            const pkgDir = path.resolve(where, item.cwdRel);
            let pkg;
            try {
              pkg = JSON.parse(fs.readFileSync(path.join(pkgDir, 'package.json'), 'utf8'));
            } catch {
              pkg = {};
            }
            if (!pkg._id && pkg.name && pkg.version) {
              pkg._id = `${pkg.name}@${pkg.version}`;
            }

            const env = {
              npm_package_json: path.join(pkgDir, 'package.json'),
              npm_package_optional: boolEnv(item.optional),
              npm_package_dev: boolEnv(item.dev),
              npm_package_peer: boolEnv(item.peer),
              npm_package_dev_optional: boolEnv(item.devOptional && !item.dev && !item.optional),
            };
            if (item.resolved) {
              env.npm_package_resolved = item.resolved;
            }
            if (item.integrity) {
              env.npm_package_integrity = item.integrity;
            }

            log.info(
              'run',
              pkg._id,
              item.event,
              item.location,
              (pkg.scripts && pkg.scripts[item.event]) || '',
            );
            try {
              await runScript({
                event: item.event,
                path: pkgDir,
                pkg,
                stdio: depStdio,
                env,
                scriptShell: effectiveScriptShell,
              });
            } catch (scriptErr) {
              if (item.optional) {
                debugLog(
                  `optional script failed (${item.location} ${item.event}): ${scriptErr && scriptErr.message}`,
                );
                const toTrash =
                  Array.isArray(item.optionalRemovePaths) && item.optionalRemovePaths.length > 0
                    ? item.optionalRemovePaths
                    : [item.location];
                for (const loc of toTrash) {
                  log.verbose('reify', 'failed optional dependency', path.resolve(where, loc));
                  trashedLocations.add(loc);
                }
                if (Array.isArray(item.optionalRemoveBins)) {
                  for (const binRel of item.optionalRemoveBins) {
                    trashedBins.add(binRel);
                  }
                }
                continue;
              }
              rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
              throw scriptErr;
            }

            // Re-run `bin-links` if `preinstall` or workspace `prepare` may have created a bin
            // target that did not exist during initial materialization.
            if (
              item.hasBins &&
              (item.event === 'preinstall' || (item.isWorkspace && item.event === 'prepare'))
            ) {
              try {
                const binLinks = require(require.resolve('bin-links', { paths: [npmDir] }));
                await binLinks({
                  pkg,
                  path: path.resolve(where, item.location),
                  // Dependencies and workspace links are never top nodes (`rebuild.js` passes
                  // `node.isTop || node.globalTop`), and `bin-links` skips local top packages.
                  top: false,
                  force: false,
                  global: false,
                });
              } catch (binErr) {
                debugLog(
                  `post-script bin-links skipped (${item.location}): ${binErr && binErr.message}`,
                );
              }
            }
          }

          let effectiveAdded = added;
          if (trashedLocations.size > 0) {
            pruneTrashedOptionalDeps(fs, path, where, trashedLocations, trashedBins);
            effectiveAdded = Math.max(0, effectiveAdded - trashedLocations.size);
          } else if (scriptPlan.length > 0) {
            // Keep Hidden Lockfile mtime >= any package/workspace dir mutated by scripts so the
            // next `npm install` sees a fresh Hidden Lockfile (`shrinkwrap.js#L165-L167`).
            const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
            try {
              const now = new Date();
              fs.utimesSync(hiddenLockPath, now, now);
            } catch {
              // Best-effort refresh.
            }
          }

          // 8b. Run root lifecycle scripts.
          if (needsRootLifecycle) {
            for (const event of lifecycleEvents) {
              await runScript({
                path: where,
                args: [],
                scriptShell: effectiveScriptShell,
                stdio: 'inherit',
                event,
              });
            }
          }

          // 8c. Emit summary line and npm 11.20+/12+ unreviewed/blocked scripts warning.
          if (!npm.silent) {
            const loglevel = npm.config.get('loglevel');
            const isQuiet = loglevel === 'warn' || loglevel === 'error';
            output.standard(formatSummaryLine(effectiveAdded, startedAt, isQuiet));

            const remainingUnreviewed = reportableUnreviewed.filter(
              (entry) => !trashedLocations.has(entry.location),
            );
            emitUnreviewedScriptsWarning(log, npmMajor, remainingUnreviewed);
          }
        } catch (e) {
          err = e;
          debugLog(`lifecycle script failed: ${err && err.message}`);
          if (!handledByNpmLoad && npm.loaded) {
            const errorInfo = getError(err, { npm });
            Object.assign(err, errorInfo);
            outputError(errorInfo);
          }
        }

        if (!handledByNpmLoad && npm.loaded) {
          npm.finish(err);
        }
        exitHandler.exit(err);
        return;
      }

      if (!silent) {
        process.stdout.write(`${formatSummaryLine(added, startedAt, quiet)}\n`);
      }

      process.exitCode = 0;
    };

    Module._load = function npmReflinkInterceptMain(request, parent, isMain) {
      if (isMain && !intercepted) {
        intercepted = true;
        Module._load = origLoad;
        let api = null;
        if (needsNpmApi) {
          try {
            api = loadNpmLifecycleApi(path, npmDir);
          } catch (err) {
            // The tree is already published; let npm run normally so scripts still run.
            debugLog(`fallback: npm lifecycle API failed to load (${err && err.message})`);
            return origLoad.apply(this, arguments);
          }
        }
        finishFastPath(api).catch((err) => {
          debugLog(`lifecycle script failed: ${err && err.message}`);
          const code = err && typeof err.code === 'number' && err.code > 0 ? err.code : 1;
          process.exitCode = code;
        });
        return {};
      }
      return origLoad.apply(this, arguments);
    };
  } catch (err) {
    debugLog(`caught unexpected error: ${err && err.message}`);
  }
})();
