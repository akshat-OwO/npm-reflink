const UI_MARK_ROWS = ['   ⣤⣶⣿⣿⣶⣆', ' ⢀⣴⣿⣝⣿⣿⣿⣷⣦⡀', ' ⠈⠋⠉⠙⣾⣿⠟⠉⠛⠃', '     ⢸⠇'];
const UI_MARK_COLORS = ['   PPPPPP', ' PPPPPPGGGG', ' PPPPPGGGGG', '     PG'];
const UI_SGR = {
  P: '38;5;132',
  G: '38;5;178',
  green: '38;5;78',
  yellow: '38;5;179',
  red: '38;5;167',
};

const YARN_LOCK_WARNING = [
  'npm-reflink',
  'found yarn.lock. Updating it is not supported, so it was left as it is',
];

function yarnLockWarnings(fs, path, where) {
  const found = fs.statSync(path.join(where, 'yarn.lock'), { throwIfNoEntry: false });
  return found && found.size > 0 ? [YARN_LOCK_WARNING] : [];
}

function showsWarnings(loglevel) {
  return loglevel !== 'silent' && loglevel !== 'error';
}

function stripControl(text) {
  const control = /[\x00-\x08\x0c\x0e-\x1f\x7f-\x9f]/;
  if (!control.test(text)) {
    return text;
  }
  let out = '';
  for (let i = 0; i < text.length; i++) {
    const char = text[i];
    const code = char.charCodeAt(0);
    if (!control.test(char)) {
      out += char;
    } else if (code === 27 && /^\[[0-9;]{0,8}m/.test(text.slice(i + 1, i + 11))) {
      out += char;
    } else {
      out += `^${String.fromCharCode(code <= 31 ? code + 64 : code - 64)}`;
    }
  }
  return out;
}

function npmTextCleaner(npmDir) {
  const fs = require('node:fs');
  const path = require('node:path');
  let redact = (text) => text;
  try {
    const format = fs.readFileSync(path.join(npmDir, 'lib', 'utils', 'format.js'), 'utf8');
    const mod = format.includes('redactLog')
      ? require(require.resolve('@npmcli/redact', { paths: [npmDir] }))
      : null;
    if (mod && typeof mod.redactLog === 'function') {
      redact = mod.redactLog;
    }
  } catch {
  }
  const seen = new Map();
  return (text) => {
    const raw = String(text);
    let out = seen.get(raw);
    if (out === undefined) {
      const cleaned = redact(stripControl(raw));
      out = typeof cleaned === 'string' ? cleaned : raw;
      seen.set(raw, out);
    }
    return out;
  };
}

function resultDeprecations(result) {
  return Array.isArray(result.deprecations)
    ? result.deprecations.filter(
        (d) => d && typeof d.id === 'string' && typeof d.message === 'string',
      )
    : [];
}

function cleanDeprecations(npmDir, deprecations) {
  if (deprecations.length === 0) {
    return [];
  }
  const clean = npmTextCleaner(npmDir);
  return deprecations.map((d) => ({ id: clean(d.id), message: clean(d.message) }));
}

function writeInterrupted(startedAt, state, { color = true, silent = false } = {}) {
  const ui = installProgress();
  if (ui) {
    ui.close();
  }
  if (silent || !process.stderr.isTTY) {
    return;
  }
  const mark = color && !process.env.NO_COLOR ? `\x1b[${UI_SGR.red}m✗\x1b[39m` : '✗';
  const elapsed = formatDuration(Math.max(0, Date.now() - startedAt));
  try {
    process.stderr.write(`\r\x1b[2K${mark} interrupted after ${elapsed} · ${state}\n`);
  } catch {
  }
}

function warnPrefix(title, paint) {
  const level = paint ? ['\x1b[1mnpm\x1b[22m', '\x1b[33mwarn\x1b[39m'] : ['npm', 'warn'];
  if (title === null) {
    return level;
  }
  return [...level, paint ? `\x1b[94m${title}\x1b[39m` : title];
}

function prefixLines(prefix, text) {
  return text.split(/\r?\n/).map((line) => (line ? `${prefix} ${line}` : prefix));
}

function paintsStderr(color) {
  return color === 'always' || Boolean(color && process.stderr.isTTY && !process.env.NO_COLOR);
}

function writeDeprecations(npmDir, deprecations, color) {
  if (deprecations.length === 0) {
    return;
  }
  const prefix = warnPrefix('deprecated', paintsStderr(color)).join(' ');
  const clean = npmTextCleaner(npmDir);
  for (const { id, message } of deprecations) {
    const text = `${clean(`${id}:`)} ${clean(message)}`;
    process.stderr.write(`${prefixLines(prefix, text).join('\n')}\n`);
  }
}

function resultEngineWarnings(result) {
  if (!Array.isArray(result.engineWarnings)) {
    return [];
  }
  const out = [];
  for (const w of result.engineWarnings) {
    if (!w || typeof w.requiredJson !== 'string') {
      continue;
    }
    let required;
    try {
      required = JSON.parse(w.requiredJson);
    } catch {
      continue;
    }
    const str = (v) => (typeof v === 'string' ? v : undefined);
    out.push([
      'Unsupported engine',
      { package: str(w.id), required, current: { node: str(w.node), npm: str(w.npm) } },
    ]);
  }
  return out;
}

function devEngineWarnings(npmDir, npmVersion, cwd) {
  const fs = require('node:fs');
  const path = require('node:path');
  try {
    const text = fs.readFileSync(path.join(cwd, 'package.json'), 'utf8');
    const { devEngines } = JSON.parse(text.replace(/^\uFEFF/, ''));
    const { checkDevEngines, currentEnv } = require(
      require.resolve('npm-install-checks', { paths: [npmDir] }),
    );
    const current = currentEnv.devEngines({ nodeVersion: process.version, npmVersion });
    const intro =
      'The developer of this package has specified the following through devEngines';
    return checkDevEngines(devEngines, current)
      .filter((failure) => failure.isWarn)
      .flatMap((failure, i) => [
        [
          ...(i === 0 ? [intro] : []),
          failure.message,
          ...failure.errors.map((error) => error.message),
        ].join('\n'),
        { current: failure.current, required: failure.required },
      ]);
  } catch (err) {
    debugLog(`devEngines warning unavailable: ${err && err.message}`);
    return [];
  }
}

function resultConfigWarnings(result, env = process.env) {
  if (!Array.isArray(result.configWarnings)) {
    return [];
  }
  const warnings = result.configWarnings.filter(
    (w) => w && typeof w.message === 'string' && typeof w.source === 'string',
  );
  const conf = Object.create(null);
  for (const name of Object.keys(env)) {
    if (!/^npm_config_/i.test(name) || env[name] === '') {
      continue;
    }
    let key = name.slice('npm_config_'.length);
    if (!key.startsWith('//')) {
      key = key.replace(/(?!^)_/g, '-').toLowerCase();
    }
    conf[key] = true;
  }
  const envOrder = new Map(Object.keys(conf).map((key, idx) => [key, idx]));
  const inEnvOrder = (group) => {
    const envWarnings = group
      .filter((w) => w.source === 'env')
      .sort(
        (a, b) =>
          (envOrder.get(a.key) ?? envOrder.size) - (envOrder.get(b.key) ?? envOrder.size),
      );
    return group.map((w) => (w.source === 'env' ? envWarnings.shift() : w));
  };
  return [
    ...inEnvOrder(warnings.filter(isDeprecatedSetting)),
    ...inEnvOrder(warnings.filter((w) => !isDeprecatedSetting(w))),
  ];
}

function isDeprecatedSetting(warning) {
  return warning.deprecated === true && typeof warning.key === 'string';
}

function writeConfigWarnings(npmDir, warnings, color) {
  const args = warnings.map((w) =>
    isDeprecatedSetting(w) ? ['config', w.key, w.message] : [w.message],
  );
  writeNpmWarnings(npmDir, args, color);
}

function unpackWarnings(gitWarnings, deprecations) {
  const phase = ({ bundleDepth }) => bundleDepth ?? Number.MAX_SAFE_INTEGER;
  return [
    ...gitWarnings.map((w) => ({ phase: phase(w), args: [w.message] })),
    ...deprecations.map((d) => ({
      phase: phase(d),
      args: ['deprecated', `${d.id}: ${d.message}`],
    })),
  ]
    .sort((a, b) => a.phase - b.phase)
    .map(({ args }) => args);
}

function writeEngineWarnings(npmDir, warnings, color) {
  writeNpmWarnings(npmDir, warnings.map((args) => ['EBADENGINE', ...args]), color);
}

function writeNpmWarnings(npmDir, warnings, color) {
  if (warnings.length === 0) {
    return;
  }
  const paint = paintsStderr(color);
  let format;
  try {
    format = require(require('node:path').join(npmDir, 'lib', 'utils', 'format.js'))
      .formatWithOptions;
  } catch {
    format = null;
  }
  for (const [title, ...args] of warnings) {
    const prefix = warnPrefix(title, paint);
    if (typeof format === 'function') {
      process.stderr.write(format({ colors: paint, prefix }, ...args));
      continue;
    }
    const text = require('node:util').formatWithOptions({ colors: paint }, ...args);
    process.stderr.write(`${prefixLines(prefix.join(' '), stripControl(text)).join('\n')}\n`);
  }
}
