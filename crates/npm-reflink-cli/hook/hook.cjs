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
]);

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

// npm-internal modules the hook loads to run root lifecycle scripts the way npm does. Their paths
// and APIs are private and moved between npm releases (npm 10.0.0 ships `lib/utils/exit-handler.js`
// instead of `lib/cli/exit-handler.js`), so the hook only takes over when all of them exist.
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
  const { output } = require(require.resolve('proc-log', { paths: [npmDir] }));
  const runScript = require(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
  const { getError } = require(path.join(npmDir, 'lib/utils/error-message.js'));
  const { outputError } = require(path.join(npmDir, 'lib/utils/output-error.js'));
  if (
    typeof ExitHandler !== 'function' ||
    typeof Npm !== 'function' ||
    !output ||
    typeof output.standard !== 'function' ||
    typeof runScript !== 'function' ||
    typeof getError !== 'function' ||
    typeof outputError !== 'function'
  ) {
    throw new Error('unsupported npm lifecycle API');
  }
  return { ExitHandler, Npm, output, runScript, getError, outputError };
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

    // 6. Root lifecycle scripts run through npm's private lifecycle API after the Fast-Path. When
    //    npm lacks it, ask Rust to fall back before mutating `node_modules` unless the effective
    //    config ignores scripts (Rust resolves `ignore-scripts` from CLI, env and `.npmrc`).
    const lifecycleEvents =
      npmMajor !== null && npmMajor >= 12
        ? POST_REIFY_ROOT_LIFECYCLE_EVENTS
        : ROOT_LIFECYCLE_EVENTS;
    const lifecycleApiAvailable = hasNpmLifecycleApi(fs, path, npmDir);
    if (!lifecycleApiAvailable) {
      debugLog('npm lifecycle API unavailable; root scripts require fallback');
    }

    // 7. Dispatch to `npm-reflink fast-path`.
    const debug = isDebugEnabled();
    const bin = resolveBinary(fs, path);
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
      '--fallback-on-dep-scripts',
    ];
    if (!lifecycleApiAvailable) {
      fpArgs.push('--fallback-on-root-scripts');
    }
    if (npmMajor !== null) {
      fpArgs.push('--npm-major', String(npmMajor));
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

    if (spawnRes.error) {
      debugLog(`fallback: spawn error (${spawnRes.error.code || spawnRes.error.message})`);
      return;
    }
    if (spawnRes.signal) {
      debugLog(`fallback: terminated by signal ${spawnRes.signal}`);
      return;
    }
    if (spawnRes.status !== 0) {
      debugLog(`fallback: fast-path exited with status ${spawnRes.status}`);
      return;
    }

    let result;
    try {
      result = JSON.parse((spawnRes.stdout || '').trim());
    } catch (err) {
      debugLog(`fallback: invalid JSON (${err && err.message})`);
      return;
    }

    if (!result || typeof result !== 'object') {
      debugLog('fallback: non-object JSON response');
      return;
    }
    if (result.status !== 'done' && result.status !== 'noop') {
      debugLog(`fallback: status=${result.status} reason=${result.reason || 'unknown'}`);
      return;
    }
    if (Array.isArray(result.scripts) && result.scripts.length > 0) {
      debugLog(`fallback: ${result.scripts.length} dependency script(s) require npm`);
      return;
    }

    const ignoreScripts = Boolean(result.ignoreScripts);
    const silent = Boolean(result.silent);
    const quiet = Boolean(result.quiet);
    const added = typeof result.added === 'number' && result.added >= 0 ? result.added : 0;

    debugLog(
      `dispatch version=${HOOK_VERSION} status=${result.status} added=${added} npmMajor=${npmMajor}`,
    );

    // 8. Short-circuit npm's main entrypoint. When root lifecycle scripts must run, load npm
    //    itself (`new Npm()`, `await npm.load()`, `ExitHandler`) so scripts receive npm's exact
    //    `set-envs` environment, `NODE_ENV`, display/log rendering across npm 10/11/12, and
    //    loglevel handling. Otherwise write the summary line directly without npm JS startup.
    const Module = require('node:module');
    const origLoad = Module._load;
    let intercepted = false;

    const needsLifecycle = !ignoreScripts && hasRootLifecycleScripts(fs, path, cwd, lifecycleEvents);

    const finishFastPath = async (api) => {
      if (api) {
        const { ExitHandler, Npm, output, runScript, getError, outputError } = api;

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
          for (const event of lifecycleEvents) {
            await runScript({
              path: where,
              args: [],
              scriptShell: effectiveScriptShell,
              stdio: 'inherit',
              event,
            });
          }

          if (!npm.silent) {
            const loglevel = npm.config.get('loglevel');
            const isQuiet = loglevel === 'warn' || loglevel === 'error';
            output.standard(formatSummaryLine(added, startedAt, isQuiet));
          }
        } catch (e) {
          err = e;
          debugLog(`root script failed: ${err && err.message}`);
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
        if (needsLifecycle) {
          try {
            api = loadNpmLifecycleApi(path, npmDir);
          } catch (err) {
            // The tree is already published; let npm run normally so root scripts still run.
            debugLog(`fallback: npm lifecycle API failed to load (${err && err.message})`);
            return origLoad.apply(this, arguments);
          }
        }
        finishFastPath(api).catch((err) => {
          debugLog(`root script failed: ${err && err.message}`);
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
