function installUiMode({ silent, color }) {
  if (!process.stdout || !process.stdout.isTTY) {
    return null;
  }
  const noColor = Boolean(process.env.NO_COLOR);
  return { minimal: Boolean(silent), color: Boolean(color) && !noColor };
}

function installUiData(fs, path, where) {
  let pkg;
  let lock;
  try {
    pkg = JSON.parse(fs.readFileSync(path.join(where, 'package.json'), 'utf8'));
    lock = JSON.parse(fs.readFileSync(path.join(where, 'package-lock.json'), 'utf8'));
  } catch {
    return { deps: [], total: 0 };
  }
  const packages = (lock && lock.packages) || {};
  let total = 0;
  for (const [loc, entry] of Object.entries(packages)) {
    if (loc.includes('node_modules/') && entry && !entry.link) {
      total += 1;
    }
  }
  const names = new Set();
  for (const field of ['dependencies', 'devDependencies', 'optionalDependencies']) {
    const deps = pkg && pkg[field];
    if (deps && typeof deps === 'object') {
      for (const name of Object.keys(deps)) {
        names.add(name);
      }
    }
  }
  const out = [];
  for (const name of [...names].sort()) {
    const entry = packages[`node_modules/${name}`];
    if (!entry || typeof entry.version !== 'string') {
      continue;
    }
    if (!fs.existsSync(path.join(where, 'node_modules', name))) {
      continue;
    }
    out.push([name, entry.version]);
  }
  return { deps: out, total };
}

function renderInstallUi(
  mode,
  {
    added,
    removed = 0,
    changed = 0,
    total,
    elapsedMs,
    npmVersion,
    via = 'fast path',
    note = null,
    deps,
    sources = null,
    deprecations = [],
  },
) {
  const paint = (sgr, s) => (mode.color ? `\x1b[${sgr}m${s}\x1b[39m` : s);
  const bold = (s) => (mode.color ? `\x1b[1m${s}\x1b[22m` : s);
  const dim = (s) => (mode.color ? `\x1b[2m${s}\x1b[22m` : s);
  const time = dim(`[${formatDuration(elapsedMs)}]`);
  const plural = (n) => `${n} package${n === 1 ? '' : 's'}`;
  const upToDate = added === 0 && removed === 0 && changed === 0;
  const changes = [
    [added, 'installed'],
    [removed, 'removed'],
    [changed, 'changed'],
  ].filter(([n]) => n > 0);
  if (mode.minimal) {
    const viaNpm = via === 'npm' ? ' (via npm)' : '';
    return [
      upToDate
        ? `npm-reflink: up to date ${time}${viaNpm}`
        : `npm-reflink: ${plural(changes[0][0])} ${changes[0][1]} ${time}${viaNpm}`,
    ];
  }
  const counted = upToDate ? total : added || total;
  const headline = upToDate ? 'up to date' : sources && sources.length > 0 ? sources[0] : '';
  const text = [
    bold(`npm-reflink v${HOOK_VERSION}`),
    dim(`npm ${npmVersion} · ${via === 'npm' ? 'via npm' : via}`),
    dim(headline ? `${plural(counted)} · ${headline}` : plural(counted)),
  ];
  const lines = UI_MARK_ROWS.map((row, i) => {
    let mark = '';
    for (let c = 0; c < row.length; c++) {
      const k = UI_MARK_COLORS[i][c];
      mark += k && k !== ' ' ? paint(UI_SGR[k], row[c]) : row[c];
    }
    const label = i >= 1 && i <= 3 ? text[i - 1] : '';
    return label ? `${mark}${' '.repeat(13 - row.length)}${label}` : mark;
  });
  if (note) {
    lines.push('');
    lines.push(`${paint(UI_SGR.yellow, '↳')} ${note}`);
  }
  if (!upToDate && deps.length > 0) {
    lines.push('');
    const signColor = { '+': UI_SGR.green, '~': UI_SGR.yellow, '-': UI_SGR.P };
    for (const [name, version, sign = '+'] of deps) {
      const at = version ? dim(`@${version}`) : '';
      lines.push(`${paint(signColor[sign] || UI_SGR.green, sign)} ${name}${at}`);
    }
  }
  lines.push('');
  if (upToDate) {
    lines.push(`Checked ${plural(total)} ${dim('(no changes)')} ${time}`);
  } else {
    const [[count, verb], ...rest] = changes;
    const extra = [...rest.map(([n, v]) => `${n} ${v}`), ...(sources || [])];
    const tail = extra.length > 0 ? ` ${dim(`· ${extra.join(' · ')}`)}` : '';
    lines.push(`${paint(UI_SGR.green, plural(count))} ${verb} ${time}${tail}`);
  }
  if (deprecations.length > 0) {
    lines.push('');
    const prefix = `${paint(UI_SGR.yellow, 'warn:')} deprecated`;
    for (const { id, message } of deprecations) {
      lines.push(prefixLines(prefix, `${id}: ${message}`).join('\n'));
    }
  }
  return lines;
}

const FALLBACK_REASONS = {
  'existing-tree': 'node_modules exists and needs changes',
  'shared-files': 'node_modules shares files with the store',
  'cache-miss': "packages are missing from the store and npm's cache",
  'root-preinstall': 'the project has a preinstall script',
  'root-lifecycle-script': "the project's install scripts need npm",
  'lifecycle-api-unavailable': "this npm can't run dependency scripts for npm-reflink",
  'no-rollback-identity': "dependency scripts can't be rolled back on this platform",
  'unsafe-commit': "node_modules can't be replaced atomically here",
  'unwritable-project': "the project folder isn't writable",
  'strict-allow-scripts': 'strict-allow-scripts is on',
  'git-miss': 'a Git dependency is not in the store yet',
  'git-cache-disabled': 'NPM_REFLINK_GIT_CACHE=0',
  'git-key': "a Git dependency's cache key is unknown",
  'bundled-mismatch': "bundled dependencies don't match the lockfile",
  'workspace-allow-scripts': 'a workspace sets allowScripts',
  'hidden-lockfile-format': "node_modules/.package-lock.json can't be rewritten",
};
function fallbackNote(fallback) {
  const status = /^status=\S+ reason=([\s\S]*)$/.exec(fallback);
  const reason = (status ? status[1] : fallback).trim();
  const code = /^([a-z-]+)(?::|$)/.exec(reason);
  const known = code && Object.hasOwn(FALLBACK_REASONS, code[1]) ? FALLBACK_REASONS[code[1]] : null;
  const noLockfile = /^missing lockfile at /.test(reason) ? 'no package-lock.json yet' : null;
  return `fell back to npm: ${known || noLockfile || reason}`;
}

function parseDeprecation(args) {
  const text = args.map(String).join(' ');
  const at = text.indexOf(': ');
  return at === -1
    ? { id: text, message: '' }
    : { id: text.slice(0, at), message: text.slice(at + 2) };
}

function npmPathUiData(arb) {
  const { diff, actualTree } = arb;
  let added = 0;
  let removed = 0;
  let changed = 0;
  const deps = new Map();
  const visit = (d) => {
    if (d.action === 'REMOVE') {
      removed += 1;
    } else if (d.action === 'ADD' || d.action === 'CHANGE') {
      const node = d.ideal;
      if (d.action === 'CHANGE') {
        changed += 1;
      } else if (actualTree.inventory.has(node) || (node.isInStore && !node.isLink)) {
        added += 1;
      }
      const target = node.isLink ? node.target : node;
      if (
        node.location === `node_modules/${node.name}` &&
        actualTree.edgesOut.has(node.name) &&
        target &&
        target.location.includes('node_modules/') &&
        target.package
      ) {
        deps.set(node.name, [node.name, target.package.version, d.action === 'ADD' ? '+' : '~']);
      }
    }
    for (const child of d.children || []) {
      visit(child);
    }
  };
  if (diff) {
    visit(diff);
  }
  let total = 0;
  for (const node of actualTree.inventory.values()) {
    if (node !== actualTree && !node.isLink && node.location.includes('node_modules/')) {
      total += 1;
    }
  }
  const sorted = [...deps.values()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  return { added, removed, changed, total, deps: sorted };
}

function installNpmPathUi({ fs, path, npmDir, npmVersion, note, stats, startedAt }) {
  if (!process.stdout || !process.stdout.isTTY) {
    return;
  }
  const file = path.join(npmDir, 'lib', 'utils', 'reify-output.js');
  if (require.cache[file] || !fs.existsSync(file)) {
    return;
  }
  const Module = require('node:module');
  const originalEmit = process.emit;
  const SUMMARY = /^\n(up to date|added |removed |changed |audited )/;
  const held = [];
  let holding = true;
  let hideSummary = false;
  const npmShowsWarnings = () =>
    process.env.npm_config_json !== 'true' &&
    showsWarnings(process.env.npm_config_loglevel || 'notice');
  process.emit = function npmReflinkInstallUi(event, ...args) {
    if (
      holding &&
      event === 'log' &&
      args[0] === 'warn' &&
      args[1] === 'deprecated' &&
      npmShowsWarnings()
    ) {
      held.push(args.slice(2));
      return true;
    }
    if (
      hideSummary &&
      event === 'output' &&
      args[0] === 'standard' &&
      typeof args[1] === 'string' &&
      SUMMARY.test(args[1])
    ) {
      hideSummary = false;
      return true;
    }
    return originalEmit.call(this, event, ...args);
  };
  process.once('exit', () => {
    if (holding && held.length > 0) {
      holding = false;
      writeNpmWarnings(
        npmDir,
        held.map((args) => ['deprecated', ...args]),
        process.env.npm_config_color !== 'false',
      );
    }
  });

  let original = null;
  const stub = new Module(file, null);
  const loadOriginal = () => {
    if (!original) {
      delete require.cache[file];
      try {
        original = require(file);
      } finally {
        require.cache[file] = stub;
      }
    }
    return original;
  };
  stub.exports = function reifyOutput(npm, arb, ...rest) {
    const real = loadOriginal();
    const ui = installProgress();
    if (ui) {
      ui.close();
    }
    let lines = null;
    try {
      const color = typeof npm.color === 'boolean' ? npm.color : true;
      const mode = installUiMode({ silent: Boolean(npm.silent), color });
      const isInstall = ['install', 'ci', 'update'].includes(npm.command);
      if (mode && isInstall && !npm.flatOptions.json && !npm.global && !npm.config.get('dry-run')) {
        const data = npmPathUiData(arb);
        const prefetched = stats ? stats.prefetched : 0;
        const hits = stats ? stats.hit + stats.gitHit - prefetched : 0;
        const misses = stats ? stats.miss + stats.gitMiss : 0;
        lines = renderInstallUi(mode, {
          ...data,
          elapsedMs: Math.max(0, Date.now() - startedAt),
          npmVersion,
          via: postResolveInstalled ? 'fast path' : 'npm',
          note: postResolveInstalled ? 'resolved by npm' : note,
          sources:
            !postResolveInstalled && hits + prefetched + misses > 0
              ? [
                  `${hits} from store`,
                  ...(prefetched > 0 ? [`${prefetched} downloaded`] : []),
                  `${misses} extracted by npm`,
                ]
              : null,
          deprecations: mode.minimal ? [] : held.map(parseDeprecation),
        });
      }
    } catch (err) {
      debugLog(`install UI unavailable: ${err && err.message}`);
      lines = null;
    }
    holding = false;
    if (!lines) {
      for (const args of held.splice(0)) {
        originalEmit.call(process, 'log', 'warn', 'deprecated', ...args);
      }
      return real.call(this, npm, arb, ...rest);
    }
    held.length = 0;
    originalEmit.call(process, 'output', 'standard', lines.join('\n'));
    hideSummary = true;
    try {
      return real.call(this, npm, arb, ...rest);
    } finally {
      hideSummary = false;
    }
  };
  stub.filename = file;
  stub.paths = Module._nodeModulePaths(path.dirname(file));
  stub.loaded = true;
  require.cache[file] = stub;
  debugLog('install UI armed for npm');
}
