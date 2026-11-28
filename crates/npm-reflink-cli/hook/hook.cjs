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

// User dot-entries `npm install` keeps in an existing `node_modules` (mirrors
// `is_preserved_user_dot_name` in `npm-reflink-fs/src/swap.rs`).
function isPreservedUserDotName(name) {
  return (
    name.startsWith('.') &&
    name !== '.bin' &&
    name !== '.package-lock.json' &&
    name !== '.store' &&
    !name.startsWith('.npm-reflink-')
  );
}

// After a required dependency or workspace lifecycle script fails, restore what npm's reify
// rollback (`_rollbackCreateSparseTree`, run around `[_build]` in
// `workspaces/arborist/lib/arborist/reify.js`) leaves behind, so a retry runs the scripts again
// instead of seeing a fresh Hidden Lockfile and reporting a no-op. Trees that did not exist are
// removed; trees that existed keep only the user dot-entries `install` preserves (`ci` wipes
// everything). The Hidden Lockfile goes first so an interrupted cleanup can never yield a no-op.
function rollbackPublishedTrees(fs, path, where, publishedTrees, command) {
  try {
    fs.rmSync(path.join(where, 'node_modules', '.package-lock.json'), { force: true });
  } catch (err) {
    debugLog(`rollback: could not remove Hidden Lockfile: ${err && err.message}`);
  }
  for (const tree of publishedTrees) {
    if (!tree || typeof tree.path !== 'string') {
      continue;
    }
    const abs = path.join(where, tree.path);
    try {
      if (!tree.existed) {
        fs.rmSync(abs, { recursive: true, force: true });
        continue;
      }
      for (const name of fs.readdirSync(abs)) {
        if (command === 'install' && isPreservedUserDotName(name)) {
          continue;
        }
        fs.rmSync(path.join(abs, name), { recursive: true, force: true });
      }
    } catch (err) {
      debugLog(`rollback: could not restore ${tree.path}: ${err && err.message}`);
    }
  }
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
              rollbackPublishedTrees(fs, path, where, publishedTrees, parsed.command);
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
