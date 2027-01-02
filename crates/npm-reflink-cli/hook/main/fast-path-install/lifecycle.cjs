function readLifecycleManifest(fs, path, dir) {
  const text = fs.readFileSync(path.join(dir, 'package.json'), 'utf8');
  return JSON.parse(text.replace(/^\uFEFF/, ''));
}

function hasRootLifecycleScripts(fs, path, cwd, events) {
  let pkg;
  try {
    pkg = readLifecycleManifest(fs, path, cwd);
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

  if (pkg.gypfile !== false && fs.existsSync(path.join(cwd, 'binding.gyp'))) {
    return true;
  }
  return false;
}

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

function jsonFormatOf(text) {
  const txt = text.replace(/^\uFEFF/, '');
  const match = txt.match(/^(?:\{\}|\[\])((?:\r?\n)+)?$/) ||
    txt.match(/^\s*[{[]((?:\r?\n)+)([\s\t]*)/) || [null, '', ''];
  const newline = match[1] === undefined ? '\n' : match[1];
  const indent = match[2] === undefined ? '  ' : match[2];
  return { indent: indent || 2, newline: newline || '\n' };
}

function stringifyLikeShrinkwrap(value, format) {
  return `${JSON.stringify(value, null, format.indent)}\n`.replace(/\n/g, format.newline);
}

function pruneTrashedOptionalDeps(fs, path, where, trashedLocations, trashedBins, format) {
  for (const binRel of trashedBins) {
    try {
      fs.rmSync(path.resolve(where, binRel), { recursive: true, force: true });
    } catch {
    }
  }

  for (const loc of trashedLocations) {
    const absPath = path.resolve(where, loc);
    try {
      fs.rmSync(absPath, { recursive: true, force: true });
    } catch {
    }
  }

  const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
  try {
    const text = fs.readFileSync(hiddenLockPath, 'utf8');
    const hidden = JSON.parse(text);
    if (hidden && hidden.packages && typeof hidden.packages === 'object') {
      for (const loc of trashedLocations) {
        delete hidden.packages[loc];
      }
      const keep =
        format && typeof format.indent === 'string' && typeof format.newline === 'string'
          ? format
          : jsonFormatOf(text);
      fs.writeFileSync(hiddenLockPath, stringifyLikeShrinkwrap(hidden, keep));
    }
  } catch (err) {
    debugLog(`failed to update hidden lockfile after optional failure: ${err && err.message}`);
  }
}

async function countInstalledFunding(path, npmDir, where, flatOptions, planned) {
  try {
    const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
    const Arborist = load('@npmcli/arborist');
    const { readTree } = load('libnpmfund');
    const tree = await new Arborist({ ...flatOptions, path: where }).loadActual();
    return readTree(tree, { countOnly: true }).length;
  } catch (err) {
    debugLog(`funding: could not recount after an optional failure: ${err && err.message}`);
    return planned;
  }
}

function emitUnreviewedScriptsWarning(log, npmMajor, unreviewedScripts) {
  if (!unreviewedScripts.length) {
    return;
  }
  const count = unreviewedScripts.length;
  const header =
    npmMajor >= 12
      ? `${count} ${count === 1 ? 'package had' : 'packages had'}` +
        ` install scripts blocked because they are not covered by` +
        ` allowScripts:`
      : `${count} ${count === 1 ? 'package has' : 'packages have'}` +
        ` install scripts not yet covered by allowScripts:`;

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

function binsLinkedBefore({ event, linksPass }) {
  if (!linksPass) {
    return event === 'preinstall' ? 'nothing' : 'packages';
  }
  return event === 'preinstall' || event === 'prepare' ? 'packages' : 'everything';
}

function rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, command, linkedBins) {
  if (publishedTrees.length === 0) {
    return false;
  }
  try {
    incHookCounter('spawn_rollback_publication');
    const res = spawnSync(bin, ['rollback-publication', '--cwd', where, '--command', command], {
      encoding: 'utf8',
      input: JSON.stringify(
        publishedTrees.map((tree) =>
          tree.path === 'node_modules' ? { ...tree, linkedBins } : tree,
        ),
      ),
      stdio: ['pipe', 'pipe', 'pipe'],
      timeout: 120_000,
      windowsHide: true,
    });
    forwardCounterLines(res.stderr);
    if (res.error || res.status !== 0) {
      debugLog(
        `rollback: failed (${(res.error && res.error.message) || `status ${res.status}`}` +
          `): ${res.stderr || ''}`,
      );
      return false;
    }
    debugLog(`rollback: ${(res.stdout || '').trim()}`);
    const outcome = JSON.parse((res.stdout || '').trim() || '{}');
    return Boolean(outcome && outcome.rolledBack);
  } catch (err) {
    debugLog(`rollback: failed: ${err && err.message}`);
    return false;
  }
}

function linkBinPhase(h, where, links, trashedLocations, createdByInstall) {
  const { fs, path, spawnSync, bin, npmMajor } = h;
  const pending = links.filter((link) => {
    if (
      trashedLocations.has(link.nodePath) ||
      (link.storeTarget && trashedLocations.has(link.storeTarget))
    ) {
      return false;
    }
    const pkgRoot = link.workspaceTarget ?? link.storeTarget ?? link.nodePath;
    const target = path.resolve(where, pkgRoot, link.targetRelInPkg);
    try {
      fs.lstatSync(target);
    } catch {
      return false;
    }
    try {
      if (fs.readlinkSync(path.resolve(where, link.linkRelPath)) !== link.symlinkTarget) {
        return true;
      }
    } catch {
      return true;
    }
    return createdByInstall && needsBinFix(fs, target, npmMajor);
  });
  if (pending.length === 0) {
    return;
  }
  incHookCounter('spawn_relink_bins');
  const res = spawnSync(bin, ['relink-bins', '--cwd', where], {
    encoding: 'utf8',
    input: JSON.stringify(pending),
    stdio: ['pipe', 'pipe', 'pipe'],
    timeout: 120_000,
    windowsHide: true,
  });
  forwardCounterLines(res.stderr);
  if (res.error || res.status !== 0) {
    throw new Error(
      `npm-reflink relink-bins failed (` +
        `${(res.error && res.error.message) || `status ${res.status}`}` +
        `): ${(res.stderr || '').trim()}`,
    );
  }
  debugLog(`bin phase: re-pointed ${(res.stdout || '').trim()} of ${pending.length} .bin link(s)`);
}

function needsBinFix(fs, file, npmMajor) {
  let stat;
  try {
    stat = fs.statSync(file);
  } catch {
    return false;
  }
  if (!stat.isFile()) {
    return false;
  }
  const execMode = 0o777 & ~process.umask();
  const npmKeepsExtraBits = npmMajor >= 12;
  const checkedBits = npmKeepsExtraBits ? execMode : 0o777;
  const executable = isStoreFile(stat)
    ? (stat.mode & 0o111) === 0o111
    : (stat.mode & checkedBits) === execMode;
  return !executable || hasWindowsHashbang(fs, file);
}

function isStoreFile(stat) {
  return stat.nlink > 1 && (stat.mode & 0o222) === 0;
}

const INTERRUPT_SIGNALS = { SIGINT: 130, SIGTERM: 143, SIGHUP: 129 };

function armInterruptRollback(rollback, report = () => {}, deferInterrupt = () => false) {
  const listeners = new Map();
  const disarm = () => {
    for (const [signal, listener] of listeners) {
      process.removeListener(signal, listener);
    }
    listeners.clear();
  };
  for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
    const listener = () => {
      disarm();
      if (deferInterrupt(signal)) {
        return;
      }
      debugLog(`interrupted by ${signal}: rolling back the published tree`);
      report(rollback(signal));
      if (process.listenerCount(signal) === 0) {
        try {
          process.kill(process.pid, signal);
        } catch {
          process.exit(INTERRUPT_SIGNALS[signal]);
        }
      }
    };
    listeners.set(signal, listener);
    process.on(signal, listener);
  }
  return disarm;
}

function hasWindowsHashbang(fs, file) {
  let fd = null;
  try {
    fd = fs.openSync(file, 'r');
    const buf = Buffer.alloc(2048);
    const length = fs.readSync(fd, buf, 0, buf.length, 0);
    return /^#![^\n]+\r\n/.test(buf.toString('latin1', 0, length));
  } catch {
    return false;
  } finally {
    if (fd !== null) {
      fs.closeSync(fd);
    }
  }
}
