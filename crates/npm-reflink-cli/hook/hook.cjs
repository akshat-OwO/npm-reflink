// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

const HOOK_VERSION = '__NPM_REFLINK_VERSION__';
const RECORDED_BIN = '__NPM_REFLINK_BIN__';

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

// Wall-clock milestones of a Fast-Path Prefetch, for `NPM_REFLINK_DEBUG=1` only: the latest
// moment a download's last byte arrived and the latest moment a download reached the Package
// Store. `scripts/bench.sh` lines the `timeline` lines up with its registry mirror's log, so
// every `timeline` value is epoch milliseconds.
const prefetchTimeline = { lastByte: 0, lastStored: 0 };

function noteTimeline(field) {
  if (isDebugEnabled()) {
    prefetchTimeline[field] = Math.max(prefetchTimeline[field], Date.now());
  }
}

// One prefetch round that started at `start` and fetched `count` packages has just settled.
function logPrefetchTimeline(start, count) {
  if (isDebugEnabled()) {
    debugLog(
      `timeline prefetch start=${start} last_byte=${prefetchTimeline.lastByte} last_stored=${prefetchTimeline.lastStored} settled=${Date.now()} packages=${count}`,
    );
  }
}

// How many prefetch downloads to keep in flight for one origin: twice npm's `maxsockets`, so
// npm's agent always has the next request ready when a socket frees up, without building
// thousands of requests on the main thread before the first one goes out.
function prefetchLimit(opts) {
  const sockets = opts && opts.maxSockets;
  if (typeof sockets !== 'number' || !(sockets > 0)) {
    return 30;
  }
  return Number.isFinite(sockets) ? Math.ceil(sockets) * 2 : Infinity;
}

// The pool a request takes a socket from: npm's agent caps sockets for each origin.
function requestOrigin(url) {
  try {
    return new URL(url).origin;
  } catch {
    return '';
  }
}

// Runs `task(item, release)` on every item and resolves as `Promise.allSettled` would: one
// `{ status, value | reason }` per item, in the order of `items`, once every task has settled.
// A failure doesn't stop the rest. Items with the same `keyOf` share `limit` lanes and start in
// their order in `items`. A task frees its lane when it calls `release` or settles, whichever
// comes first, so the next item can start while the task still finishes work that holds no
// socket. Calling `release` again, or after the task settles, does nothing.
async function settleBounded(items, limit, keyOf, task) {
  const outcomes = new Array(items.length);
  const running = [];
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
      while (next < indices.length) {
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
  await Promise.all(lanes);
  // Every item has started; wait for the ones that freed their lane early.
  await Promise.all(running);
  return outcomes;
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

// npm's own summary line, printed off a TTY (on a TTY, the install UI replaces it). Mirrors
// `reify-output.js` `packagesChangedMessage` without an audit: `removed` and `changed` count what
// an in-place update of an existing tree removed and replaced.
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

// npm-reflink's install UI (#45, style B): shown in place of npm's summary line when stdout is a
// TTY. Off a TTY, output stays npm's own (`formatSummaryLine`).
//
// The mark is `assets/icon.svg` rasterized to 24x16 braille dots (a dot is set where the icon
// covers at least 30% of it), each cell colored plum or gold by what covers most of its dots.
//
// Colors are 256-color SGR codes: npm's formatter (`lib/utils/format.js` `STRIP_C01`) escapes any
// SGR longer than `38;5;255`, which a 24-bit color is, and some terminals lack 24-bit color.
const UI_MARK_ROWS = ['   ⣤⣶⣿⣿⣶⣆', ' ⢀⣴⣿⣝⣿⣿⣿⣷⣦⡀', ' ⠈⠋⠉⠙⣾⣿⠟⠉⠛⠃', '     ⢸⠇'];
const UI_MARK_COLORS = ['   PPPPPP', ' PPPPPPGGGG', ' PPPPPGGGGG', '     PG'];
const UI_SGR = {
  P: '38;5;132',
  G: '38;5;178',
  green: '38;5;78',
  yellow: '38;5;179',
  red: '38;5;167',
};

// Whether npm shows warnings at this `loglevel` (`display.js` `LEVEL_OPTIONS`: `warn` and up).
function showsWarnings(loglevel) {
  return loglevel !== 'silent' && loglevel !== 'error';
}

// npm's `lib/utils/format.js` `STRIP_C01`: C0 and C1 control characters other than tab and
// newlines print as `^X`, except an ESC that starts an SGR of up to 8 characters.
function stripControl(text) {
  // eslint-disable-next-line no-control-regex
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

// Cleans registry-supplied text (a deprecation message) before npm-reflink prints it itself, as
// this npm's formatter would: control characters escaped, and, where `lib/utils/format.js`
// redacts (npm 11 and later), credentials redacted with npm's own `@npmcli/redact`. Both depend
// on the text alone, so each distinct text is cleaned once: a large tree repeats the same id for
// every copy of a deprecated package, and the same message for many of its versions.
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
    // Then npm couldn't redact either.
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

// The `deprecations` a Fast-Path result lists, as `{ id, message }` cleaned by the function
// `cleaner()` returns. `cleaner` runs only when there is something to clean, so an install
// without deprecations never loads npm's redactor.
function resultDeprecations(result, cleaner = () => (text) => text) {
  const listed = Array.isArray(result.deprecations)
    ? result.deprecations.filter(
        (d) => d && typeof d.id === 'string' && typeof d.message === 'string',
      )
    : [];
  if (listed.length === 0) {
    return [];
  }
  const clean = cleaner();
  return listed.map((d) => ({ id: clean(d.id), message: clean(d.message) }));
}

// Style B's line for an interrupted install, on stderr when it is a TTY:
// `✗ interrupted after 3.2s · <state>`, where `state` says what `node_modules` holds now. It
// clears the progress display first.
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
    // The terminal is gone.
  }
}

// The `npm warn <title>` prefix of npm's display: `npm` bold, `warn` yellow, the title bright
// blue, when `paint`.
function warnPrefix(title, paint) {
  return paint
    ? ['\x1b[1mnpm\x1b[22m', '\x1b[33mwarn\x1b[39m', `\x1b[94m${title}\x1b[39m`]
    : ['npm', 'warn', title];
}

// Writes `npm warn deprecated <id>: <message>` to stderr the way npm's display does, for when
// npm hasn't loaded: `npm` bold, `warn` yellow, `deprecated` bright blue, when stderr is a TTY
// and color is on.
function writeDeprecations(deprecations, color) {
  const paint = color && process.stderr.isTTY && !process.env.NO_COLOR;
  const prefix = warnPrefix('deprecated', paint).join(' ');
  for (const { id, message } of deprecations) {
    process.stderr.write(`${prefix} ${id}: ${message}\n`);
  }
}

// The `engineWarnings` a Fast-Path result lists: what Arborist's `#checkEngineAndPlatform` logs
// for each node whose `engines` the runtime fails, without `engine-strict`, as the arguments of its
// `log.warn('EBADENGINE', 'Unsupported engine', { package, required, current })`. `required`
// keeps the key order of the lockfile or `package.json`, as npm prints it.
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

// The `configWarnings` a Fast-Path result lists: what npm's `Config#checkUnknown` logs loading
// its config, in npm's load order. npm reads `npm_config_*` in `process.env` order (`loadEnv`),
// which the Fast-Path's sorted environment can't tell, so the `env` ones are put in that order
// here: by the first variable npm reads as each key.
function resultConfigWarnings(result, env = process.env) {
  if (!Array.isArray(result.configWarnings)) {
    return [];
  }
  const warnings = result.configWarnings.filter(
    (w) => w && typeof w.message === 'string' && typeof w.source === 'string',
  );
  // Built like `Config#loadEnv`'s `conf`, so its keys come in the order npm checks them: a plain
  // object lists array-index keys (`npm_config_1`) first.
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
  const envWarnings = warnings
    .filter((w) => w.source === 'env')
    .sort(
      (a, b) =>
        (envOrder.get(a.key) ?? envOrder.size) - (envOrder.get(b.key) ?? envOrder.size),
    );
  return warnings.map((w) => (w.source === 'env' ? envWarnings.shift() : w));
}

// Writes the `EBADENGINE` warnings to stderr the way npm's display does, for when npm hasn't
// loaded (see `writeNpmWarnings`).
function writeEngineWarnings(npmDir, warnings, color) {
  writeNpmWarnings(npmDir, warnings.map((args) => ['EBADENGINE', ...args]), color);
}

// Writes each `log.warn(title, ...args)` in `warnings` to stderr the way npm's display does, for
// when npm hasn't loaded: npm's own `lib/utils/format.js` lays out and cleans the lines, with its
// colors when stderr is a TTY and color is on. A lone argument is all title, as in npm.
function writeNpmWarnings(npmDir, warnings, color) {
  if (warnings.length === 0) {
    return;
  }
  const paint = Boolean(color && process.stderr.isTTY && !process.env.NO_COLOR);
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
    const head = prefix.join(' ');
    const text = require('node:util').formatWithOptions({ colors: paint }, ...args);
    process.stderr.write(
      text
        .split(/\r?\n/)
        .map((l) => `${head}${l ? ' ' : ''}${l}\n`)
        .join(''),
    );
  }
}

// The install's progress display, on stderr: a line for each step that ended
// (`✓ Read lockfile · 1,204 packages  40ms`) and one live line for the running step, with a bar
// where the total is known. Nothing shows before 200 ms into the install, as npm waits before its
// spinner, and the whole display is cleared before the summary, so a terminal's scrollback holds
// what it held without npm-reflink. Shown only where npm shows its spinner: stderr and stdout are
// TTYs, not CI, not a dumb terminal, and npm's `progress` and `loglevel` allow it.
//
// While the hook waits for `npm-reflink fast-path`, which it runs synchronously, the binary draws
// its own steps on the same terminal (`handOff` and `adopt`; see `src/progress.rs`, whose look
// this keeps in step with). Once npm loads, npm's display draws through this one (see
// `patchNpmDisplaySource`), so npm's own writes clear the display first and redraw it after.
const PROGRESS_KEY = Symbol.for('npm-reflink.progress');
const PROGRESS_SHOW_AFTER_MS = 200;
const PROGRESS_FRAME_MS = 80;
const PROGRESS_FRAMES = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const PROGRESS_BAR_WIDTH = 24;
const PROGRESS_LABEL_WIDTH = 17;

// `1,204`.
function formatCount(n) {
  return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ',');
}

// `1 package`, `1,204 packages`.
function pluralCount(n, noun) {
  return n === 1 ? `1 ${noun}` : `${formatCount(n)} ${noun}s`;
}

// A step's time: `40ms`, `4.1s`, `12s`, `2m 5s`. Keep in step with `step_duration` in
// `src/progress.rs`.
function stepDuration(ms) {
  const t = Math.max(0, Math.floor(ms));
  if (t < 1_000) return `${t}ms`;
  if (t < 10_000) return `${Math.floor(t / 1_000)}.${Math.floor((t % 1_000) / 100)}s`;
  if (t < 60_000) return `${Math.floor(t / 1_000)}s`;
  return `${Math.floor(t / 60_000)}m ${Math.floor((t % 60_000) / 1_000)}s`;
}

// Cuts `line` to fewer than `columns` visible characters, so it never wraps (a wrapped line can't
// be cleared). Escape sequences don't count.
function fitLine(line, columns) {
  const max = Math.max(0, columns - 1);
  let out = '';
  let visible = 0;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === '\x1b') {
      const m = /^\x1b\[[0-9;]*[A-Za-z]/.exec(line.slice(i));
      if (m) {
        out += m[0];
        i += m[0].length - 1;
        continue;
      }
    }
    if (visible === max) {
      return `${out}\x1b[0m`;
    }
    out += ch;
    visible += 1;
  }
  return out;
}

// Whether npm would show its spinner for this process, as far as the environment and the command
// line tell (npm's `progress` default, `--no-progress`, `--silent`, `--json`). `.npmrc` can still
// turn it off: the Fast-Path's answer and npm's display say so later.
function progressWanted(npmDir, argv) {
  if (
    !process.stderr ||
    !process.stderr.isTTY ||
    !process.stdout ||
    !process.stdout.isTTY ||
    process.env.TERM === 'dumb'
  ) {
    return false;
  }
  const env = (name) => process.env[`npm_config_${name}`];
  if (env('progress') === 'false' || env('loglevel') === 'silent' || env('json') === 'true') {
    return false;
  }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (
      arg === '--no-progress' ||
      arg === '--progress=false' ||
      arg === '--silent' ||
      arg === '-s' ||
      arg === '--json' ||
      arg === '--loglevel=silent' ||
      (arg === '--loglevel' && argv[i + 1] === 'silent')
    ) {
      return false;
    }
  }
  try {
    // npm's `progress` default reads CI the same way.
    if (require(require('node:path').join(npmDir, 'node_modules', 'ci-info')).isCI) {
      return false;
    }
  } catch {
    if (process.env.CI && process.env.CI !== 'false') {
      return false;
    }
  }
  return true;
}

// The display. `startedAt` is when the install started (`Date.now()`). Nothing draws before
// `configure({ show: true })`.
function createInstallProgress(startedAt) {
  const stream = process.stderr;
  const columns = () => (stream.columns >= 20 ? stream.columns : 80);
  let show = false;
  let color = false;
  let visible = false;
  let paused = false;
  let closed = false;
  // Ended steps `{ text, ms, note }`; the first `shown` are on screen.
  const steps = [];
  let shown = 0;
  // The running step `{ label, total, done, detail, since }`, or null.
  let live = null;
  let liveDrawn = false;
  let frame = 0;
  let mark = startedAt;
  let timer = null;
  let handedOff = false;
  // On npm's path, until npm loads its config: the color is unknown, so a display not on screen
  // yet stays off it.
  let waitingForNpm = false;

  const write = (text) => {
    try {
      stream.write(text);
    } catch {
      // The terminal is gone.
    }
  };
  const paint = (sgr, s) => (color ? `\x1b[${sgr}m${s}\x1b[39m` : s);
  const bold = (s) => (color ? `\x1b[1m${s}\x1b[22m` : s);
  const dim = (s) => (color ? `\x1b[2m${s}\x1b[22m` : s);
  const bar = (done, total) => {
    const halves = total > 0 ? Math.floor((done * PROGRESS_BAR_WIDTH * 2) / total) : 0;
    const full = Math.floor(halves / 2);
    const half = halves % 2 === 1 && full < PROGRESS_BAR_WIDTH;
    const rest = PROGRESS_BAR_WIDTH - full - (half ? 1 : 0);
    return paint(UI_SGR.P, '━'.repeat(full) + (half ? '╸' : '')) + dim('─'.repeat(rest));
  };
  const stepLine = (step) =>
    step.note
      ? `${paint(UI_SGR.yellow, '↳')} ${step.text}`
      : `${paint(UI_SGR.green, '✓')} ${step.text}  ${dim(stepDuration(step.ms))}`;
  const liveLine = () => {
    const spin = paint(UI_SGR.P, PROGRESS_FRAMES[frame]);
    const detail = live.detail ? ` ${dim(`· ${live.detail}`)}` : '';
    if (live.total > 0) {
      const done = Math.min(live.done, live.total);
      return `${spin} ${live.label.padEnd(PROGRESS_LABEL_WIDTH)}${bar(done, live.total)}  ${bold(`${formatCount(done)}/${formatCount(live.total)}`)}${detail}`;
    }
    const elapsed = Date.now() - live.since;
    const time = elapsed >= 1_000 ? ` ${dim(`· ${stepDuration(elapsed)}`)}` : '';
    return `${spin} ${live.label}${detail}${time}`;
  };
  // Prints the steps not on screen yet, then the live line, in one write.
  const draw = () => {
    if (closed || !show || !visible || paused) {
      return;
    }
    const cols = columns();
    let text = '\r\x1b[2K';
    for (; shown < steps.length; shown++) {
      text += `${fitLine(stepLine(steps[shown]), cols)}\n`;
    }
    liveDrawn = false;
    if (live) {
      text += fitLine(liveLine(), cols);
      liveDrawn = true;
    }
    write(text);
  };
  // Removes the whole display from the screen; the next draw prints it again.
  const erase = () => {
    if (shown === 0 && !liveDrawn) {
      return;
    }
    write(`\r\x1b[2K${'\x1b[1A\x1b[2K'.repeat(shown)}`);
    shown = 0;
    liveDrawn = false;
  };
  const tick = () => {
    if (closed || !show) {
      return;
    }
    if (!visible) {
      if (waitingForNpm || Date.now() - startedAt < PROGRESS_SHOW_AFTER_MS) {
        return;
      }
      visible = true;
    }
    frame = (frame + 1) % PROGRESS_FRAMES.length;
    draw();
  };
  const startTimer = () => {
    if (!timer && !closed) {
      timer = setInterval(tick, PROGRESS_FRAME_MS);
      timer.unref();
    }
  };
  const close = () => {
    if (closed) {
      return;
    }
    erase();
    closed = true;
    live = null;
    if (timer) {
      clearInterval(timer);
      timer = null;
    }
    if (globalThis[PROGRESS_KEY] === ui) {
      delete globalThis[PROGRESS_KEY];
    }
    process.removeListener('exit', close);
  };

  const ui = {
    get active() {
      return !closed && show;
    },
    configure(opts) {
      if (closed) {
        return;
      }
      if (opts.show === false) {
        close();
        return;
      }
      show = true;
      color = opts.color !== false && !process.env.NO_COLOR;
      startTimer();
    },
    // Hands the display to npm: it shows once npm's display loads and says how to color it.
    waitForNpm() {
      if (closed) {
        return;
      }
      waitingForNpm = true;
      show = true;
      startTimer();
    },
    // Starts a step; `total` 0 shows a spinner without a bar.
    start(label, { total = 0, detail = '' } = {}) {
      if (closed) {
        return;
      }
      live = { label, total, done: 0, detail, since: Date.now() };
      draw();
    },
    update({ done, total, detail } = {}) {
      if (!live) {
        return;
      }
      if (done !== undefined) live.done = done;
      if (total !== undefined) live.total = total;
      if (detail !== undefined) live.detail = detail;
    },
    // Ends the running step with `text`, which stays on screen until the display closes.
    done(text) {
      if (closed) {
        return;
      }
      const now = Date.now();
      steps.push({ text, ms: now - mark });
      mark = now;
      live = null;
      draw();
    },
    // A line without a time, such as why npm installs.
    note(text) {
      if (closed) {
        return;
      }
      steps.push({ text, note: true });
      draw();
    },
    // Drops the running step without a line for it.
    idle() {
      live = null;
      draw();
    },
    // Before `fast-path` runs: the arguments that let it draw below the steps on screen, or none.
    handOff() {
      if (closed || process.platform === 'win32') {
        return [];
      }
      if (shown < steps.length) {
        visible = true;
      }
      draw();
      if (liveDrawn) {
        write('\r\x1b[2K');
        liveDrawn = false;
      }
      const args = [
        '--progress-fd',
        '3',
        '--progress-since',
        String(startedAt),
        '--progress-columns',
        String(columns()),
      ];
      // An earlier run already showed reading the lockfile and checking the store.
      if (handedOff) {
        args.push('--progress-resumed');
      }
      handedOff = true;
      return args;
    },
    // After `fast-path` ran: keeps the steps it reported, of which it printed the first `printed`.
    adopt(report) {
      if (closed || !report || !Array.isArray(report.steps)) {
        return;
      }
      const valid = report.steps.filter((step) => step && typeof step.text === 'string');
      const printed = Math.min(Number(report.printed) || 0, valid.length);
      // `handOff` left every earlier step on screen, so the run printed right below them.
      if (shown === steps.length) {
        shown += printed;
      }
      for (const step of valid) {
        steps.push({ text: step.text, ms: Number(step.ms) || 0 });
      }
      if (printed > 0) {
        visible = true;
      }
      mark = Date.now();
      draw();
    },
    close,
    // npm's display (`Progress` in `lib/utils/display.js`) calls these in place of its own.
    load({ enabled } = {}) {
      if (!enabled) {
        close();
        return;
      }
      waitingForNpm = false;
      ui.configure({ show: true, color: npmStderrColor });
    },
    off() {
      erase();
      paused = true;
    },
    resume() {
      paused = false;
      draw();
    },
    write(fn) {
      if (closed || (shown === 0 && !liveDrawn)) {
        fn();
        return;
      }
      erase();
      fn();
      draw();
    },
  };
  globalThis[PROGRESS_KEY] = ui;
  process.on('exit', close);
  return ui;
}

// npm's `logColor`, which npm passes its display's `load` as `stderrColor` once it has loaded
// its config from argv, the environment and every npmrc. `preloadNpmDisplay` keeps it here.
let npmStderrColor = true;
// Set once the post-resolve Fast-Path Install (see `patchArboristReify`) installed the tree npm
// resolved: the install UI on npm's path then names the Fast-Path instead of the fallback.
let postResolveInstalled = false;

// The open display, if any.
function installProgress() {
  return globalThis[PROGRESS_KEY] || null;
}

// The texts of the four methods of npm's spinner (`class Progress` in `lib/utils/display.js`)
// that the hook routes through the progress display (ADR 0008, ADR 0009): npm 10.9.3-10.9.11
// first, then npm 11.13.0-11.21.3 and 12.0.0-12.2.3. `off` and `write` are the same in both.
// Display calls only these four, and each one leaves the spinner idle when `load` never ran.
const PROGRESS_METHOD_TEXTS = {
  load: [
    [
      '  load ({ enabled, unicode }) {',
      '    this.#enabled = enabled',
      '    this.#spinner = unicode ? Progress.dots : Progress.lines',
      '    // Dont render the spinner for short durations',
      '    this.#render(200)',
      '  }',
      '',
    ].join('\n'),
    [
      '  load ({ enabled, unicode }) {',
      '    this.#enabled = enabled',
      '    this.#spinner = unicode ? Progress.dots : Progress.lines',
      "    // Wait 200 ms so we don't render the spinner for short durations",
      '    this.#timeout = setTimeout(() => {',
      '      this.#timeout = null',
      '      this.#render()',
      '    }, 200)',
      '    // Make sure this timeout does not keep the process open',
      '    this.#timeout.unref()',
      '  }',
      '',
    ].join('\n'),
  ],
  off: [
    [
      '  off () {',
      '    if (!this.#enabled) {',
      '      return',
      '    }',
      '    clearTimeout(this.#timeout)',
      '    this.#timeout = null',
      '    clearInterval(this.#interval)',
      '    this.#interval = null',
      '    this.#frameIndex = 0',
      '    this.#lastUpdate = 0',
      '    this.#clearSpinner()',
      '  }',
      '',
    ].join('\n'),
  ],
  resume: [
    ['  resume () {', '    this.#render()', '  }', ''].join('\n'),
    ['  resume () {', '    this.#render(true)', '  }', ''].join('\n'),
  ],
  write: [
    [
      '  write (write) {',
      '    if (this.#spinning) {',
      '      this.#clearSpinner()',
      '    }',
      '    write()',
      '    if (this.#spinning) {',
      '      this.#render()',
      '    }',
      '  }',
      '',
    ].join('\n'),
  ],
};

// npm's `lib/utils/display.js` with each of the four spinner methods first handing the call to
// the open progress display, if any. The call goes on the method's first line, so every line
// keeps its number. `null` unless every method's text is one of `PROGRESS_METHOD_TEXTS`, exactly
// once, inside `class Progress`.
function patchNpmDisplaySource(source) {
  if (typeof source !== 'string') {
    return null;
  }
  const classStart = source.indexOf('\nclass Progress {\n');
  const classEnd = classStart === -1 ? -1 : source.indexOf('\n}\n', classStart);
  if (classStart === -1 || classEnd === -1 || source.indexOf('\nclass Progress {\n', classStart + 1) !== -1) {
    return null;
  }
  const edits = [];
  for (const [name, texts] of Object.entries(PROGRESS_METHOD_TEXTS)) {
    const found = texts.filter((text) => source.includes(`\n${text}`));
    if (found.length !== 1) {
      return null;
    }
    const text = `\n${found[0]}`;
    const at = source.indexOf(text);
    if (source.indexOf(text, at + 1) !== -1 || at < classStart || at > classEnd) {
      return null;
    }
    const header = text.slice(0, text.indexOf('\n', 1));
    edits.push({
      at,
      header,
      patched: `${header} const npmReflinkProgress = globalThis[Symbol.for('npm-reflink.progress')]; if (npmReflinkProgress) { return npmReflinkProgress.${name}(...arguments) }`,
    });
  }
  edits.sort((a, b) => b.at - a.at);
  let out = source;
  for (const edit of edits) {
    out = out.slice(0, edit.at) + edit.patched + out.slice(edit.at + edit.header.length);
  }
  return out;
}

// Puts the patched `display.js` in `require.cache` before npm loads it. Returns whether npm's
// display now draws through the open display; when it doesn't, the caller closes that display
// before npm loads, so the two never draw at once.
function preloadNpmDisplay(fs, path, npmDir) {
  const file = path.join(npmDir, 'lib', 'utils', 'display.js');
  if (require.cache[file]) {
    return Boolean(require.cache[file].npmReflinkProgress);
  }
  let patched = null;
  try {
    patched = patchNpmDisplaySource(fs.readFileSync(file, 'utf8'));
  } catch (err) {
    debugLog(`progress: cannot read display.js (${err && err.message})`);
    return false;
  }
  if (patched === null) {
    debugLog('progress: unsupported display.js');
    return false;
  }
  const Module = require('node:module');
  const mod = new Module(file, null);
  mod.filename = file;
  mod.paths = Module._nodeModulePaths(path.dirname(file));
  mod.npmReflinkProgress = true;
  require.cache[file] = mod;
  try {
    mod._compile(patched, file);
    mod.loaded = true;
    // `Display#load` gets npm's resolved stderr color and then loads the spinner.
    const Display = mod.exports;
    const load = typeof Display === 'function' && Display.prototype && Display.prototype.load;
    if (typeof load !== 'function') {
      throw new Error('display.js exports no Display#load');
    }
    Display.prototype.load = function npmReflinkDisplayLoad(opts, ...rest) {
      if (opts && typeof opts.stderrColor === 'boolean') {
        npmStderrColor = opts.stderrColor;
      }
      return load.call(this, opts, ...rest);
    };
  } catch (err) {
    delete require.cache[file];
    debugLog(`progress: display.js patch failed (${err && err.message})`);
    return false;
  }
  return true;
}

// On npm's path (a fallback, `npm update`, `NPM_REFLINK_FAST_PATH=0`): npm's display draws through
// the open display, whose steps follow what npm reports doing (`time` events): resolving the tree,
// adding packages, running scripts. `note` says why npm installs. Without a display npm can draw
// through, the display closes and npm shows its own spinner.
function followNpmProgress(fs, path, npmDir, note) {
  const ui = installProgress();
  if (!ui) {
    return;
  }
  if (!preloadNpmDisplay(fs, path, npmDir)) {
    ui.close();
    return;
  }
  ui.waitForNpm();
  if (note) {
    ui.note(note.charAt(0).toUpperCase() + note.slice(1));
  }
  const idle = () => ui.start('Installing with npm');
  idle();
  // `node_modules/a/node_modules/@s/b` -> `@s/b`.
  const packageName = (location) => {
    const at = location.lastIndexOf('node_modules/');
    return at === -1 ? location : location.slice(at + 'node_modules/'.length);
  };
  // `build-ideal-tree.js` times each node it resolves dependencies for as
  // `idealTree:<location>`, besides these steps of its own.
  const IDEAL_TREE_STEPS = new Set([
    'idealTree:init',
    'idealTree:userRequests',
    'idealTree:buildDeps',
    'idealTree:fixDepFlags',
    'idealTree:inflate',
    'idealTree:#root',
  ]);
  let resolving = false;
  let resolved = 0;
  let unpacking = false;
  let started = 0;
  let finished = 0;
  let ran = 0;
  process.on('time', (edge, name) => {
    if (typeof name !== 'string') {
      return;
    }
    if (edge === 'start') {
      if (name === 'idealTree') {
        resolving = true;
        ui.start('Resolving dependencies');
      } else if (resolving && name.startsWith('idealTree:') && !IDEAL_TREE_STEPS.has(name)) {
        resolved += 1;
        ui.update({
          detail: `${pluralCount(resolved, 'package')} · ${packageName(name.slice('idealTree:'.length))}`,
        });
      } else if (name === 'npm-ci:rm') {
        ui.start('Removing node_modules');
      } else if (name === 'reify:unpack') {
        unpacking = true;
        ui.start('Adding packages');
      } else if (unpacking && name.startsWith('reifyNode:')) {
        started += 1;
        ui.update({ total: started });
      } else if (name === 'reify:build') {
        ui.start('Building');
      } else if (/^build:run:[^:]+:/.test(name)) {
        // `build:run:<event>:<location>`
        const [, , event, ...rest] = name.split(':');
        if (process.env.npm_config_foreground_scripts === 'true') {
          // The script writes to the terminal itself.
          ui.close();
          return;
        }
        ran += 1;
        ui.start('Running scripts', { detail: `${packageName(rest.join(':'))} ${event}` });
      }
      return;
    }
    if (edge !== 'end') {
      return;
    }
    if (name === 'idealTree') {
      resolving = false;
      ui.done(resolved > 0 ? `Resolved ${pluralCount(resolved, 'package')}` : 'Resolved dependencies');
      idle();
    } else if (name === 'npm-ci:rm') {
      ui.done('Removed node_modules');
      idle();
    } else if (unpacking && name.startsWith('reifyNode:')) {
      finished += 1;
      ui.update({ done: finished, detail: packageName(name.slice('reifyNode:'.length)) });
    } else if (name === 'reify:unpack') {
      unpacking = false;
      if (finished > 0) {
        ui.done(`Added ${pluralCount(finished, 'package')}`);
      }
      idle();
    } else if (name === 'reify:build') {
      if (ran > 0) {
        ui.done(`Ran ${pluralCount(ran, 'script')}`);
      }
      idle();
    }
  });
}

// The prefetch's step on the open display: `total` packages to download and `gitTotal` Git
// dependencies to prepare. `tick(name)` counts a package, `tickGit()` a Git dependency, and
// `done()` ends the step.
function prefetchProgress(total, gitTotal = 0) {
  const ui = installProgress();
  if (!ui) {
    return { tick() {}, tickGit() {}, done() {} };
  }
  let fetched = 0;
  let prepared = 0;
  const gitDetail = () =>
    gitTotal > 0 ? `${prepared}/${gitTotal} Git ${gitTotal === 1 ? 'dependency' : 'dependencies'}` : '';
  ui.start(total + gitTotal > 0 ? 'Downloading' : 'Checking Git hosts', {
    total: total + gitTotal,
    detail: gitDetail(),
  });
  return {
    tick(name) {
      fetched += 1;
      ui.update({ done: fetched + prepared, detail: name || gitDetail() });
    },
    tickGit() {
      prepared += 1;
      ui.update({ done: fetched + prepared, detail: gitDetail() });
    },
    done() {
      const parts = [];
      if (total > 0) parts.push(`Downloaded ${pluralCount(fetched, 'package')}`);
      if (gitTotal > 0) {
        parts.push(`${total > 0 ? 'prepared' : 'Prepared'} ${prepared} Git ${prepared === 1 ? 'dependency' : 'dependencies'}`);
      }
      // Only Git hosts were asked which source they serve.
      if (parts.length === 0) {
        ui.idle();
        return;
      }
      ui.done(parts.join(', '));
    },
  };
}

// Whether to show the install UI, and how. `null` keeps npm's own summary line. `color` is npm's
// `color` config: the UI is colored only on a TTY, and never under `NO_COLOR`.
function installUiMode({ silent, color }) {
  if (!process.stdout || !process.stdout.isTTY) {
    return null;
  }
  const noColor = Boolean(process.env.NO_COLOR);
  return { minimal: Boolean(silent), color: Boolean(color) && !noColor };
}

// What the UI lists from the lockfile: `deps`, the packages the project depends on directly that
// this install put in `node_modules`, as `[name, version]` sorted by name; and `total`, the
// number of packages the lockfile installs (links excluded).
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
    // Omitted (`--omit=dev`) or trashed optional dependencies weren't installed.
    if (!fs.existsSync(path.join(where, 'node_modules', name))) {
      continue;
    }
    out.push([name, entry.version]);
  }
  return { deps: out, total };
}

// The UI's lines. `added` is 0 when the tree was already up to date (`noop`); `total` is then the
// number of packages checked. `via` names who installed (`fast path`, or `npm` when npm reified);
// `note` says why npm did. `sources` are the counts after the summary (`3 from store`, ...), the
// first of which the header repeats. `deps` lists `[name, version, sign]` (`+` added, `~`
// changed, `-` removed).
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
  // What changed, biggest news first: `[count, verb]`.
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
    for (const { id, message } of deprecations) {
      lines.push(`${paint(UI_SGR.yellow, 'warn:')} deprecated ${id}: ${message}`);
    }
  }
  return lines;
}

// Why npm installs instead of the Fast-Path, as the UI says it. `fallback` is what `fallBackToNpm`
// logs: `status=<status> reason=<reason>` from the binary, or the hook's own `<code>: <detail>`.
// Unknown reasons (an ineligible config, say) are shown as they are.
const FALLBACK_REASONS = {
  'existing-tree': 'node_modules exists and needs changes',
  'cache-miss': "packages are missing from the store and npm's cache",
  'root-preinstall': 'the project has a preinstall script',
  'root-lifecycle-script': "the project's install scripts need npm",
  'lifecycle-api-unavailable': "this npm can't run dependency scripts for npm-reflink",
  'no-rollback-identity': "dependency scripts can't be rolled back on this platform",
  'unsafe-commit': "node_modules can't be replaced atomically here",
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
  // `IneligibleReason::MissingLockfile`, which names the whole path.
  const noLockfile = /^missing lockfile at /.test(reason) ? 'no package-lock.json yet' : null;
  return `fell back to npm: ${known || noLockfile || reason}`;
}

// `log.warn('deprecated', '<id>: <message>')`, the way npm's reify reports a deprecated package.
function parseDeprecation(args) {
  const text = args.map(String).join(' ');
  const at = text.indexOf(': ');
  return at === -1 ? { id: text, message: '' } : { id: text.slice(0, at), message: text.slice(at + 2) };
}

// What npm's reify did, for the UI, counted the way npm's `reify-output.js` counts it; `deps` are
// the project's direct dependencies it added (`+`) or changed (`~`).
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

// The install UI on npm's path (a fallback, `npm update`, `NPM_REFLINK_FAST_PATH=0`), on a TTY.
// npm still reifies and prints its audit, funding, and script lines; npm-reflink wraps npm's
// `lib/utils/reify-output.js` (`reifyOutput(npm, arb, extras)` on npm 10 to 12) to print the UI
// in place of its `added N packages` line, and holds npm's `deprecated` warnings back for the UI
// to list (or prints them as npm would, when the UI isn't shown). `stats` are the Extract Hook's
// counts; `note` says why npm installs.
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
  // npm sets `npm_config_*` for its non-default config when it loads, before it reifies.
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
  // npm failed before its summary: its warnings still print.
  process.once('exit', () => {
    if (holding && held.length > 0) {
      holding = false;
      const clean = npmTextCleaner(npmDir);
      writeDeprecations(
        held.map(parseDeprecation).map(({ id, message }) => ({ id: clean(id), message: clean(message) })),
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
    // The summary takes the progress display's place.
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

// The indent and newline npm infers from JSON text: `json-parse-even-better-errors` matches these
// two patterns after stripping a BOM, and `Shrinkwrap#toString` falls back to `indent || 2` and
// `newline || '\n'`. The Rust side detects the same way (`npm_reflink_core::json_format`). Only
// for a result without `hiddenLockfileFormat`: detecting from a rendered file can't recover an
// indent that itself holds a line break.
function jsonFormatOf(text) {
  const txt = text.replace(/^\uFEFF/, '');
  const match = txt.match(/^(?:\{\}|\[\])((?:\r?\n)+)?$/) ||
    txt.match(/^\s*[{[]((?:\r?\n)+)([\s\t]*)/) || [null, '', ''];
  const newline = match[1] === undefined ? '\n' : match[1];
  const indent = match[2] === undefined ? '  ' : match[2];
  return { indent: indent || 2, newline: newline || '\n' };
}

// Renders `value` the way `Shrinkwrap#toString` does with `format`. `JSON.stringify` keeps the key
// order the file was read with.
function stringifyLikeShrinkwrap(value, format) {
  return `${JSON.stringify(value, null, format.indent)}\n`.replace(/\n/g, format.newline);
}

// `format` is the `{ indent, newline }` the Fast-Path rendered the Hidden Lockfile with.
function pruneTrashedOptionalDeps(fs, path, where, trashedLocations, trashedBins, format) {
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
// Returns whether the publication was rolled back.
function rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, command) {
  if (publishedTrees.length === 0) {
    return false;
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

// Links one `rebuild.js` pass's bin phase (`#build`'s `#linkAllBins`, after the pass's
// `preinstall` scripts and, for links, `prepare`, before its `install`). Each link is the one
// npm's `bin-links` claims there, first claimant first. A link already in place, one whose
// target file is still missing, and one whose package a failed optional script removed are
// skipped, as `bin-links` and `#createBinLinks` skip them. The rest are re-pointed by
// `npm-reflink relink-bins`, which replaces each atomically and fixes its target as the
// Fast-Path does. Throws when that fails, as npm's install fails when `bin-links` does.
function linkBinPhase(fs, path, spawnSync, bin, where, links, trashedLocations) {
  const pending = links.filter((link) => {
    if (
      trashedLocations.has(link.nodePath) ||
      (link.storeTarget && trashedLocations.has(link.storeTarget))
    ) {
      return false;
    }
    const pkgRoot = link.workspaceTarget || link.storeTarget || link.nodePath;
    try {
      fs.lstatSync(path.resolve(where, pkgRoot, link.targetRelInPkg));
    } catch {
      return false;
    }
    try {
      return fs.readlinkSync(path.resolve(where, link.linkRelPath)) !== link.symlinkTarget;
    } catch {
      return true;
    }
  });
  if (pending.length === 0) {
    return;
  }
  const res = spawnSync(bin, ['relink-bins', '--cwd', where], {
    encoding: 'utf8',
    input: JSON.stringify(pending),
    stdio: ['pipe', 'pipe', 'pipe'],
    timeout: 120_000,
    windowsHide: true,
  });
  if (res.error || res.status !== 0) {
    throw new Error(
      `npm-reflink relink-bins failed (${(res.error && res.error.message) || `status ${res.status}`}): ${(res.stderr || '').trim()}`,
    );
  }
  debugLog(`bin phase: re-pointed ${(res.stdout || '').trim()} of ${pending.length} .bin link(s)`);
}

// Signals that end an install, with the exit status a shell reports for each (128 + number).
const INTERRUPT_SIGNALS = { SIGINT: 130, SIGTERM: 143, SIGHUP: 129 };

// Rolls the published trees back if the install is interrupted while dependency scripts run,
// as npm's reify does, so the next install runs those scripts again instead of trusting a tree
// whose builds never finished. With dependency scripts on pipes (npm's default), nothing else
// listens for SIGINT, so without this Node dies on Ctrl-C and leaves a fresh Hidden Lockfile.
// Returns `disarm`, which the caller calls once the scripts are done or failed.
function armInterruptRollback(rollback, report = () => {}) {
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
      debugLog(`interrupted by ${signal}: rolling back the published tree`);
      report(rollback());
      // Die by the same signal, as npm does after its rollback. With `foreground-scripts`,
      // run-script also listens: it forwards the signal to the script and re-raises it once the
      // script exits, so leave the exit to it.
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

// The bin targets pacote's `util/is-package-bin.js` matches tarball paths against: the values of
// the manifest's `bin`, a string `bin` keyed by the package name.
function packageBinTargets(manifest) {
  if (!manifest || !manifest.bin) {
    return [];
  }
  const bin =
    typeof manifest.bin === 'string' ? { [manifest.name]: manifest.bin } : manifest.bin;
  return Object.values(bin).filter((target) => typeof target === 'string');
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

// The SHA-1 digest of an SRI string whose only algorithm is `sha1` (a lockfile entry from npm 5 or
// older), as `Sha1Digest::parse_sri_only` reads one. Returns `null` for anything else.
function sha1OnlyIntegrity(integrity) {
  if (typeof integrity !== 'string') {
    return null;
  }
  const tokens = integrity
    .trim()
    .split(/\s+/)
    .filter(Boolean)
    .map((token) => token.split('?')[0]);
  const digests = new Set(tokens);
  if (tokens.length === 0 || digests.size !== 1) {
    return null;
  }
  const [digest] = digests;
  return /^sha1-[A-Za-z0-9+/]{27}=$/.test(digest) ? digest : null;
}

// Whether `node` is a dependency whose install scripts Arborist's `rebuild` may run, so the build
// cache may plan it (`planExtractHookBuild`).
function mayRunBuildScripts(node) {
  if (
    !node ||
    node.isLink ||
    node.isProjectRoot ||
    node.isRoot ||
    node.isWorkspace ||
    node.inBundle ||
    node.patched ||
    typeof node.path !== 'string' ||
    typeof node.location !== 'string'
  ) {
    return false;
  }
  const scripts = node.package && node.package.scripts;
  return Boolean(
    node.hasInstallScript || (scripts && BUILD_SCRIPT_EVENTS.some((event) => scripts[event])),
  );
}

// The C library a native build on Linux links against, as npm's `npm-install-checks` detects
// it; `null` elsewhere. Read once, and only when a Git dependency needs a key.
function linuxLibc() {
  if (process.platform !== 'linux') {
    return null;
  }
  try {
    const report = process.report;
    const excludeNetwork = report.excludeNetwork;
    report.excludeNetwork = true;
    const header = report.getReport().header;
    report.excludeNetwork = excludeNetwork;
    return header.glibcVersionRuntime ? `glibc ${header.glibcVersionRuntime}` : 'musl';
  } catch {
    return 'unknown';
  }
}

// The parts of a Git memo or build cache key that come from this process rather than the package.
let toolchainInputs = null;
function keyToolchain(npmVersion, env = process.env) {
  if (!toolchainInputs) {
    toolchainInputs = {
      npmVersion,
      nodeVersion: process.versions.node,
      nodeAbi: process.versions.modules,
      platform: process.platform,
      arch: process.arch,
      libc: linuxLibc(),
    };
  }
  // Read on every call: npm sets `NODE_ENV` while it flattens its config (`omit=dev`).
  const nodeEnv = typeof env.NODE_ENV === 'string' ? env.NODE_ENV : null;
  return { ...toolchainInputs, nodeEnv };
}

// Wraps `@npmcli/git`'s `clone` as pacote's `GitFetcher` calls it, adding the npa spec of every
// clone to `clonedSpecs`. That tells a hosted Git dependency's clone fallback apart from the
// host's tarball, which can hold different files. Returns whether the wrapper is in place.
function trackGitClones(path, pacotePath, clonedSpecs) {
  try {
    const git = require(require.resolve('@npmcli/git', { paths: [path.dirname(pacotePath)] }));
    if (!git || typeof git.clone !== 'function') {
      return false;
    }
    const original = git.clone;
    const wrapped = function npmReflinkGitClone(repo, ref, target, opts) {
      if (opts && typeof opts.spec === 'object' && opts.spec !== null) {
        clonedSpecs.add(opts.spec);
      }
      return original.apply(this, arguments);
    };
    git.clone = wrapped;
    return git.clone === wrapped;
  } catch (err) {
    debugLog(`git clone tracking unavailable: ${err && err.message}`);
    return false;
  }
}

// Wraps `Config.prototype.load` of npm's own `@npmcli/config` to keep the `Config` npm loads, so
// a Git dependency's key can hold the configuration npm resolved rather than a reparse of its
// npmrc files. The hook runs before npm requires the module, so npm builds its `Config` from the
// class patched here. Returns `{ config, parseField, envReplace }` with `config` set once npm calls
// `load()`, or `null` when the module or its parser is not where npm 10 to 12 keep them.
function captureNpmConfig(path, npmDir) {
  try {
    const main = require.resolve('@npmcli/config', { paths: [npmDir] });
    const Config = require(main);
    const parseField = require(path.join(path.dirname(main), 'parse-field.js'));
    const envReplace = require(path.join(path.dirname(main), 'env-replace.js'));
    if (
      typeof Config !== 'function' ||
      typeof Config.prototype.load !== 'function' ||
      typeof parseField !== 'function' ||
      typeof envReplace !== 'function'
    ) {
      return null;
    }
    const captured = { config: null, parseField, envReplace };
    const original = Config.prototype.load;
    Config.prototype.load = function npmReflinkConfigLoad(...args) {
      if (!captured.config) {
        captured.config = this;
      }
      return original.apply(this, args);
    };
    return captured;
  } catch (err) {
    debugLog(`npm config capture unavailable: ${err && err.message}`);
    return null;
  }
}

// Encodes a resolved config value as JSON that tells apart every value npm can hold, so a
// Git dependency's key changes whenever the value does. `JSON.stringify` alone would drop an
// own key set to `undefined` (which masks the same key in a lower layer, as a user
// `@scope:registry=undefined` masks a global one), print `NaN` as `null`, and print a `Date` as
// a string. Each value becomes `[type, payload]`; objects list every own key, sorted.
//
// npm 10 to 12 hold these types in a config layer: `parse-field.js` produces strings, booleans,
// numbers, `null`, `undefined`, `Date` (for `before`, invalid when unparsable), and arrays of
// them, and passes through what `ini` produced (strings, booleans, `null`, arrays, and plain or
// null-prototype section objects); the defaults are strings, booleans, numbers, `null`, and
// arrays. Each is encoded by value. Anything else (a class instance, Map, Set, Buffer, RegExp,
// function, symbol, bigint, or a cycle) throws, and the caller then builds no key at all.
function encodeConfigValue(value, depth = 0) {
  if (depth > 64) {
    throw new Error('config value nested too deeply');
  }
  if (value === undefined) {
    return ['undefined'];
  }
  if (value === null) {
    return ['null'];
  }
  switch (typeof value) {
    case 'boolean':
      return ['boolean', value];
    case 'string':
      return ['string', value];
    case 'number':
      return ['number', Object.is(value, -0) ? '-0' : String(value)];
    case 'object':
      break;
    default:
      throw new Error(`cannot encode a ${typeof value} config value`);
  }
  const proto = Object.getPrototypeOf(value);
  if (proto === Date.prototype) {
    // `getTime()` is NaN for an invalid Date, and "NaN" is no valid Date's time.
    return ['date', String(Date.prototype.getTime.call(value))];
  }
  if (proto === Array.prototype && Array.isArray(value)) {
    return ['array', Array.from(value, (item) => encodeConfigValue(item, depth + 1))];
  }
  if (proto === Object.prototype || proto === null) {
    return ['object', encodeConfigLayer(value, depth + 1)];
  }
  throw new Error(`cannot encode a ${Object.prototype.toString.call(value)} config value`);
}

// Every own string key of `layer` (enumerable or not) with its encoded value, as a
// null-prototype object, so a key such as `__proto__` stays an ordinary key.
function encodeConfigLayer(layer, depth = 0) {
  const out = Object.create(null);
  for (const key of Object.getOwnPropertyNames(layer || {}).sort()) {
    out[key] = encodeConfigValue(layer[key], depth);
  }
  return out;
}

// The rule pacote's `GitFetcher` uses to fall back from a hosted tarball to a clone, read from
// npm's own pacote: an `Http*` error class through pacote 21 (npm 10 and 11), any HTTP status of
// 400 or more or a `TAR_*` error from pacote 22 (npm 12). `null` when neither rule is there.
function gitTarballFallbackRule(fs, path, pacotePath) {
  let source;
  try {
    source = fs.readFileSync(path.join(path.dirname(pacotePath), 'git.js'), 'utf8');
  } catch {
    return null;
  }
  if (
    source.includes("typeof er.statusCode === 'number' && er.statusCode >= 400") &&
    source.includes('/^TAR_/.test(er.code)')
  ) {
    return (er) =>
      Boolean(er) &&
      ((typeof er.statusCode === 'number' && er.statusCode >= 400) || /^TAR_/.test(er.code));
  }
  if (source.includes('er.constructor.name.match(/^Http/)')) {
    return (er) =>
      Boolean(er && er.constructor) && /^Http/.test(String(er.constructor.name));
  }
  return null;
}

// The configuration of the `npm install` pacote runs in a Git dependency's clone to prepare it,
// built from the `Config` npm loaded (`captured`: `{ config, parseField, envReplace }`) and with
// npm's own parser. That child npm reads the same npm (so the same defaults and builtin npmrc),
// the same global and user npmrc files, npm's environment `baseEnv` (where npm exported its
// resolved config as `npm_config_*`), and pacote's arguments. Its project npmrc is the clone's, so
// npm's project layer is left out. Each file layer is decoded again under the child's
// environment, as the child will. `rawEnv` holds the `npm_config_*` variables verbatim: the child
// passes them on to the dependency's `prepare` script, which can read them, including empty values
// npm skips. Values are encoded with `encodeConfigValue`. `null` when npm's config was not captured
// or not loaded, or a value can't be encoded: the dependency is then not cached.
function gitChildConfig(captured, fetcher, baseEnv) {
  const config = captured && captured.config;
  if (!config || !config.loaded || !(config.data instanceof Map)) {
    return null;
  }
  try {
    const { parseField, envReplace } = captured;
    const skipped = (baseEnv._PACOTE_NO_PREPARE_ || '').split('\n').filter(Boolean);
    const env = {
      ...baseEnv,
      _PACOTE_NO_PREPARE_: skipped.concat(fetcher.resolved).join('\n'),
    };
    const opts = { platform: config.platform, types: config.types, home: config.home, env };
    const resolve = (raw) => {
      // As `Config#loadObject` does: a later key that resolves to the same name wins.
      const out = Object.create(null);
      for (const [key, value] of Object.entries(raw || {})) {
        const k = envReplace(key, env);
        out[k] = parseField(value, k, opts);
      }
      return out;
    };
    const fileLayer = (where) => {
      const layer = config.data.get(where);
      if (!layer) {
        throw new Error(`no ${where} config layer`);
      }
      return resolve(layer.loadError ? null : layer.raw);
    };
    // `Config#loadEnv`, the same in npm 10 to 12.
    const fromEnv = Object.create(null);
    const rawEnv = Object.create(null);
    for (const [envKey, envVal] of Object.entries(env)) {
      if (!/^npm_config_/i.test(envKey)) {
        continue;
      }
      rawEnv[envKey] = String(envVal);
      if (envVal === '') {
        continue;
      }
      let key = envKey.slice('npm_config_'.length);
      if (!key.startsWith('//')) {
        key = key.replace(/(?!^)_/g, '-').toLowerCase();
      }
      fromEnv[key] = envVal;
    }
    const defaults = config.data.get('default');
    if (!defaults || !defaults.data) {
      return null;
    }
    return {
      default: encodeConfigLayer(defaults.data),
      builtin: encodeConfigLayer(fileLayer('builtin')),
      global: encodeConfigLayer(fileLayer('global')),
      user: encodeConfigLayer(fileLayer('user')),
      env: encodeConfigLayer(resolve(fromEnv)),
      rawEnv,
      cli: [].concat(fetcher.npmInstallCmd).concat(fetcher.npmCliConfig).map(String),
    };
  } catch (err) {
    debugLog(`npm config unreadable: ${err && err.message}`);
    return null;
  }
}

// Whether pacote would try the host's tarball before cloning, as `GitFetcher#clone` decides:
// a hosted repository whose `resolved` is the canonical URL pinned to the commit.
function hostedTarballEligible(pacote, fetcher) {
  const h = fetcher.spec && fetcher.spec.hosted;
  return Boolean(
    h &&
      typeof pacote.GitFetcher.repoUrl === 'function' &&
      fetcher.resolved === pacote.GitFetcher.repoUrl(h, { noCommittish: false }) &&
      h.tarball,
  );
}

// Asks the host for the tarball the way `GitFetcher#clone` does, to learn which source pacote
// would prepare from now: `tarball` when it downloads and unpacks, `clone` when it fails in a
// way pacote falls back from (`fallsBack`, see `gitTarballFallbackRule`), and `null` for any
// other error, which npm then reports itself.
async function probeHostedTarball({ fs, path, pacote, fallsBack }, fetcher, tarballUrl) {
  const os = require('node:os');
  let tmp = null;
  try {
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-git-probe-'));
    const nameat = fetcher.spec.name ? `${fetcher.spec.name}@` : '';
    await new pacote.RemoteFetcher(tarballUrl, {
      ...fetcher.opts,
      allowGitIgnore: true,
      pkgid: `git:${nameat}${fetcher.resolved}`,
      resolved: fetcher.resolved,
      integrity: null,
    }).extract(tmp);
    return 'tarball';
  } catch (er) {
    const source = tmp && fallsBack(er) ? 'clone' : null;
    debugLog(`git probe ${source ? 'fell back' : 'failed'}: ${er && (er.code || er.message)}`);
    return source;
  } finally {
    if (tmp) {
      try {
        fs.rmSync(tmp, { recursive: true, force: true });
      } catch {
        // Best-effort cleanup.
      }
    }
  }
}

// What a Git dependency's key needs to know about the fetcher pacote builds for it, the same for
// the Extract Hook and the Fast-Path: whether it is pinned to a full commit, whether pacote
// prepares it (not when it is already being prepared further up the chain), and, for a hosted
// repository, the tarball URL pacote tries first. `sourceUnknown` when the source of a hosted
// result can't be told: without the clone wrapper or pacote's fallback rule.
function gitFetchFacts(pacote, fetcher, baseEnv, canTellSource) {
  const sha = fetcher && fetcher.spec && fetcher.spec.gitCommittish;
  const pinned =
    fetcher instanceof pacote.GitFetcher &&
    typeof sha === 'string' &&
    /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(sha) &&
    fetcher.resolvedSha === sha;
  // pacote skips `prepare` for a Git dependency already being prepared further up the chain of
  // nested installs. That result is not what the key describes, so leave it to npm.
  const prepareSkipped = (baseEnv._PACOTE_NO_PREPARE_ || '')
    .split('\n')
    .includes(fetcher && fetcher.resolved);
  const hosted = pinned && hostedTarballEligible(pacote, fetcher);
  const tarballUrl = hosted ? fetcher.spec.hosted.tarball({ noCommittish: false }) : null;
  const sourceUnknown = hosted && (!canTellSource || typeof tarballUrl !== 'string');
  return { cacheable: pinned && !prepareSkipped && !sourceUnknown, hosted, tarballUrl };
}

// Loads npm's configuration before npm itself starts, with npm's own `@npmcli/config` built the
// way `lib/npm.js` builds it (`new Npm()` and `Npm#load`), so it holds what npm's `Config` will.
// `Config#load` ends with `setEnvs`, which exports npm's config into `env`; it gets a copy of
// `process.env` here, so this process's environment is left for npm's own load. The two variables
// npm sets after loading its config and before Arborist extracts anything or a script runs are
// added to the copy: `COLOR` (`Npm#load`) and `npm_command` (`Npm#exec`). Returns the loaded config
// with npm's parser (`captured`: `{ config, parseField, envReplace }`), that environment (`env`),
// and `npm.flatOptions` (`flat`). Throws when any of it isn't where npm 10 to 12 keep it.
async function loadNpmConfig({ path, npmDir, npmVersion, command }) {
  const configMain = require.resolve('@npmcli/config', { paths: [npmDir] });
  const Config = require(configMain);
  const defs = require(require.resolve('@npmcli/config/lib/definitions', { paths: [npmDir] }));
  const libDir = path.dirname(configMain);
  const parseField = require(path.join(libDir, 'parse-field.js'));
  const envReplace = require(path.join(libDir, 'env-replace.js'));
  if (
    typeof Config !== 'function' ||
    !defs ||
    typeof defs.flatten !== 'function' ||
    typeof parseField !== 'function' ||
    typeof envReplace !== 'function'
  ) {
    throw new Error('unsupported npm config API');
  }
  const env = { ...process.env };
  // npm 10's `Config` takes neither `nerfDarts` nor `warn`, and ignores them.
  const config = new Config({
    npmPath: npmDir,
    definitions: defs.definitions,
    flatten: defs.flatten,
    nerfDarts: defs.nerfDarts,
    shorthands: defs.shorthands,
    argv: [...process.argv],
    excludeNpmCwd: false,
    warn: false,
    env,
  });
  await config.load();
  // `Npm#load` then gives a `scope` without its `@` one, in the layer that set it.
  const scope = config.get('scope');
  if (scope && !/^@/.test(scope)) {
    config.set('scope', `@${scope}`, config.find('scope'));
  }
  // Flattening writes two variables straight into `process.env`: `npm_config_user_agent`, and
  // `NODE_ENV=production` under `omit=dev`. npm's own load sets them again later, so they go into
  // the copy, and `process.env` is put back as it was for npm's `Config#loadEnv`.
  const written = ['npm_config_user_agent', 'NODE_ENV'];
  const before = written.map((name) => [name, Object.hasOwn(process.env, name), process.env[name]]);
  let flatConfig;
  try {
    flatConfig = config.flat;
  } finally {
    for (const [name, had, value] of before) {
      if (process.env[name] !== value || Object.hasOwn(process.env, name) !== had) {
        env[name] = process.env[name];
      }
      if (had) {
        process.env[name] = value;
      } else {
        delete process.env[name];
      }
    }
  }
  // `Npm#flatOptions`.
  const flat = { ...flatConfig, nodeVersion: process.version, npmVersion, npmCommand: command };
  env.COLOR = flat.color ? '1' : '0';
  env.npm_command = command;
  return { captured: { config, parseField, envReplace }, env, flat };
}

// Loads npm's configuration (see `loadNpmConfig`) and pacote for the Fast-Path's Git keys and
// prefetch, so the keys are the ones the Extract Hook builds from the `Config` npm loads, and a
// prefetch fetches with the options Arborist would pass to pacote. Returns what a key needs: the
// loaded config with npm's parser (`captured`), its environment (`env`), `npm.flatOptions`
// (`flat`), the options Arborist passes to `pacote.extract` (`opts`: `npm.flatOptions` and
// Arborist's defaults), and npm's pacote. Throws when any of it isn't where npm 10 to 12 keep it.
async function loadNpmContext({ fs, path, npmDir, npmVersion, command }) {
  // Ensure the Packument Index wrappers are in `require.cache` before `pacote` binds
  // `npm-pick-manifest` and `npm-registry-fetch`, in case this run falls back to Arborist.
  installPackumentIndexHook(fs, path, npmDir);
  installResolutionWrappers(path, npmDir);
  const pacotePath = require.resolve('pacote', { paths: [npmDir] });
  const pacote = require(pacotePath);
  const getFetcher = require(path.join(path.dirname(pacotePath), 'fetcher.js')).get;
  if (
    typeof getFetcher !== 'function' ||
    typeof pacote.GitFetcher !== 'function' ||
    typeof pacote.RemoteFetcher !== 'function'
  ) {
    throw new Error('unsupported npm config or pacote API');
  }
  const { captured, env, flat } = await loadNpmConfig({ path, npmDir, npmVersion, command });
  // `Arborist`'s constructor: the options `#extractOrLink` spreads into `pacote.extract`.
  const opts = {
    nodeVersion: process.version,
    ...flat,
    cache: flat.cache || path.join(require('node:os').homedir(), '.npm/_cacache'),
  };
  let clonesTrackable = false;
  try {
    const git = require(require.resolve('@npmcli/git', { paths: [path.dirname(pacotePath)] }));
    clonesTrackable = Boolean(git) && typeof git.clone === 'function';
  } catch {
    // The Extract Hook can't tell a clone from the host's tarball either.
  }
  const fallsBack = gitTarballFallbackRule(fs, path, pacotePath);
  let preparing = null;
  return {
    command,
    npmDir,
    captured,
    env,
    flat,
    opts,
    pacote,
    getFetcher,
    fallsBack,
    canTellSource: clonesTrackable && Boolean(fallsBack),
    // What `prepareGitDependency` needs beyond the fetcher, loaded on first use: npm's Arborist
    // class and the clone wrapper's record. Throws when either isn't available.
    gitPreparation() {
      if (!preparing) {
        const Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
        if (typeof Arborist !== 'function') {
          throw new Error('unsupported Arborist API');
        }
        const clonedSpecs = new Set();
        if (!trackGitClones(path, pacotePath, clonedSpecs)) {
          throw new Error('Git clones can not be tracked');
        }
        preparing = { getFetcher, Arborist, clonedSpecs };
      }
      return preparing;
    },
  };
}

// The identity (`<dev>:<ino>`) of the directory at `dir`, or `null` when it isn't one. The worker
// reports identities in the same form (`staged_message` in `worker.rs`).
function dirIdentity(fs, dir) {
  try {
    const st = fs.lstatSync(dir, { bigint: true });
    return st.isDirectory() ? `${st.dev}:${st.ino}` : null;
  } catch {
    return null;
  }
}

function pathExists(fs, p) {
  try {
    fs.lstatSync(p);
    return true;
  } catch {
    return false;
  }
}

// Puts the package folder `dest` of a `build-extract` the worker died during back into a state
// npm can run scripts in, and says whether this request's restore took effect. The worker stages
// in `<dest>.npm-reflink-tmp-<pid>-b<id>` (`build_cache::build_staging_path`). Before it renames
// anything, it reports `claim`: the identities of `dest` and of that staging directory. Then it
// moves `dest/node_modules` into staging and swaps staging into place; the swap is the commit
// point. A rename keeps a directory's identity, so only a `dest` with the staging identity is
// this request's built folder. The project lock is released before restores start, so another
// install can publish its own tree at `dest` meanwhile; recovery never claims that tree, and
// removes only paths whose name and identity prove they are this request's.
// - No claim: the worker died before renaming anything. Delete staging and report a miss.
// - `dest` has the claim's `dest` identity: no swap. Move the nested `node_modules` back from
//   staging if it was moved, delete staging, and report a miss, so npm runs the scripts.
// - `dest` has the claim's `staging` identity: the swap committed. Delete the folder it
//   displaced and report a hit.
// - `dest` is missing, staging still has its identity, and an `.npm-reflink-old-<pid>-` sibling
//   has the claim's `dest` identity: the three-step swap fallback died between its two renames.
//   Move staging into place and report a hit.
// - Anything else: another install replaced `dest`. Leave `dest` alone, delete what this request
//   left beside it, and report a miss. npm then runs the scripts on whatever is at `dest`, as it
//   does whenever another install publishes while this one is running scripts.
// Returns the response to resolve the request with: `{ ok, hit: true }` or `null`.
function recoverBuildExtract(fs, path, dest, claim, pid, id) {
  const base = path.basename(dest);
  const parent = path.dirname(dest);
  const staging = path.join(parent, `${base}.npm-reflink-tmp-${pid}-b${id}`);
  const remove = (dir) => {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch {
      // Best-effort cleanup.
    }
  };
  try {
    if (!claim || typeof claim.dest !== 'string' || typeof claim.staging !== 'string') {
      remove(staging);
      debugLog(`build restore interrupted before it moved anything; ${dest} untouched`);
      return null;
    }
    // The folders this request's swap displaced: its worker's asides of `dest` that are the
    // folder the restore started from.
    const displaced = [];
    try {
      const aside = `${base}.npm-reflink-old-${pid}-`;
      for (const name of fs.readdirSync(parent)) {
        const p = path.join(parent, name);
        if (name.startsWith(aside) && dirIdentity(fs, p) === claim.dest) {
          displaced.push(p);
        }
      }
    } catch {
      // No parent directory: nothing of this request is left beside `dest`.
    }
    const now = dirIdentity(fs, dest);
    const stagingNow = dirIdentity(fs, staging);
    if (now === claim.dest) {
      if (stagingNow === claim.staging) {
        const nested = path.join(dest, 'node_modules');
        const stagedNested = path.join(staging, 'node_modules');
        if (!pathExists(fs, nested) && dirIdentity(fs, stagedNested)) {
          fs.renameSync(stagedNested, nested);
        }
        remove(staging);
      }
      debugLog(`build restore interrupted before the swap; recovered ${dest}`);
      return null;
    }
    if (now === claim.staging) {
      if (stagingNow === claim.dest) {
        remove(staging);
      }
      displaced.forEach(remove);
      debugLog(`build restore interrupted after the swap; kept ${dest}`);
      return { ok: true, hit: true };
    }
    if (!pathExists(fs, dest) && stagingNow === claim.staging && displaced.length > 0) {
      fs.renameSync(staging, dest);
      displaced.forEach(remove);
      debugLog(`build restore interrupted mid-swap; completed ${dest}`);
      return { ok: true, hit: true };
    }
    if (stagingNow === claim.staging || stagingNow === claim.dest) {
      remove(staging);
    }
    displaced.forEach(remove);
    debugLog(`build restore interrupted; another install replaced ${dest}, so npm runs its scripts`);
  } catch (err) {
    debugLog(`build restore recovery failed for ${dest}: ${err && err.message}`);
  }
  return null;
}

// Talks to one lazily spawned `npm-reflink worker` over NDJSON. Every failure (spawn error, crash,
// timeout, closed pipe) marks the client dead and resolves pending and future requests with
// `null`, so callers fall back to npm's own `pacote.extract`. The child keeps npm alive only while
// a caller awaits it: while a foreground request is pending, or a background one inside `hold()`.
// It is killed when npm exits unless only background requests are pending.
function createWorkerClient({ spawn, fs, path, bin, cacheDir }) {
  const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_WORKER_TIMEOUT_MS || '', 10);
  const timeoutMs = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 60_000;
  const pending = new Map();
  let child = null;
  let exited = false;
  // Set once the worker exited and its stdout closed, so no line it wrote is still unread.
  let closed = false;
  let nextId = 1;
  let buffered = '';
  let hasDeferredWork = false;
  // How many pending requests are foreground (`!entry.local.background`), kept in sync with
  // `pending` so enqueue, reply, and exit checks stay O(1) even behind a large background backlog.
  let foregroundPending = 0;
  // How many `hold()` calls are running: while any is, every pending request is awaited.
  let holds = 0;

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

  // Resolves every pending request with `null` once the worker can no longer write and every line
  // it wrote has been read, removing the staging directory an interrupted extract may have left
  // beside its destination. An interrupted `build-extract` is recovered instead (see
  // `recoverBuildExtract`) and may resolve as a hit.
  function settlePending() {
    const entries = [...pending.entries()];
    pending.clear();
    foregroundPending = 0;
    for (const [id, entry] of entries) {
      clearTimeout(entry.timer);
      let res = null;
      if ((entry.msg.op === 'extract' || entry.msg.op === 'git-extract') && child && child.pid) {
        const staging = path.join(
          path.dirname(entry.msg.dest),
          `.npm-reflink-x-${child.pid}-${id}-${path.basename(entry.msg.dest)}`,
        );
        try {
          fs.rmSync(staging, { recursive: true, force: true });
        } catch {
          // Best-effort cleanup.
        }
      } else if (entry.msg.op === 'build-extract' && child && child.pid) {
        res = recoverBuildExtract(fs, path, entry.msg.dest, entry.local.claim, child.pid, id);
      }
      entry.resolve(res);
    }
  }

  // A signal stopped npm's reify and npm exits now (`interruptReifyAtOnce`): the worker stops, and
  // the staging directories of its pending extracts go, without waiting for it to close. Returns
  // the worker's pid and those directories' parents, or `null` without a worker.
  client.abandon = () => {
    client.dead = true;
    if (child && child.pid && !exited) {
      try {
        child.kill('SIGKILL');
      } catch {
        // Already gone.
      }
    }
    // The worker may finish a clone after the kill: `undoInterruptedReify` sweeps these again.
    const stagingDirs = new Set();
    for (const [id, entry] of pending) {
      if ((entry.msg.op === 'extract' || entry.msg.op === 'git-extract') && child && child.pid) {
        stagingDirs.add(path.dirname(entry.msg.dest));
        fs.rmSync(
          path.join(
            path.dirname(entry.msg.dest),
            `.npm-reflink-x-${child.pid}-${id}-${path.basename(entry.msg.dest)}`,
          ),
          { recursive: true, force: true },
        );
      }
    }
    return child && child.pid ? { pid: child.pid, stagingDirs: [...stagingDirs] } : null;
  };

  function markDead(reason) {
    if (!client.dead) {
      client.dead = true;
      debugLog(`extract worker unavailable (${reason}); using npm's extract`);
    }
    if (closed || !child || !child.pid) {
      settlePending();
      return;
    }
    if (exited) {
      return;
    }
    try {
      child.kill('SIGKILL');
    } catch {
      // The close handler settles pending requests.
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
      if (entry && res.staged && res.ok === undefined) {
        // What a `build-extract` may change, sent before it renames anything.
        entry.local.claim = res.staged;
        continue;
      }
      if (entry) {
        pending.delete(res.id);
        if (!entry.local.background) {
          foregroundPending -= 1;
        }
        clearTimeout(entry.timer);
        entry.resolve(res);
      }
    }
    if (!hasForegroundPending()) {
      setRef(false);
    }
  }

  // Whether a caller awaits a pending request, so the worker must keep npm alive.
  function hasForegroundPending() {
    return foregroundPending > 0 || (holds > 0 && pending.size > 0);
  }

  // Keeps the worker, and so npm, alive while `work` awaits background requests, including ones
  // already in flight. A dead worker settles every pending request with `null`, so a hold ends.
  client.hold = async (work) => {
    holds += 1;
    if (pending.size > 0) {
      setRef(true);
    }
    try {
      return await work();
    } finally {
      holds -= 1;
      if (!hasForegroundPending()) {
        setRef(false);
      }
    }
  };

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
    });
    // `close` follows `exit` once stdout has closed too: a `staged` message or a response the
    // worker wrote just before it died is read before pending requests are settled.
    child.on('close', () => {
      exited = true;
      closed = true;
      markDead('worker closed');
      settlePending();
    });
    child.stdin.on('error', (err) => markDead(`stdin ${err && (err.code || err.message)}`));
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', onData);
    process.once('exit', () => {
      try {
        // Background requests (bridging, Git Ingestion, Packument Index builds) are
        // fire-and-forget, so npm may exit with some still queued. The worker answers every
        // request it has read and exits once its stdin closes, which the OS does as npm exits, so
        // leave it running to record them. Anything else, or anything a hold awaits, is killed.
        const backgroundOnly =
          holds === 0 && foregroundPending === 0 && (pending.size > 0 || hasDeferredWork);
        if (!exited && !backgroundOnly) {
          child.kill();
        }
      } catch {
        // npm is exiting anyway.
      }
    });
  }

  // `local` stays with the pending request and is never sent: what `settlePending` needs to
  // recover the request if the worker dies, such as a `build-extract`'s `staged` claim, and
  // `background: true` for a request no caller awaits, which then doesn't keep npm alive.
  function request(msg, local = {}) {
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
      const background = Boolean(local && local.background);
      pending.set(id, { resolve, timer, msg, local: { ...local, background } });
      if (!background) {
        foregroundPending += 1;
      }
      if (msg.op === 'packument-index') {
        hasDeferredWork = true;
      }
      setRef(hasForegroundPending());
      try {
        child.stdin.write(`${JSON.stringify({ id, ...msg })}\n`);
      } catch (err) {
        markDead(`write failed ${err && err.message}`);
      }
    });
  }

  return client;
}

// A tarball that grows past this size while downloading is unpacked into the Package Store as it
// arrives (`npm-reflink ingest-stream`), as npm extracts a download, instead of after it. Smaller
// ones aren't worth a process: the worker ingests them from `_cacache` once downloaded.
const STREAM_INGEST_BYTES = 1024 * 1024;

// The SHA-512s whose download failed in the Fast-Path Prefetch of this run. After that fallback,
// Resolution Prefetch leaves them to npm, which fetches each with its own retries, so the registry
// sees no extra request.
const fastPathFailed = new Set();

// The errors pacote threw for Git dependencies whose preparation failed in the Fast-Path Prefetch
// of this run, by `resolved`, one per failed node. After the fallback, the Extract Hook rejects
// npm's extraction of each with its error instead of preparing it again, so the dependency's
// lifecycle scripts run once, as under npm, and npm reports the failure, or skips an optional
// dependency, as its own (ADR 0005).
const failedGitPreparations = new Map();

// The folders whose `node_modules` `npm ci` empties before it installs anything (and so before
// it prepares a Git dependency): the root's and each workspace's, which `lib/commands/ci.js` lists
// with npm's own `lib/utils/get-workspaces.js`. Rejects when npm's helper isn't there.
async function ciTreeDirs(path, npmDir, projectDir) {
  const getWorkspaces = require(path.join(npmDir, 'lib', 'utils', 'get-workspaces.js'));
  const workspaces = await getWorkspaces([], { path: projectDir, includeWorkspaceRoot: true });
  return [...new Set([projectDir, ...workspaces.values()])];
}

// The Package Store root the binary uses: `$NPM_REFLINK_DIR` when set and non-empty, otherwise
// `~/.npm-reflink` (`default_store_root` in `store.rs`). `null` without either.
function storeRootOf(path) {
  const env = process.env.NPM_REFLINK_DIR;
  const home = process.env.HOME || (process.platform === 'win32' ? process.env.USERPROFILE : '');
  return env ? path.resolve(env) : home ? path.join(home, '.npm-reflink') : null;
}

// Name prefix of a tree `moveTreesAside` moved, beside the `node_modules` it was.
const TREE_ASIDE_PREFIX = '.npm-reflink-old-node_modules-';

// Removes a `moveTreesAside` record. Best effort: a record left behind points at a tree that is
// gone or settled, and a later `retireTreesAside` drops it.
function dropRecord(fs, record) {
  if (!record) {
    return;
  }
  try {
    fs.rmSync(record, { force: true });
  } catch {
    // Left for a later install.
  }
}

// Before the Fast-Path Prefetch prepares a Git dependency for `npm ci`, each tree npm would empty
// first is moved aside, and an empty `node_modules` takes its place, so the preparation sees what
// it sees under npm (ADR 0005). The old tree waits beside it as `.npm-reflink-old-node_modules-*`
// until the install either publishes, and the tree goes as npm's would, or falls back, and it is
// put back first. Each move is recorded first under `<store>/v2/aside/`, so a later install
// retires a tree a killed one left aside (`retireTreesAside`). Throws, having put back what it
// moved, when a move fails or a tree isn't a plain directory.
function moveTreesAside(fs, path, dirs) {
  const store = storeRootOf(path);
  if (!store) {
    throw new Error('no Package Store to record the move in');
  }
  const records = path.join(store, 'v2', 'aside');
  const moved = [];
  try {
    for (const dir of dirs) {
      const target = path.join(dir, 'node_modules');
      let st;
      try {
        st = fs.lstatSync(target);
      } catch {
        continue;
      }
      if (!st.isDirectory()) {
        throw new Error(`${target} is not a directory`);
      }
      if (fs.readdirSync(target).length === 0) {
        continue;
      }
      const suffix = `${process.pid}-${require('node:crypto').randomBytes(4).toString('hex')}`;
      const aside = path.join(dir, `${TREE_ASIDE_PREFIX}${suffix}`);
      const record = path.join(records, `${suffix}.json`);
      fs.mkdirSync(records, { recursive: true });
      fs.writeFileSync(record, JSON.stringify({ pid: process.pid, target, aside }));
      try {
        fs.renameSync(target, aside);
      } catch (err) {
        dropRecord(fs, record);
        throw err;
      }
      const tree = { target, aside, record, created: false };
      moved.push(tree);
      fs.mkdirSync(target, { mode: st.mode & 0o7777 });
      tree.created = true;
    }
  } catch (err) {
    putTreesBack(fs, moved);
    throw err;
  }
  return moved;
}

// Puts trees `moveTreesAside` moved back where they were. A tree whose place is no longer an empty
// directory stays aside, with a warning naming where, and a later install retires it.
function putTreesBack(fs, trees) {
  for (const { target, aside, record, created } of [...trees].reverse()) {
    try {
      if (created) {
        fs.rmdirSync(target);
      }
      fs.renameSync(aside, target);
    } catch (err) {
      process.stderr.write(
        `npm-reflink: could not put the previous ${target} back (${err && (err.code || err.message)}); it is at ${aside}\n`,
      );
      continue;
    }
    dropRecord(fs, record);
  }
}

// The absolute path of a staging tree a `fast-path` run with `--staging-tag` announced as `rel`
// (`{"notice":"staging"}`, relative to `cwd`), or `null` unless it is a plain path under `cwd`
// named with the run's `pid` and `tag` (`<name>.npm-reflink-tmp-<pid>-<tag>`, with an optional
// `-<n>`).
function ownedStagingPath(path, cwd, rel, pid, tag) {
  if (typeof rel !== 'string' || rel.length === 0 || rel.length > 4096 || !pid || !tag) {
    return null;
  }
  const parts = rel.split('/');
  const plain = (part) =>
    part !== '' &&
    part !== '.' &&
    part !== '..' &&
    !/[\\\0]/.test(part) &&
    !(process.platform === 'win32' && part.includes(':'));
  if (!parts.every(plain)) {
    return null;
  }
  const name = parts[parts.length - 1];
  const marker = `.npm-reflink-tmp-${pid}-${tag}`;
  const at = name.indexOf(marker);
  if (at <= 0 || !/^(?:-[0-9]+)?$/.test(name.slice(at + marker.length))) {
    return null;
  }
  const root = path.resolve(cwd);
  const abs = path.resolve(root, ...parts);
  const back = path.relative(root, abs);
  if (!back || back === '..' || back.startsWith('..' + path.sep) || path.isAbsolute(back)) {
    return null;
  }
  return abs;
}

// Once a `fast-path` run that never published has exited, removes each staging tree in
// `announced` (absolute paths from `ownedStagingPath`) that is still there (a signal or a crash
// ended the run before it cleaned up), parked for the detached remover as the run parks its own.
// Only directories at the exact paths the run announced are touched. Clears `announced` and
// returns how many it removed.
function reclaimStaging(fs, path, announced, bin, label) {
  const left = [];
  for (const abs of announced) {
    try {
      if (fs.lstatSync(abs).isDirectory()) {
        left.push({ aside: abs, record: null });
      }
    } catch {
      // Gone: the run removed or parked it.
    }
  }
  announced.clear();
  if (left.length > 0) {
    debugLog(`${label}: removing ${left.length} staging trees the run left behind`);
    discardTrees(fs, path, left, bin);
  }
  return left.length;
}

// Deletes trees `moveTreesAside` moved once the install published, as the Fast-Path deletes the
// tree it displaces: parked under `<store>/v2/trash/` for a detached `npm-reflink reap-trash`
// (which `npm-reflink gc` also sweeps), or deleted here when that isn't possible. A tree's record
// goes once the tree has left the project.
function discardTrees(fs, path, trees, bin) {
  if (trees.length === 0) {
    return;
  }
  const store = storeRootOf(path);
  const removeHere = (dir) => {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
      return true;
    } catch {
      // Read-only directories: make them writable, then delete.
      const writable = (p) => {
        const st = fs.lstatSync(p);
        if (st.isDirectory()) {
          fs.chmodSync(p, (st.mode & 0o7777) | 0o700);
          for (const name of fs.readdirSync(p)) {
            writable(path.join(p, name));
          }
        }
      };
      try {
        writable(dir);
        fs.rmSync(dir, { recursive: true, force: true });
        return true;
      } catch (err) {
        process.stderr.write(
          `npm-reflink: could not delete the previous node_modules at ${dir} (${err && (err.code || err.message)})\n`,
        );
        return false;
      }
    }
  };
  const parked = [];
  for (const { aside, record } of trees) {
    const name = `.tmp-del-${process.pid}-${require('node:crypto').randomBytes(6).toString('hex')}`;
    let gone;
    try {
      if (!store) {
        throw new Error('no Package Store');
      }
      const trash = path.join(store, 'v2', 'trash');
      fs.mkdirSync(trash, { recursive: true });
      fs.renameSync(aside, path.join(trash, name));
      parked.push(name);
      gone = true;
    } catch {
      gone = removeHere(aside);
    }
    if (gone) {
      dropRecord(fs, record);
    }
  }
  if (parked.length === 0) {
    return;
  }
  try {
    const { spawn } = require('node:child_process');
    const child = spawn(bin, ['reap-trash', '--store-dir', store, '--', ...parked], {
      cwd: store,
      detached: true,
      stdio: 'ignore',
      windowsHide: true,
    });
    child.on('error', () => {
      for (const name of parked) {
        removeHere(path.join(store, 'v2', 'trash', name));
      }
    });
    child.unref();
  } catch {
    for (const name of parked) {
      removeHere(path.join(store, 'v2', 'trash', name));
    }
  }
}

// Retires trees an install moved aside (`moveTreesAside`) and never settled because it was killed:
// for each record under `<store>/v2/aside/` whose process is gone, the tree is discarded as that
// install would have once it published. It came from an `npm ci`, which empties it either way.
// Returns how many it retired.
function retireTreesAside(fs, path, bin) {
  const store = storeRootOf(path);
  if (!store) {
    return 0;
  }
  const records = path.join(store, 'v2', 'aside');
  let names;
  try {
    names = fs.readdirSync(records);
  } catch {
    return 0;
  }
  const stale = [];
  for (const name of names) {
    if (!name.endsWith('.json')) {
      continue;
    }
    const record = path.join(records, name);
    let entry;
    try {
      entry = JSON.parse(fs.readFileSync(record, 'utf8'));
    } catch {
      continue;
    }
    if (!entry || !Number.isInteger(entry.pid) || typeof entry.aside !== 'string') {
      continue;
    }
    let alive = true;
    try {
      process.kill(entry.pid, 0);
    } catch (err) {
      alive = Boolean(err && err.code === 'EPERM');
    }
    if (alive) {
      continue;
    }
    // Only ever a folder `moveTreesAside` named.
    if (!path.basename(entry.aside).startsWith(TREE_ASIDE_PREFIX)) {
      dropRecord(fs, record);
      continue;
    }
    try {
      fs.lstatSync(entry.aside);
    } catch (err) {
      // Gone: nothing to retire. Unreachable for now (`EACCES`): keep the record to retry.
      if (err && err.code === 'ENOENT') {
        dropRecord(fs, record);
      }
      continue;
    }
    stale.push({ aside: entry.aside, record });
  }
  discardTrees(fs, path, stale, bin);
  return stale.length;
}

// Downloads the registry or remote tarball `spec` through npm's pacote, which verifies `integrity`
// and writes `_cacache` as npm's own fetch would, and gets it into the Package Store. Resolves to
// how it got there (`streamed`, `cacache` or `present`); rejects when the download fails, or when
// neither the stream nor `_cacache` yields the Store Entry. Calls `onDownloaded` once, as soon as
// pacote is done with the download (it succeeded or failed), before any wait for ingestion: the
// socket is free by then.
async function downloadIntoStore({
  spawn,
  bin,
  pacote,
  worker,
  spec,
  opts,
  integrity,
  onDownloaded,
}) {
  // The `ingest-stream` run of the latest attempt (pacote calls the handler again on a retry).
  let streaming = null;
  const handler = (stream) =>
    new Promise((resolve, reject) => {
      let buffered = [];
      let size = 0;
      let child = null;
      // `child.stdin` while the child takes bytes. A pipe or child that fails drops out: pacote
      // keeps reading, verifies the tarball and writes `_cacache`, which serves instead.
      let sink = null;
      let paused = false;
      const unpause = () => {
        if (paused) {
          paused = false;
          stream.resume();
        }
      };
      const detach = () => {
        sink = null;
        unpause();
      };
      const start = () => {
        let out = '';
        try {
          child = spawn(bin, ['ingest-stream', '--integrity', integrity], {
            stdio: ['pipe', 'pipe', 'ignore'],
            windowsHide: true,
          });
        } catch {
          child = null;
          streaming = null;
          return;
        }
        sink = child.stdin;
        sink.on('error', detach);
        sink.on('close', detach);
        streaming = new Promise((done) => {
          child.stdout.setEncoding('utf8');
          child.stdout.on('data', (chunk) => {
            out += chunk;
          });
          child.on('error', () => {
            detach();
            done(null);
          });
          child.on('close', () => {
            detach();
            try {
              done(JSON.parse(out.trim()));
            } catch {
              done(null);
            }
          });
        });
        for (const chunk of buffered) {
          if (sink) {
            sink.write(chunk);
          }
        }
        buffered = null;
      };
      stream.on('data', (chunk) => {
        if (sink) {
          if (!sink.write(chunk) && sink) {
            paused = true;
            stream.pause();
            sink.once('drain', unpause);
          }
          return;
        }
        if (!buffered) {
          return;
        }
        buffered.push(chunk);
        size += chunk.length;
        if (size > STREAM_INGEST_BYTES) {
          start();
        }
      });
      stream.on('end', () => {
        noteTimeline('lastByte');
        if (sink) {
          sink.end();
        }
        resolve();
      });
      stream.on('error', (err) => {
        if (child) {
          // A cut-off tarball never matches its SHA-512: `ingest-stream` publishes nothing.
          child.stdin.destroy();
        }
        reject(err);
      });
    });
  try {
    await pacote.tarball.stream(spec, handler, { ...opts, integrity });
  } finally {
    if (onDownloaded) {
      onDownloaded();
    }
  }
  const streamed = streaming ? await streaming : null;
  if (streamed && streamed.ok && (streamed.ingested === 'streamed' || streamed.ingested === 'present')) {
    return streamed.ingested;
  }
  // Only from `_cacache`: without the blob pacote just verified, nothing is published.
  const res = await worker.request({ op: 'ingest-cached', integrity });
  if (!res || !res.ok || (res.ingested !== 'cacache' && res.ingested !== 'present')) {
    throw new Error(`ingest: ${res ? res.error || res.ingested : 'worker unavailable'}`);
  }
  return res.ingested;
}

// Downloads the registry tarball `spec` through npm's pacote, which checks `opts.integrity` (if
// any) and writes `_cacache` as npm's own fetch would. Nothing reaches the Package Store.
async function fetchIntoCache(pacote, spec, opts) {
  await pacote.tarball.stream(
    spec,
    (stream) =>
      new Promise((resolve, reject) => {
        stream.on('end', () => {
          noteTimeline('lastByte');
          resolve();
        });
        stream.on('error', reject);
        stream.resume();
      }),
    opts,
  );
}

// Runs `fn` with `process.env` set to `env`, then puts it back as it was. The Fast-Path prepares
// Git dependencies before npm loads, but pacote's `npm install` in the clone and the `prepare`
// script read `process.env`, which on npm's normal path already holds what `Config#load`
// exported: `env` is that environment (see `loadNpmConfig`), the one their Git Memo key holds.
// npm's main module loads only after `fn` settles, so its own `Config#load` reads the original.
async function withProcessEnv(env, fn) {
  const saved = { ...process.env };
  const apply = (target) => {
    for (const name of Object.keys(process.env)) {
      if (!Object.hasOwn(target, name)) {
        delete process.env[name];
      }
    }
    for (const [name, value] of Object.entries(target)) {
      if (value !== undefined && process.env[name] !== String(value)) {
        process.env[name] = String(value);
      }
    }
  };
  apply(env);
  try {
    return await fn();
  } finally {
    apply(saved);
  }
}

// Prepares the Git dependency `spec` as Arborist's `#extractOrLink` gets it on a Git Memo miss:
// `opts` are the options it passes to `pacote.extract`, plus its `Arborist` class, which pacote
// needs to pack. pacote clones the repository or downloads the host's tarball, runs `npm install`
// and `prepare` there, packs the result, and writes it to `_cacache`, exactly as for npm, so
// `allow-git`, `ignore-scripts`, `foreground-scripts`, and the error a failure throws are npm's.
// Only the unpacking into `node_modules` is left out. `clonedSpecs` is filled by the
// `@npmcli/git` clone wrapper (see `trackGitClones`). Resolves to the SHA-512 pacote computed
// over the packed tarball and the source it came from (`clone` or `tarball`).
async function prepareGitDependency({ getFetcher, Arborist, clonedSpecs }, spec, opts, hosted) {
  const fetcher = getFetcher(spec, { ...opts, Arborist });
  await fetcher.tarballStream(
    (stream) =>
      new Promise((resolve, reject) => {
        stream.on('error', reject);
        stream.on('end', resolve);
        stream.resume();
      }),
  );
  // Without a hosted tarball pacote can only clone. With one, it cloned only if the wrapper saw
  // this spec.
  const source = !hosted || clonedSpecs.has(fetcher.spec) ? 'clone' : 'tarball';
  return { integrity: pickSha512(fetcher.integrity && String(fetcher.integrity)), source };
}

// The config layers the build cache keys on, in npm's precedence order. Lifecycle scripts run in
// this npm process, so every layer npm loaded counts, the project `.npmrc` and command line too.
const BUILD_CONFIG_LAYERS = ['default', 'builtin', 'global', 'user', 'project', 'env', 'cli'];

// npm's resolved configuration as a build cache key holds it: each layer npm loaded, encoded with
// `encodeConfigLayer`, and `rawEnv`, every `npm_config_*` variable of `env` after `Config#load`
// exported npm's config into it, which lifecycle scripts inherit as exact strings. `env` is this
// process's environment once `npm.load()` ran, or the copy `loadNpmConfig` loaded `config` into.
// `null` when npm's config isn't loaded or a value can't be encoded: nothing is served or saved.
function buildCacheConfig(config, env = process.env) {
  if (!config || !config.loaded || !(config.data instanceof Map)) {
    return null;
  }
  try {
    const out = {};
    for (const where of BUILD_CONFIG_LAYERS) {
      const layer = config.data.get(where);
      if (!layer || !layer.data) {
        throw new Error(`no ${where} config layer`);
      }
      out[where] = encodeConfigLayer(layer.data);
    }
    const rawEnv = Object.create(null);
    for (const [envKey, envVal] of Object.entries(env)) {
      if (/^npm_config_/i.test(envKey)) {
        rawEnv[envKey] = String(envVal);
      }
    }
    const nodeGyp = scriptNodeGyp(config);
    if (nodeGyp !== null) {
      rawEnv.npm_config_node_gyp = nodeGyp;
    }
    out.rawEnv = rawEnv;
    return out;
  } catch (err) {
    debugLog(`build cache off: npm config unreadable: ${err && err.message}`);
    return null;
  }
}

// The `npm_config_node_gyp` an npm without a `node-gyp` setting (npm 10) gives every dependency
// script, or `null` when npm defines the setting. npm 11 exports the setting itself, so `rawEnv`
// already holds what scripts see. npm 10 exports nothing: `@npmcli/run-script` sets the variable on
// each script to its own `require.resolve('node-gyp/bin/node-gyp.js')`, whatever npm's environment
// holds. An `npm ci` that a lifecycle script runs inherits that variable, one run from a shell
// lacks it, and both run their scripts with the same path.
function scriptNodeGyp(config) {
  if (!config.defaults || Object.prototype.hasOwnProperty.call(config.defaults, 'node-gyp')) {
    return null;
  }
  const path = require('node:path');
  const runScript = require.resolve('@npmcli/run-script', { paths: [config.npmPath] });
  return require.resolve('node-gyp/bin/node-gyp.js', { paths: [path.dirname(runScript)] });
}

// Build cache for the Fast-Path's dependency install scripts. `candidates` are the dependencies
// the Fast-Path planned scripts for, with what it knows of their key. `loadConfig()` returns npm's
// resolved configuration as the key holds it (see `buildCacheConfig`), `flat` is
// `npm.flatOptions`, and `env` is the environment scripts get. `serve()` replaces each candidate
// whose built folder the Package Store has, before any script runs; the caller skips the scripts of
// every location in `hits`. `save(skip)` saves every other candidate's folder after its scripts ran,
// except locations in `skip`; the caller runs it once, after every dependency script succeeded and
// before any workspace or root script can change a dependency's folder. `rekey(config, env)` keys
// the saves on the configuration npm loaded, when `serve()` ran before npm loaded it. `null` when
// `NPM_REFLINK_BUILD_CACHE=0`, there are no candidates, or npm's config can't be read.
function createBuildCache({ spawn, fs, path, bin, loadConfig, flat, env, npmVersion, candidates, where }) {
  if (process.env.NPM_REFLINK_BUILD_CACHE === '0' || candidates.length === 0) {
    return null;
  }
  const config = loadConfig();
  if (!config) {
    return null;
  }
  // npm's `umask` config, which pacote applies on top of the process umask.
  const umask = typeof flat.umask === 'number' ? flat.umask : undefined;
  const worker = createWorkerClient({
    spawn,
    fs,
    path,
    bin,
    cacheDir: typeof flat.cache === 'string' ? flat.cache : null,
  });
  const keyOf = (candidate, toolchain, cfg) => ({ ...toolchain, ...candidate.key, config: cfg });
  const toolchain = keyToolchain(npmVersion, env);
  const entries = candidates
    .filter((c) => c && typeof c.location === 'string' && c.key && typeof c.key === 'object')
    .map((c) => ({
      candidate: c,
      location: c.location,
      dir: path.resolve(where, c.location),
      key: keyOf(c, toolchain, config),
      nodeModules: Array.isArray(c.nodeModules) ? c.nodeModules : [],
      bins: Array.isArray(c.bins) ? c.bins.map((t) => path.resolve(where, c.location, t)) : [],
    }));
  const hits = new Set();
  const requests = buildCacheRequests(fs, worker, umask);
  let saving = true;
  return {
    hits,
    where,
    // A restore moves its package's whole nested `node_modules`, which holds every candidate
    // nested below it. Each restore therefore starts after its nearest ancestor candidate's has
    // finished, and restores in disjoint trees run in parallel.
    async serve() {
      const done = new Map();
      const restore = async (entry) => {
        if (await requests.restore(entry)) {
          hits.add(entry.location);
        }
      };
      // Locations sort before their descendants, so an ancestor's promise is always set first.
      const sorted = [...entries].sort((a, b) =>
        a.location < b.location ? -1 : a.location > b.location ? 1 : 0,
      );
      for (const entry of sorted) {
        let ancestor = null;
        for (const [location, promise] of done) {
          if (
            entry.location.startsWith(`${location}/node_modules/`) &&
            (!ancestor || location.length > ancestor.location.length)
          ) {
            ancestor = { location, promise };
          }
        }
        const started = ancestor ? ancestor.promise.then(() => restore(entry)) : restore(entry);
        done.set(entry.location, started);
      }
      await Promise.all(done.values());
    },
    // The scripts that run next see `env` and the config npm loaded, so the saves are keyed on
    // those. They match what `serve()` keyed on, which `loadNpmConfig` loaded the way npm does;
    // if they ever don't, the hits keep the key they were served under, and nothing is saved
    // under a key npm can't read (`buildCacheConfig` returned `null`).
    rekey(npmConfig, npmEnv) {
      if (!npmConfig) {
        saving = false;
        debugLog("build cache: saving off: npm's loaded config is unreadable");
        return;
      }
      const npmToolchain = keyToolchain(npmVersion, npmEnv);
      if (canonicalJson({ ...npmToolchain, config: npmConfig }) !== canonicalJson({ ...toolchain, config })) {
        debugLog('build cache: npm loaded another config than the hook served with; saving under npm\'s');
      }
      for (const entry of entries) {
        entry.key = keyOf(entry.candidate, npmToolchain, npmConfig);
      }
    },
    async save(skip) {
      if (!saving) {
        return;
      }
      await Promise.all(
        entries
          .filter((entry) => !hits.has(entry.location) && !skip.has(entry.location))
          .map((entry) => requests.save(entry)),
      );
    },
    report: requests.report,
  };
}

// JSON with every object's keys sorted, so two values compare equal whatever order their keys
// were set in.
function canonicalJson(value) {
  return JSON.stringify(value, (_key, v) =>
    v && typeof v === 'object' && !Array.isArray(v)
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, v[k]]))
      : v,
  );
}

// The `build-extract` and `build-ingest` requests both build cache paths send for an entry
// `{ location, dir, key, nodeModules, bins }`, with their debug lines and counts. `restore`
// resolves to whether the built folder now replaces `entry.dir`; neither ever rejects.
//
// `save` skips an entry when a bin target (an absolute path in `bins`) no longer has the mode
// npm's bin links give it. npm sets that mode between `preinstall` and `install`, so scripts that
// run later see it, but a hit holds only the mode the last script left.
function buildCacheRequests(fs, worker, umask) {
  const stats = { hit: 0, miss: 0, saved: 0, skipped: 0 };
  const reason = (res) => (res ? res.reason || res.error : 'worker unavailable');
  return {
    async restore(entry) {
      debugLog(`build restore start ${entry.location}`);
      const res = await worker.request({
        op: 'build-extract',
        key: entry.key,
        dest: entry.dir,
        umask,
      });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        debugLog(`build hit ${entry.location}`);
        return true;
      }
      stats.miss += 1;
      debugLog(`build miss (${reason(res)}) ${entry.location}`);
      return false;
    },
    async save(entry) {
      // `bin-links` `fixBin`'s mode, under npm's process umask.
      const execMode = 0o777 & ~process.umask();
      const changed = (entry.bins || []).find((file) => {
        try {
          return (fs.statSync(file).mode & 0o777) !== execMode;
        } catch {
          return true;
        }
      });
      if (changed) {
        stats.skipped += 1;
        debugLog(`build save skipped (a script changed bin target ${changed}) ${entry.location}`);
        return;
      }
      const res = await worker.request({
        op: 'build-ingest',
        key: entry.key,
        src: entry.dir,
        nodeModules: entry.nodeModules,
        umask,
      });
      if (res && res.ok && res.saved !== 'skipped') {
        stats.saved += 1;
        debugLog(`build save ${res.saved} ${entry.location}`);
      } else {
        stats.skipped += 1;
        debugLog(`build save skipped (${reason(res)}) ${entry.location}`);
      }
    },
    report() {
      debugLog(
        `build cache: hits=${stats.hit} misses=${stats.miss} saved=${stats.saved} skipped=${stats.skipped}`,
      );
    },
  };
}

// Install script events of a dependency that the build cache replaces. Arborist runs a
// dependency's `prepare` only for links, so it never runs for a build candidate.
const BUILD_SCRIPT_EVENTS = ['preinstall', 'install', 'postinstall'];

// Orders strings like Rust's `str` `Ord`: by their UTF-8 bytes.
function utf8Compare(a, b) {
  return Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'));
}

// The digest of a package's resolved dependency graph, exactly as `subtree_digest` in
// `build_cache.rs` computes it, so the Fast-Path and npm's own install share built Store
// Entries. `graph` describes the tree:
// - `contentId(node)`: the node's integrity, `['bundled', <bundler integrity>, <path below the
//   bundler>]` for a bundled dependency, or `null` when it has neither (no digest).
// - `runs(node)`: whether npm runs the node's own install scripts.
// - `depNames(node)`: its `dependencies`, `optionalDependencies`, and `peerDependencies` names.
// - `metaPeerNames(node)`: optional peers it declares only in `peerDependenciesMeta`, which
//   count only when installed (a linked store package; see `subtree_digest`).
// - `resolve(node, name)`: the installed node `name` resolves to from `node` as Node's `require`
//   finds it, `null` when none is installed, or `undefined` when it is a link (no digest).
// Returns `{ digest, nodes }`, with every node the graph reaches, or `null`.
function subtreeDigest(crypto, root, graph) {
  const order = [root];
  const index = new Map([[root, 0]]);
  const listed = [];
  for (let next = 0; next < order.length; next += 1) {
    const node = order[next];
    const content = graph.contentId(node);
    if (content === null || content === undefined) {
      return null;
    }
    const declared = new Set(graph.depNames(node));
    const metaPeers = new Set(graph.metaPeerNames(node).filter((name) => !declared.has(name)));
    const names = [...new Set([...declared, ...metaPeers])].sort(utf8Compare);
    const edges = [];
    for (const name of names) {
      const target = graph.resolve(node, name);
      if (target === undefined) {
        return null;
      }
      if (target === null) {
        if (!metaPeers.has(name)) {
          edges.push([name, null]);
        }
        continue;
      }
      let number = index.get(target);
      if (number === undefined) {
        number = order.length;
        order.push(target);
        index.set(target, number);
      }
      edges.push([name, number]);
    }
    listed.push([content, Boolean(graph.runs(node)), edges]);
  }
  const digest = crypto.createHash('sha256').update(JSON.stringify(listed)).digest('hex');
  return { digest, nodes: order };
}

// The Script Policy gate of the `rebuild.js` this npm runs, as `(node, options) => boolean`
// (whether it queues a dependency's install scripts), or `null` when the gate isn't one this
// hook knows, so nothing is served or saved. npm 10 runs every script; npm 11 skips a package
// `allowScripts` denies; npm 12 runs only a package it allows. Read from npm's own source, since
// the gate changed within npm 11.
function arboristScriptGate(fs, path, arboristLib) {
  let source;
  let isScriptAllowed = null;
  try {
    source = fs.readFileSync(path.join(arboristLib, 'arborist', 'rebuild.js'), 'utf8');
    if (source.includes('isScriptAllowed')) {
      ({ isScriptAllowed } = require(path.join(arboristLib, 'script-allowed.js')));
    }
  } catch (err) {
    debugLog(`build cache off: cannot read Arborist's script gate (${err && err.message})`);
    return null;
  }
  if (!source.includes('isScriptAllowed')) {
    return () => true;
  }
  if (typeof isScriptAllowed !== 'function') {
    return null;
  }
  if (source.includes('isScriptAllowed(node.target, this.options.allowScripts) === true')) {
    return (node, options) =>
      Boolean(options.dangerouslyAllowAllScripts) ||
      Boolean(node.isWorkspace) ||
      isScriptAllowed(node, options.allowScripts) === true;
  }
  if (source.includes('isScriptAllowed(node, this.options.allowScripts) === false')) {
    return (node, options) =>
      Boolean(options.dangerouslyAllowAllScripts) ||
      isScriptAllowed(node, options.allowScripts) !== false;
  }
  debugLog("build cache off: unknown Script Policy gate in Arborist's rebuild.js");
  return null;
}

// The entries of a nested `node_modules`, as `node_modules_entries` in `build_cache.rs` lists
// them: a package name, `@scope/name`, `@scope/` for an empty scope, or another name.
function nestedNodeModules(fs, path, dir) {
  const entries = [];
  let names;
  try {
    names = fs.readdirSync(path.join(dir, 'node_modules'), { withFileTypes: true });
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return entries;
    }
    throw err;
  }
  for (const dirent of names) {
    if (dirent.name.startsWith('@') && dirent.isDirectory()) {
      const children = fs.readdirSync(path.join(dir, 'node_modules', dirent.name));
      if (children.length === 0) {
        entries.push(`${dirent.name}/`);
      }
      for (const child of children) {
        entries.push(`${dirent.name}/${child}`);
      }
    } else {
      entries.push(dirent.name);
    }
  }
  return entries.sort(utf8Compare);
}

// Plans the build cache for the dependencies Arborist's `rebuild` is about to build during a
// reify on npm's own path: the same candidates and keys `plan_build_candidates` gives the
// Fast-Path, read from Arborist's tree instead of the lockfile. `arb` is the Arborist, `nodes` the
// nodes `reify.js` `[_build]` passes, and `ctx` what the Extract Hook knows. Returns the build
// candidates as `{ location, dir, key, nodeModules, events, graph }`, or `null` when there is
// nothing to serve or save. Cheap when no dependency has an install script: one pass over `nodes`.
// Installs whose builds the build cache never serves: scripts off, or nothing built locally.
function buildCacheOff(arb) {
  const options = (arb && arb.options) || {};
  return Boolean(
    options.ignoreScripts || options.global || options.dryRun || options.packageLockOnly,
  );
}

function planExtractHookBuild(arb, nodes, ctx) {
  const { fs, path, crypto } = ctx;
  const options = (arb && arb.options) || {};
  if (buildCacheOff(arb)) {
    return null;
  }
  const first = [];
  for (const node of nodes) {
    if (mayRunBuildScripts(node)) {
      first.push(node);
    }
  }
  if (first.length === 0) {
    return null;
  }

  const config = ctx.config();
  if (!config) {
    return null;
  }
  // npm's `umask` config, which pacote applies on top of the process umask. Scripts create files
  // under the process umask alone, so a built folder can't show which mask a file had.
  const npmUmask = typeof options.umask === 'number' ? options.umask : 0;
  if (npmUmask & ~process.umask() & 0o777) {
    debugLog("build cache off: npm's umask config clears bits the process umask keeps");
    return null;
  }
  const gate = ctx.scriptGate();
  if (!gate) {
    return null;
  }
  const trash = arb[Symbol.for('trashList')] instanceof Set ? arb[Symbol.for('trashList')] : new Set();
  const omit = new Set(Array.isArray(options.omit) ? options.omit : []);
  const rootMeta = first[0].root && first[0].root.meta;
  // `rebuild.js`: a lockfile older than version 2 may not record scripts, so read them from disk.
  const oldMeta = Boolean(
    rootMeta && rootMeta.loadedFromDisk && !(rootMeta.originalLockfileVersion >= 2),
  );
  const installed = (node) =>
    !node.inert &&
    !(omit.size > 0 && typeof node.shouldOmit === 'function' && node.shouldOmit(omit)) &&
    !trash.has(node.path);

  // The install script events `rebuild.js` queues for a dependency (`#addToBuildSet` and
  // `#buildQueues`), before the Script Policy: scripts from the tree, or from `package.json` on
  // disk when the tree knows of none, and npm's implicit `node-gyp rebuild` for a `binding.gyp`.
  const eventsMemo = new Map();
  const scriptEvents = (node) => {
    if (eventsMemo.has(node)) {
      return eventsMemo.get(node);
    }
    const pkg = node.package || {};
    let scripts = pkg.scripts || {};
    const any = (s) => ['preinstall', 'install', 'postinstall', 'prepare'].some((ev) => s[ev]);
    if (!any(scripts) && (node.hasInstallScript || oldMeta)) {
      try {
        scripts = JSON.parse(fs.readFileSync(path.join(node.path, 'package.json'), 'utf8')).scripts || {};
      } catch {
        scripts = {};
      }
    }
    const events = BUILD_SCRIPT_EVENTS.filter((ev) => scripts[ev]);
    if (pkg.gypfile !== false && !scripts.install && !scripts.preinstall) {
      try {
        if (fs.statSync(path.join(node.path, 'binding.gyp')).isFile()) {
          events.push('install');
        }
      } catch {
        // No `binding.gyp`.
      }
    }
    const ordered = BUILD_SCRIPT_EVENTS.filter((ev) => events.includes(ev));
    eventsMemo.set(node, ordered);
    return ordered;
  };
  const runs = (node) =>
    !node.isLink &&
    !node.isWorkspace &&
    !node.isProjectRoot &&
    (!node.inBundle || options.rebuildBundle !== false) &&
    scriptEvents(node).length > 0 &&
    gate(node, options);

  const isGit = (node) =>
    typeof node.resolved === 'string' && /^git(?:\+[a-z]+)?:\/\//.test(node.resolved);
  const bundlerOf = (node) => {
    let cur = node.parent;
    while (cur && cur.inBundle) {
      cur = cur.parent;
    }
    return cur;
  };
  // `install-strategy=linked` store nodes carry no integrity: take it from the ideal tree's.
  const linkedIntegrity = ctx.linkedIntegrity instanceof Map ? ctx.linkedIntegrity : new Map();
  // A package this reify extracted whose lockfile entry has no SHA-512 has the one pacote
  // verified, or the worker hashed from the SHA-1 tarball in `_cacache`, keyed by its folder.
  const extracted = ctx.extractedIntegrity instanceof Map ? ctx.extractedIntegrity : new Map();
  const extractedIntegrity = (node) => extracted.get(path.resolve(node.path)) || null;
  const packageIntegrity = (node) => {
    if (node.isLink || node.patched || node.isProjectRoot || node.isRoot || node.isWorkspace || isGit(node)) {
      return null;
    }
    if (node.isInStore) {
      return (
        (typeof node.resolved === 'string' && pickSha512(linkedIntegrity.get(node.resolved))) ||
        extractedIntegrity(node)
      );
    }
    return pickSha512(node.integrity) || extractedIntegrity(node);
  };
  // The lockfile's own integrity, as `plan_build_candidates` keys it: the SHA-512 when the entry
  // has one, otherwise its `sha1-` value or nothing (`DerivedIntegrity.lockfile`), which is also
  // what npm passes scripts in `npm_package_integrity`.
  const lockfileIntegrity = (node, integrity) => {
    if (node.isInStore || pickSha512(node.integrity)) {
      return integrity;
    }
    return typeof node.integrity === 'string' && node.integrity !== '' ? node.integrity : null;
  };

  // What this `rebuild` builds (`#buildQueues`): `nodes`, plus the bundled dependencies of each
  // one with `bundleDependencies`. Any other dependency was installed earlier and kept, so whether
  // its install scripts ran (or `--ignore-scripts` skipped them) is unknown, and so is a build
  // that reads what they built.
  const building = new Set(nodes);
  const isBuilt = (node) => {
    if (building.has(node)) {
      return true;
    }
    if (!node.inBundle || options.rebuildBundle === false) {
      return false;
    }
    const bundler = bundlerOf(node);
    const bd = bundler && bundler.package && bundler.package.bundleDependencies;
    return Boolean(bundler && building.has(bundler) && bd && bd.length);
  };
  const unknownBuild = (node) =>
    !isBuilt(node) &&
    !node.isLink &&
    !node.isWorkspace &&
    !node.isProjectRoot &&
    !node.isRoot &&
    scriptEvents(node).length > 0;

  // A linked store package bundling dependencies has them in its own `node_modules`, which the
  // isolated tree doesn't show, so its graph isn't known.
  const nestedMemo = new Map();
  const storeBundles = (node) => {
    if (!nestedMemo.has(node)) {
      let has;
      try {
        has = nestedNodeModules(fs, path, node.path).length > 0;
      } catch {
        has = true;
      }
      nestedMemo.set(node, has);
    }
    return nestedMemo.get(node);
  };

  // Node's `require` lookup from `node`'s folder, over the locations of the linked tree: the
  // isolated tree has no `parent` chain, only nodes and links keyed by location.
  let byLocation = null;
  const linkedResolve = (node, name) => {
    if (!byLocation) {
      byLocation = new Map();
      const root = node.root;
      for (const list of [root && root.inventory, root && root.children]) {
        for (const n of list && typeof list.values === 'function' ? list.values() : []) {
          if (n && typeof n.location === 'string') {
            byLocation.set(n.location.split(/[\\/]+/).filter(Boolean).join('/'), n);
          }
        }
      }
    }
    const parts = node.location.split(/[\\/]+/).filter(Boolean);
    for (let i = parts.length; i >= 0; i -= 1) {
      if (i > 0 && parts[i - 1] === 'node_modules') {
        continue;
      }
      const found = byLocation.get([...parts.slice(0, i), 'node_modules', name].join('/'));
      if (!found || !installed(found)) {
        continue;
      }
      if (!found.isLink) {
        return found;
      }
      const target = found.target;
      if (!found.isStoreLink || !target || !target.isInStore) {
        return undefined;
      }
      if (installed(target)) {
        return target;
      }
    }
    return null;
  };

  const graph = {
    contentId(node) {
      if (unknownBuild(node) || (node.isInStore && storeBundles(node))) {
        return null;
      }
      if (!node.inBundle) {
        return packageIntegrity(node);
      }
      const bundler = bundlerOf(node);
      const integrity = bundler && !bundler.isProjectRoot ? packageIntegrity(bundler) : null;
      const prefix = bundler ? `${bundler.location}/` : null;
      if (!integrity || node.patched || !node.location.startsWith(prefix)) {
        return null;
      }
      return ['bundled', integrity, node.location.slice(prefix.length)];
    },
    runs,
    depNames(node) {
      const pkg = node.package || {};
      return ['dependencies', 'optionalDependencies', 'peerDependencies'].flatMap((field) =>
        pkg[field] && typeof pkg[field] === 'object' ? Object.keys(pkg[field]) : [],
      );
    },
    // `isolated-reifier.js#L277-L289` links an optional peer declared only in
    // `peerDependenciesMeta` into a store package's `node_modules` when the tree provides it.
    metaPeerNames(node) {
      const meta = node.isInStore && node.package && node.package.peerDependenciesMeta;
      if (!meta || typeof meta !== 'object') {
        return [];
      }
      return Object.keys(meta).filter((name) => meta[name] && meta[name].optional === true);
    },
    resolve(node, name) {
      if (node.isInStore) {
        return linkedResolve(node, name);
      }
      for (let cur = node; cur; cur = cur.parent || cur.fsParent) {
        const child = cur.children && cur.children.get(name);
        if (child && installed(child)) {
          return child.isLink ? undefined : child;
        }
      }
      return null;
    },
  };
  const isBundler = (node) => {
    const bd = node.package && (node.package.bundleDependencies || node.package.bundledDependencies);
    if (bd === true || (Array.isArray(bd) && bd.length > 0)) {
      return true;
    }
    return [...(node.children ? node.children.values() : [])].some((child) => child.inBundle);
  };
  const binTargets = (pkg) => {
    let bin = pkg && pkg.bin;
    try {
      const normalized = ctx.normalizeBin && ctx.normalizeBin({ name: pkg.name, bin });
      if (normalized && normalized.bin !== undefined) {
        bin = normalized.bin;
      }
    } catch {
      // Use `bin` as the tree has it.
    }
    if (typeof bin === 'string') {
      return [bin];
    }
    return bin && typeof bin === 'object' ? Object.values(bin).filter((t) => typeof t === 'string') : [];
  };
  const hasBins = (node) => binTargets(node.package).length > 0;

  const candidates = [];
  for (const node of first) {
    if (!installed(node) || isBundler(node) || !runs(node)) {
      continue;
    }
    const integrity = packageIntegrity(node);
    if (!integrity) {
      continue;
    }
    // A bin target its scripts create can't be linked the same way on a hit (see
    // `plan_build_candidates`).
    const bins = binTargets(node.package).map((target) => path.resolve(node.path, target));
    const missingBin = bins.some((target) => {
      try {
        fs.statSync(target);
        return false;
      } catch {
        return true;
      }
    });
    if (missingBin) {
      debugLog(`build skip ${node.location}: a bin target isn't in its tarball`);
      continue;
    }
    const sub = subtreeDigest(crypto, node, graph);
    if (!sub) {
      debugLog(`build skip ${node.location}: its dependency graph isn't fully known`);
      continue;
    }
    let nodeModules;
    try {
      nodeModules = nestedNodeModules(fs, path, node.path);
    } catch (err) {
      debugLog(`build skip ${node.location}: ${err && err.message}`);
      continue;
    }
    // `rebuild.js` links the bins of nested packages it builds into `node_modules/.bin`.
    if (
      options.binLinks !== false &&
      !nodeModules.includes('.bin') &&
      [...node.children.values()].some((child) => installed(child) && !child.isLink && hasBins(child))
    ) {
      nodeModules = [...nodeModules, '.bin'].sort(utf8Compare);
    }
    candidates.push({
      location: node.location,
      dir: path.resolve(node.path),
      key: {
        ...ctx.toolchain(),
        integrity,
        lockfileIntegrity: lockfileIntegrity(node, integrity),
        resolved: typeof node.resolved === 'string' ? node.resolved : null,
        optional: Boolean(node.optional),
        dev: Boolean(node.dev),
        peer: Boolean(node.peer),
        // `load-virtual.js` sets `node.devOptional = !!(sw.devOptional || sw.dev || sw.optional)`,
        // while `rebuild.js` exports `npm_package_dev_optional: boolEnv(devOptional && !dev && !optional)`
        // and `shrinkwrap.js` omits `devOptional` from the lockfile when `dev || optional` holds.
        devOptional: Boolean(node.devOptional && !node.dev && !node.optional),
        subtree: sub.digest,
        config,
      },
      nodeModules,
      events: scriptEvents(node),
      graph: sub.nodes.map((n) => n.path),
      bins: options.binLinks === false ? [] : bins,
    });
  }
  return candidates.length > 0 ? candidates : null;
}

// The build cache while Arborist's `rebuild` runs on npm's path, for the `@npmcli/run-script`
// wrapper. `serve()` restores every candidate before `rebuild` runs any script, as the Fast-Path
// does; the wrapper then skips the install scripts of each folder in `hitDirs`. `save()` runs
// once, before the first workspace or link script and otherwise after `rebuild`, and saves a
// candidate only when every script planned for it ran and succeeded (`ran`) and nothing in its
// graph was trashed.
function extractHookBuildSession({ fs, path, candidates, worker, umask, trash, linkDirs }) {
  const requests = buildCacheRequests(fs, worker, umask);
  const byDir = new Map(candidates.map((entry) => [entry.dir, entry]));
  const hitDirs = new Set();
  const ran = new Map();
  let saved = null;
  return {
    hitDirs,
    linkDirs,
    // A restore moves its package's whole nested `node_modules`, which holds every candidate
    // nested below it. Each restore therefore starts after its ancestors' have finished, and
    // restores in disjoint trees run in parallel.
    async serve() {
      const started = [];
      const sorted = [...candidates].sort((a, b) => utf8Compare(a.dir, b.dir));
      for (const entry of sorted) {
        const waits = started
          .filter(([dir]) => entry.dir.startsWith(`${dir}${path.sep}`))
          .map(([, promise]) => promise);
        const promise = Promise.all(waits)
          .then(() => requests.restore(entry))
          .then((hit) => {
            if (hit) {
              hitDirs.add(entry.dir);
            }
          });
        started.push([entry.dir, promise]);
      }
      await Promise.all(started.map(([, promise]) => promise));
    },
    ran(dir, event) {
      if (byDir.has(dir)) {
        if (!ran.has(dir)) {
          ran.set(dir, new Set());
        }
        ran.get(dir).add(event);
      }
    },
    save() {
      if (!saved) {
        saved = Promise.all(
          candidates
            .filter(
              (entry) =>
                !hitDirs.has(entry.dir) &&
                entry.events.every((event) => ran.has(entry.dir) && ran.get(entry.dir).has(event)) &&
                !entry.graph.some((p) => trash.has(p)),
            )
            .map((entry) => requests.save(entry)),
        );
      }
      return saved;
    },
    // A hit whose scripts `rebuild` never asked to run means this hook's view of which scripts
    // npm runs disagrees with npm's. Logged, so a test catches it.
    checkHits() {
      for (const entry of candidates) {
        const asked = ran.get(entry.dir);
        if (hitDirs.has(entry.dir) && !entry.events.every((event) => asked && asked.has(event))) {
          debugLog(`build hit ${entry.location} without its scripts in npm's rebuild`);
        }
      }
    },
    report: requests.report,
  };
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

// npm's linked-tree `getKey` (`@npmcli/arborist/lib/arborist/isolated-reifier.js`) walks and hashes
// a node's whole dependency subtree each time `createIsolatedTree` calls it: once per external node,
// once per processed node, and once per dependency edge. The same subtree is hashed over and over,
// which keeps Node's main thread busy for seconds on a large linked project while downloads stall.
// `getKey` is module-local, so no wrapper reaches it: the hook loads a copy of the file whose
// `getKey` keeps each key until its inputs change, under the rules of ADR 0008. Each text below is
// npm's, byte for byte (npm 10.9.5-10.9.11 and 11.11.1-11.21.3, then npm 12.0.0-12.2.3).
const GETKEY_TEXT_NPM_11 = [
  "const getKey = (startNode) => {",
  "  const deps = []",
  "  const branch = []",
  "  depth({",
  "    tree: startNode,",
  "    getChildren: node => node.dependencies,",
  "    visit: node => {",
  "      branch.push(`${node.packageName}@${node.version}`)",
  "      deps.push(`${branch.join('->')}::${node.resolved}`)",
  "    },",
  "    leave: () => {",
  "      branch.pop()",
  "    },",
  "  })",
  "  deps.sort()",
  "  // TODO these replaces were originally to deal with node 14 not supporting base64url and likely don't need to happen anymore",
  "  // Changing this is a pretty significant breaking change, but removing parts of the hash increases collision possibilities (even if slight).",
  "  const hash = crypto.createHash('shake256', { outputLength: 16 })",
  "    .update(deps.join(','))",
  "    .digest('base64')",
  "    .replace(/\\+/g, '-')",
  "    .replace(/\\//g, '_')",
  "    .replace(/=+$/m, '')",
  "  return `${startNode.packageName}@${startNode.version}-${hash}`",
  "}",
].join('\n');
const GETKEY_TEXT_NPM_12 = [
  "const getKey = (startNode) => {",
  "  const deps = []",
  "  const branch = []",
  "  depth({",
  "    tree: startNode,",
  "    getChildren: node => node.dependencies,",
  "    visit: node => {",
  "      branch.push(`${node.packageName}@${node.version}`)",
  "      // a patch changes the materialized contents, so it must change the store key.",
  "      // the patch segment is only appended when present, so unpatched keys are unchanged.",
  "      const patch = node.patched ? `::patch:${node.patched.integrity}` : ''",
  "      deps.push(`${branch.join('->')}::${node.resolved}${patch}`)",
  "    },",
  "    leave: () => {",
  "      branch.pop()",
  "    },",
  "  })",
  "  deps.sort()",
  "  // TODO these replaces were originally to deal with node 14 not supporting base64url and likely don't need to happen anymore",
  "  // Changing this is a pretty significant breaking change, but removing parts of the hash increases collision possibilities (even if slight).",
  "  const hash = crypto.createHash('shake256', { outputLength: 16 })",
  "    .update(deps.join(','))",
  "    .digest('base64')",
  "    .replace(/\\+/g, '-')",
  "    .replace(/\\//g, '_')",
  "    .replace(/=+$/m, '')",
  "  // a patched entry gets a distinct, identifiable side-store key so unpatched consumers keep sharing the original",
  "  const patchSuffix = startNode.patched ? '+patch' : ''",
  "  return `${startNode.packageName}@${startNode.version}-${hash}${patchSuffix}`",
  "}",
].join('\n');
const GETKEY_TEXTS = [GETKEY_TEXT_NPM_11, GETKEY_TEXT_NPM_12];
const GETKEY_HEADER = 'const getKey = (startNode) => {';

const countOf = (source, text) => {
  let count = 0;
  for (let at = source.indexOf(text); at !== -1; at = source.indexOf(text, at + text.length)) {
    count += 1;
  }
  return count;
};

// npm's `getKey` with a cache that checks itself: the patched `isolated-reifier.js` gets this
// function's source appended, so it must use nothing else from the hook. `getKey`'s result is a
// function of the `packageName`, `version`, `resolved` and `patched` of every node reachable from
// `startNode`, and of each one's `dependencies` array, in order. A key is returned from the cache
// only when none of those changed since it was computed, whatever npm's other code does between
// calls. When any did, the cache is cleared and the key computed again, as npm would.
function npmReflinkCachedGetKey(startNode, compute) {
  const state =
    npmReflinkCachedGetKey.state ||
    (npmReflinkCachedGetKey.state = { keys: new WeakMap(), records: new WeakMap() });
  if (typeof startNode !== 'object' || startNode === null) {
    return compute(startNode);
  }
  // npm puts these in the key as strings. An object among them could change in place without the
  // comparison below seeing it, so such a graph isn't cached.
  const primitive = (value) =>
    value === null || (typeof value !== 'object' && typeof value !== 'function');
  // Every node reachable from `startNode`. A graph that isn't plain objects in arrays isn't cached.
  const nodes = [startNode];
  const seen = new Set(nodes);
  for (let i = 0; i < nodes.length; i += 1) {
    const node = nodes[i];
    if (
      !primitive(node.packageName) ||
      !primitive(node.version) ||
      !primitive(node.resolved) ||
      (node.patched && !primitive(node.patched.integrity))
    ) {
      return compute(startNode);
    }
    const deps = node.dependencies;
    if (deps === undefined || deps === null) {
      continue;
    }
    if (!Array.isArray(deps)) {
      return compute(startNode);
    }
    for (const dep of deps) {
      if (typeof dep !== 'object' || dep === null) {
        return compute(startNode);
      }
      if (!seen.has(dep)) {
        seen.add(dep);
        nodes.push(dep);
      }
    }
  }
  const unchanged = (record, node) => {
    const deps = node.dependencies;
    if (
      record.packageName !== node.packageName ||
      record.version !== node.version ||
      record.resolved !== node.resolved ||
      record.patched !== node.patched ||
      record.patchedIntegrity !== (node.patched ? node.patched.integrity : undefined) ||
      record.dependencies !== deps
    ) {
      return false;
    }
    if (!Array.isArray(deps)) {
      return true;
    }
    if (record.children.length !== deps.length) {
      return false;
    }
    for (let i = 0; i < deps.length; i += 1) {
      if (record.children[i] !== deps[i]) {
        return false;
      }
    }
    return true;
  };
  const cached = state.keys.get(startNode);
  let consistent = true;
  for (const node of nodes) {
    const record = state.records.get(node);
    if (record === undefined ? cached !== undefined : !unchanged(record, node)) {
      consistent = false;
      break;
    }
  }
  if (cached !== undefined && consistent) {
    return cached;
  }
  if (!consistent) {
    state.keys = new WeakMap();
    state.records = new WeakMap();
  }
  const key = compute(startNode);
  for (const node of nodes) {
    if (!state.records.has(node)) {
      const deps = node.dependencies;
      state.records.set(node, {
        packageName: node.packageName,
        version: node.version,
        resolved: node.resolved,
        patched: node.patched,
        patchedIntegrity: node.patched ? node.patched.integrity : undefined,
        dependencies: deps,
        children: Array.isArray(deps) ? deps.slice() : null,
      });
    }
  }
  state.keys.set(startNode, key);
  return key;
}

// `isolated-reifier.js` with the self-checking `getKey` cache, or `null` when `source` doesn't hold
// exactly one `getKey` text the hook knows. npm's function stays, renamed to
// `npmReflinkGetKeyUncached`, behind a `getKey` written on its first line, and the cache is
// appended after the last line, so every line number stays the same.
function patchIsolatedReifierSource(source) {
  if (typeof source !== 'string' || source.includes('npmReflink')) {
    return null;
  }
  const text = GETKEY_TEXTS.find((candidate) => countOf(source, candidate) === 1);
  if (!text) {
    return null;
  }
  const defAt = source.indexOf(text);
  const header =
    'const getKey = (startNode) => npmReflinkCachedGetKey(startNode, npmReflinkGetKeyUncached); ' +
    'const npmReflinkGetKeyUncached = (startNode) => {';
  return (
    source.slice(0, defAt) +
    header +
    text.slice(GETKEY_HEADER.length) +
    source.slice(defAt + text.length) +
    `\n${npmReflinkCachedGetKey.toString()}\n`
  );
}

// Puts the patched `isolated-reifier.js` in `require.cache` before the hook loads Arborist, whose
// `lib/arborist/index.js` requires it at once. Anything unexpected leaves `require.cache` alone,
// and Node loads npm's file.
function preloadIsolatedReifier(fs, path, npmDir) {
  let file;
  try {
    const arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    file = path.join(arboristLib, 'arborist', 'isolated-reifier.js');
  } catch (err) {
    debugLog(`getKey cache not applied: cannot resolve arborist (${err && err.message})`);
    return;
  }
  if (require.cache[file]) {
    debugLog('getKey cache not applied: isolated-reifier.js already loaded');
    return;
  }
  let patched = null;
  try {
    patched = patchIsolatedReifierSource(fs.readFileSync(file, 'utf8'));
  } catch (err) {
    debugLog(`getKey cache not applied: cannot read isolated-reifier.js (${err && err.message})`);
    return;
  }
  if (patched === null) {
    debugLog('getKey cache not applied: unsupported isolated-reifier.js');
    return;
  }
  const Module = require('node:module');
  const mod = new Module(file, null);
  mod.filename = file;
  mod.paths = Module._nodeModulePaths(path.dirname(file));
  require.cache[file] = mod;
  try {
    mod._compile(patched, file);
    mod.loaded = true;
  } catch (err) {
    delete require.cache[file];
    debugLog(`getKey cache not applied: ${err && err.message}`);
    return;
  }
  debugLog('getKey cache applied');
}

// Keywords after which a `/` starts a regular expression literal instead of a division.
const REGEX_AFTER_KEYWORDS = new Set([
  'await',
  'case',
  'delete',
  'do',
  'else',
  'in',
  'instanceof',
  'new',
  'of',
  'return',
  'throw',
  'typeof',
  'void',
  'yield',
]);

// Returns `source` with `//` and `/* */` comments removed (a multi-line block comment keeps its
// newlines) and trailing spaces trimmed from every line. Strings, templates and regular
// expressions are copied as-is, so a `//` inside one can't hide the code after it. Returns null
// when the source ends inside a string, template, regular expression, comment or open brace.
function stripJsComments(source) {
  const n = source.length;
  const special = /[/'"`{}]/g;
  const braces = [];
  let out = '';
  let i = 0;
  while (i < n) {
    special.lastIndex = i;
    const found = special.exec(source);
    if (!found) {
      out += source.slice(i);
      break;
    }
    out += source.slice(i, found.index);
    i = found.index;
    const c = source[i];
    const next = source[i + 1];
    if (c === '/' && next === '/') {
      const nl = source.indexOf('\n', i);
      i = nl === -1 ? n : nl;
    } else if (c === '/' && next === '*') {
      const close = source.indexOf('*/', i + 2);
      if (close === -1) {
        return null;
      }
      const comment = source.slice(i, close + 2);
      out += comment.includes('\n') ? comment.replace(/[^\n]/g, '') : ' ';
      i = close + 2;
    } else if (c === "'" || c === '"') {
      let j = i + 1;
      while (j < n && source[j] !== c) {
        if (source[j] === '\n') {
          return null;
        }
        j += source[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      out += source.slice(i, j + 1);
      i = j + 1;
    } else if (c === '`' || (c === '}' && braces[braces.length - 1] === '`')) {
      if (c === '}') {
        braces.pop();
      }
      let j = i + 1;
      while (j < n && source[j] !== '`' && !(source[j] === '$' && source[j + 1] === '{')) {
        j += source[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      if (source[j] === '`') {
        out += source.slice(i, j + 1);
        i = j + 1;
      } else {
        braces.push('`');
        out += source.slice(i, j + 2);
        i = j + 2;
      }
    } else if (c === '/' && regexMayStartAfter(out)) {
      let j = i + 1;
      let inClass = false;
      while (j < n && (inClass || source[j] !== '/')) {
        if (source[j] === '\n') {
          return null;
        }
        if (source[j] === '\\') {
          j += 1;
        } else if (source[j] === '[') {
          inClass = true;
        } else if (source[j] === ']') {
          inClass = false;
        }
        j += 1;
      }
      if (j >= n) {
        return null;
      }
      j += 1;
      while (j < n && /[a-z]/i.test(source[j])) {
        j += 1;
      }
      out += source.slice(i, j);
      i = j;
    } else {
      if (c === '{') {
        braces.push('{');
      } else if (c === '}' && braces.pop() !== '{') {
        return null;
      }
      out += c;
      i += 1;
    }
  }
  if (braces.length !== 0) {
    return null;
  }
  return out.replace(/[ \t]+$/gm, '');
}

// Whether a `/` after the code in `out` starts a regular expression rather than a division:
// after an operator, an opening bracket, a statement boundary or a keyword such as `return`.
function regexMayStartAfter(out) {
  let k = out.length - 1;
  while (k >= 0 && /\s/.test(out[k])) {
    k -= 1;
  }
  if (k < 0) {
    return true;
  }
  if (/[\w$#]/.test(out[k])) {
    let start = k;
    while (start > 0 && /[\w$#]/.test(out[start - 1])) {
      start -= 1;
    }
    return REGEX_AFTER_KEYWORDS.has(out.slice(start, k + 1));
  }
  return '(,=:[!&|?{};+-*%<>~^'.includes(out[k]);
}

// The body of the class method whose header line is `header`, which must appear exactly once,
// starting with the header's newline. npm's `reify.js` indents methods by two spaces, so the
// first `\n  }\n` after the header closes the body.
function reifyMethodSpan(code, header) {
  const start = code.indexOf(header);
  if (start === -1 || code.indexOf(header, start + 1) !== -1) {
    return null;
  }
  const bodyStart = start + header.length;
  const end = code.indexOf('\n  }\n', bodyStart - 1);
  if (end === -1) {
    return null;
  }
  return { start, end: end + '\n  }'.length, body: code.slice(bodyStart - 1, end) };
}

// Removes every match of `re` (global) from `text`; returns the rest and the match count.
function dropAll(text, re) {
  let count = 0;
  const rest = text.replace(re, () => {
    count += 1;
    return '';
  });
  return { rest, count };
}

// The block of the 4-space-indented statement whose opening line matches `guard` within a method
// body, up to its closing `\n    }` line (or `\n    } else {`). Returns null when absent.
function reifyStatementBlock(body, guard, close = '\n    }\n') {
  const m = guard.exec(body);
  if (!m) {
    return null;
  }
  const from = m.index + m[0].length;
  const end = body.indexOf(close, from - 1);
  if (end === -1) {
    return null;
  }
  return { start: m.index, end: end + close.length, block: body.slice(from, end) };
}

// Whether Arborist's `reify.js` only reads the root of `this.actualTree` during an unfiltered,
// non-global `install-strategy=linked` reify. The linked loadActual skip hands reify a root-only
// `actualTree`, so every `actualTree` reference in the whole file, comments aside, must be one
// of the sites audited on npm 10.9.11, 11.19.1, 11.21.3 and 12.2.3:
//   - `reify()` passes it to `#buildLinkedActualForDiff` inside `if (linked)`, and reads it in
//     the `filterSet.size && !linked` reconciliation block, which linked installs skip;
//   - after `this.actualTree = this.idealTree`, `reify()` reads only the ideal tree;
//   - `[_diffTrees]` reads it in the global block, under `!this.#linkedActualForDiff`, behind
//     `includeRootDeps` (false without workspace filters) and as the `Diff.calculate` fallback;
//   - `#buildLinkedActualForDiff` reads only root properties and replaces the children.
// Any other reference, in these methods or elsewhere, rejects: a new consumer would see only the
// root. The `#linkedActualForDiff` wrapper must also cover every diff, so its whole lifecycle is
// audited the same way: the class field, one build in `if (linked)` immediately before the diff
// and `#reifyPackages` (whose bundle and shrinkwrap reloads call `[_diffTrees]` again), one reset
// after them, a builder that always returns the wrapper, and read-only uses in `[_diffTrees]`.
// Every path to `[_diffTrees]` is closed too (`diffTreesCallersAudited`), so no helper can diff
// after the reset.
// npm 10.0.0 has no `#buildLinkedActualForDiff` and rejects. Read-only feature check; it does not
// patch Arborist's source.
function reifyIgnoresLinkedActualChildren(text) {
  if (typeof text !== 'string') {
    return false;
  }
  // Line endings don't change what the code does; accept a CRLF checkout too.
  const code = stripJsComments(text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text);
  if (code === null) {
    return false;
  }
  const reify = reifyMethodSpan(code, '\n  async reify (options = {}) {\n');
  const diffTrees = reifyMethodSpan(code, '\n  [_diffTrees] () {\n');
  const builder = reifyMethodSpan(
    code,
    '\n  #buildLinkedActualForDiff (idealTree, actualTree) {\n',
  );
  if (!reify || !diffTrees || !builder) {
    return false;
  }
  const spans = [reify, diffTrees, builder].sort((a, b) => a.start - b.start);
  if (spans[0].end > spans[1].start || spans[1].end > spans[2].start) {
    return false;
  }
  let outside = code.slice(0, spans[0].start);
  for (let k = 0; k < spans.length; k += 1) {
    outside += code.slice(spans[k].end, k + 1 < spans.length ? spans[k + 1].start : code.length);
  }
  if (
    /\bactualTree\b/.test(outside) ||
    !outsideKeepsLinkedLifecycle(outside) ||
    !diffTreesCallersAudited(code, { reify, diffTrees, builder })
  ) {
    return false;
  }
  return (
    reifyBodyReadsOnlyRoot(reify.body) &&
    diffTreesReadsOnlyRoot(diffTrees.body) &&
    builderReadsOnlyRoot(builder.body)
  );
}

// Whether `reify.js` `text` detaches every inert node right after it saves the lockfile, as npm 11
// and later do (`// clean inert`). npm 10.9 keeps them in the tree reify returns. Read-only
// feature check, like `reifyIgnoresLinkedActualChildren`.
function reifyDetachesInert(text) {
  if (typeof text !== 'string') {
    return false;
  }
  const code = text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text;
  return /\n {4}await this\[_saveIdealTree\]\(options\)\n(?: {4}\/\/ clean inert\n)? {4}for \(const node of this\.idealTree\.inventory\.values\(\)\) \{\n {6}if \(node\.inert\) \{\n {8}node\.parent = null\n {6}\}\n {4}\}\n/.test(
    code,
  );
}

// Whether `reify.js` `text` trashes each optional node whose engine or platform this machine
// doesn't match, with its optional set, and detaches the trash right after it saves the lockfile,
// as npm 10.9 does in place of marking those nodes inert. Read-only feature check.
function reifyTrashesSkippedOptional(text) {
  if (typeof text !== 'string') {
    return false;
  }
  const code = text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text;
  return (
    /\n {6}if \(node\.optional\) \{\n {8}checkEngine\(node\.package, npmVersion, nodeVersion, false\)\n {8}checkPlatform\(node\.package, false, \{ cpu, os, libc \}\)\n {6}\}\n/.test(
      code,
    ) &&
    /\n {4}await this\[_saveIdealTree\]\(options\)\n(?: {4}this\.#linkedActualForDiff = null\n)? {4}\/\/ clean up any trash that is still in the tree\n {4}for \(const path of this\[_trashList\]\) \{\n/.test(
      code,
    ) &&
    /\n {6}const set = optionalSet\(node\)\n {6}for \(node of set\) \{\n/.test(code)
  );
}

// Post-resolve Fast-Path Install: detaches from `tree` the nodes npm's reify leaves out of the
// tree it returns, right after it saves the lockfile: npm 11 and later detach every inert node
// (`reifyDetachesInert`). npm 10.9 trashes each optional node whose engine or platform this
// machine doesn't match (`[_reifyNode]`), with its optional set, and detaches the trash
// (`reifyTrashesSkippedOptional`). Neither is installed: the Fast-Path left them out too.
// `reifySource` is `reify.js`, `arboristLib` Arborist's `lib`, and `options` the Arborist's.
function postResolveDetachSkipped(tree, { reifySource, arboristLib, options, path }) {
  if (reifyDetachesInert(reifySource)) {
    for (const node of tree.inventory.values()) {
      if (node.inert) {
        node.parent = null;
      }
    }
    return;
  }
  if (!reifyTrashesSkippedOptional(reifySource)) {
    return;
  }
  const optionalSet = require(path.join(arboristLib, 'optional-set.js'));
  const { checkEngine, checkPlatform } = require(
    require.resolve('npm-install-checks', { paths: [path.join(arboristLib, 'arborist')] }),
  );
  const { npmVersion, nodeVersion, cpu, os, libc } = options;
  const trash = new Set();
  for (const node of tree.inventory.values()) {
    if (!node.optional || node.isProjectRoot) {
      continue;
    }
    try {
      checkEngine(node.package, npmVersion, nodeVersion, false);
      checkPlatform(node.package, false, { cpu, os, libc });
    } catch {
      for (const member of optionalSet(node)) {
        trash.add(member);
      }
    }
  }
  for (const node of trash) {
    if (node.root === tree) {
      node.parent = null;
    }
  }
}

// `linked` as npm 10.9 (no `!this.options.global &&`) and npm 11 and later define it in `reify()`.
const REIFY_LINKED_DEFINITION = new RegExp(
  String.raw`\n {4}const linked = (?:!this\.options\.global &&\s+)?` +
    String.raw`\(options\.installStrategy \|\| this\.options\.installStrategy\) === 'linked'\n`,
);

// npm's `if (linked) { ... }` block, statement for statement, followed directly by the diff and
// `#reifyPackages`: npm 10.9 logs a warning, npm 11 and later keep `isolatedTree` and the audit
// tree and wrap the diff in `try`. Comment-only lines are blank after `stripJsComments`. Any other
// statement (an early `return`, a reset of the wrapper) fails to match.
const REIFY_LINKED_BUILD_CALL = new RegExp(
  String.raw`\n {4}if \(linked\) \{\n\n*` +
    String.raw`(?: {6}log\.warn\('reify', 'The "linked" install strategy is EXPERIMENTAL and may contain bugs\.'\)\n)?` +
    String.raw` {6}this\.idealTree = await this\.createIsolatedTree\(\)\n` +
    String.raw`(?: {6}isolatedTree = this\.idealTree\n)?` +
    String.raw` {6}if \(this\.actualTree\) \{\n` +
    String.raw` {8}this\.#linkedActualForDiff = this\.#buildLinkedActualForDiff\(\n` +
    String.raw` {10}this\.idealTree, this\.actualTree\n {8}\)\n {6}\}\n\n*` +
    String.raw`(?: {6}this\.#linkedIdealForAudit = oldTree\n)?` +
    String.raw` {4}\}\n(?: {4}try \{\n {6}| {4})await this\[_diffTrees\]\(\)\n` +
    String.raw` {4,6}await this(?:\.#reifyPackages|\[_reifyPackages\])\(\)\n`,
  'g',
);

// The wrapper's class field: outside `reify()`, `[_diffTrees]` and `#buildLinkedActualForDiff`,
// it is the only text naming `#linkedActualForDiff`.
const REIFY_LINKED_FIELD = '\n  #linkedActualForDiff = null\n';

function outsideKeepsLinkedLifecycle(outside) {
  const at = outside.indexOf(REIFY_LINKED_FIELD);
  if (at === -1 || outside.indexOf(REIFY_LINKED_FIELD, at + 1) !== -1) {
    return false;
  }
  const rest = outside.slice(0, at) + outside.slice(at + REIFY_LINKED_FIELD.length - 1);
  return !/#linkedActualForDiff\b/.test(rest);
}

// `#reifyPackages` as npm 11 and later (private) and npm 10.9 (a symbol method) declare it.
const REIFY_PACKAGES_HEADERS = [
  '\n  async #reifyPackages () {\n',
  '\n  async [_reifyPackages] () {\n',
];
const REIFY_BUNDLES_RELOAD_HEADER = '\n  [_loadBundlesAndUpdateTrees] (depth = 0, bundlesByDepth) {\n';
const REIFY_SHRINKWRAPS_RELOAD_HEADER = '\n  [_loadShrinkwrapsAndUpdateTrees] () {\n';

// Whether `at` falls inside `span`, its header included.
function withinSpan(span, at) {
  return span !== null && at > span.start && at < span.end;
}

// Blanks every `const _<name> = Symbol('<name>')` (or `Symbol.for`) declaration in `code`,
// keeping offsets, then checks that the string `'<name>'` appears nowhere else (so no
// `this[Symbol.for('<name>')]()` reaches the method around the audit) and that each use of the
// identifier (`_<name>`, or `#<name>` when `private`) passes `allowed(at)`. Returns the number
// of declarations, or -1 when a use is not allowed.
function auditReifySymbolUses(code, name, allowed, { private: isPrivate = false } = {}) {
  let declarations = 0;
  const blanked = code.replace(
    new RegExp(String.raw`\nconst _${name} = Symbol(?:\.for)?\((['"])${name}\1\)\n`, 'g'),
    (decl) => {
      declarations += 1;
      return decl.replace(/[^\n]/g, ' ');
    },
  );
  if (new RegExp(String.raw`(['"\x60])${name}\1`).test(blanked)) {
    return -1;
  }
  const uses = isPrivate
    ? new RegExp(String.raw`#${name}\b|\b_${name}\b`, 'g')
    : new RegExp(String.raw`\b_${name}\b`, 'g');
  for (const m of blanked.matchAll(uses)) {
    if (!allowed(m.index)) {
      return -1;
    }
  }
  return declarations;
}

// `[_diffTrees]` must run only while the `#linkedActualForDiff` wrapper is set, so the whole call
// graph that reaches it in `reify.js` is closed:
//   - `_diffTrees`: its symbol, its header, the one call in `reify()` (checked by
//     `reifyBodyReadsOnlyRoot`), and a plain `this[_diffTrees]()` in a reload;
//   - `_loadBundlesAndUpdateTrees` and `_loadShrinkwrapsAndUpdateTrees` (npm 12 has no shrinkwrap
//     reload): their symbol, their own method (header and recursive calls), and one entry of the
//     `steps` list in `#reifyPackages`;
//   - `#reifyPackages` (`[_reifyPackages]` on npm 10.9): its symbol, its header, and the one call
//     in `reify()`, which `REIFY_LINKED_BUILD_CALL` pins before the wrapper reset.
// No other method, at any call depth, names one of these, so none can diff after the reset.
function diffTreesCallersAudited(code, { reify, diffTrees, builder }) {
  const packagesHeaders = REIFY_PACKAGES_HEADERS.filter((h) => code.includes(h));
  if (packagesHeaders.length !== 1) {
    return false;
  }
  const packagesHeader = packagesHeaders[0];
  const packages = reifyMethodSpan(code, packagesHeader);
  const bundles = reifyMethodSpan(code, REIFY_BUNDLES_RELOAD_HEADER);
  const hasShrinkwraps = /loadShrinkwrapsAndUpdateTrees/.test(code);
  const shrinkwraps = hasShrinkwraps
    ? reifyMethodSpan(code, REIFY_SHRINKWRAPS_RELOAD_HEADER)
    : null;
  if (!packages || !bundles || (hasShrinkwraps && !shrinkwraps)) {
    return false;
  }
  const spans = [reify, diffTrees, builder, packages, bundles, shrinkwraps]
    .filter(Boolean)
    .sort((a, b) => a.start - b.start);
  for (let k = 1; k < spans.length; k += 1) {
    if (spans[k - 1].end > spans[k].start) {
      return false;
    }
  }
  const reloads = [bundles, shrinkwraps];
  const diffUses = auditReifySymbolUses(
    code,
    'diffTrees',
    (at) =>
      at === diffTrees.start + '\n  ['.length ||
      withinSpan(reify, at) ||
      (code.slice(at - 'this['.length, at + '_diffTrees]()'.length) === 'this[_diffTrees]()' &&
        reloads.some((span) => withinSpan(span, at))),
  );
  // A reload is a `steps` entry of `#reifyPackages`, which awaits each step in turn.
  const reloadAllowed = (span, name) => (at) =>
    withinSpan(span, at) ||
    (withinSpan(packages, at) &&
      code.slice(at - '\n        '.length, at + name.length + ',\n'.length) ===
        `\n        ${name},\n`);
  const bundleUses = auditReifySymbolUses(
    code,
    'loadBundlesAndUpdateTrees',
    reloadAllowed(bundles, '_loadBundlesAndUpdateTrees'),
  );
  const shrinkwrapUses = auditReifySymbolUses(
    code,
    'loadShrinkwrapsAndUpdateTrees',
    reloadAllowed(shrinkwraps, '_loadShrinkwrapsAndUpdateTrees'),
  );
  const packagesNameAt = packages.start + packagesHeader.indexOf('ifyPackages') - '_re'.length;
  const packagesUses = auditReifySymbolUses(
    code,
    'reifyPackages',
    (at) => at === packagesNameAt || withinSpan(reify, at),
    { private: true },
  );
  const reifyCalls = [...reify.body.matchAll(/#reifyPackages\b|\b_reifyPackages\b/g)].length;
  return (
    diffUses === 1 &&
    bundleUses === 1 &&
    shrinkwrapUses === (hasShrinkwraps ? 1 : 0) &&
    packagesUses === (packagesHeader.includes('[_reifyPackages]') ? 1 : 0) &&
    reifyCalls === 1
  );
}

// npm's `[_diffTrees]` definition of `includeRootDeps`: false unless `--workspaces=false` or a
// workspace filter with `--include-workspace-root`.
const DIFF_TREES_INCLUDE_ROOT_DEPS = [
  '',
  '    const includeWorkspaces = this.options.workspacesEnabled',
  '    const includeRootDeps = !includeWorkspaces',
  '      || this.options.includeWorkspaceRoot && this.options.workspaces.length > 0',
  '',
].join('\n');

function reifyBodyReadsOnlyRoot(body) {
  if (!REIFY_LINKED_DEFINITION.test(body)) {
    return false;
  }
  const assign = '\n    this.actualTree = this.idealTree\n';
  const at = body.indexOf(assign);
  if (at === -1 || body.indexOf(assign, at + 1) !== -1) {
    return false;
  }
  let before = body.slice(0, at);
  const after = body.slice(at + assign.length);

  // The wrapper must replace `actualTree` for every linked install, directly before the diff and
  // `#reifyPackages`, and be cleared only after both. The build and the reset are the only uses.
  const builds = [...before.matchAll(REIFY_LINKED_BUILD_CALL)];
  const diffCalls = [...body.matchAll(/\b_diffTrees\b/g)];
  if (builds.length !== 1 || diffCalls.length !== 1) {
    return false;
  }
  const buildEnd = builds[0].index + builds[0][0].length;
  if (diffCalls[0].index < builds[0].index || diffCalls[0].index >= buildEnd) {
    return false;
  }
  const resets = [...body.matchAll(/\n {4,6}this\.#linkedActualForDiff = null\n/g)];
  const uses = [...body.matchAll(/#linkedActualForDiff\b/g)];
  if (resets.length !== 1 || resets[0].index < buildEnd - 1 || uses.length !== 2) {
    return false;
  }
  before = before.slice(0, builds[0].index) + before.slice(buildEnd);

  const reconcile = reifyStatementBlock(
    before,
    /\n {4}if \(this\.diff && this\.diff\.filterSet\.size && !linked\) \{\n/,
  );
  if (reconcile) {
    let block = reconcile.block;
    block = dropAll(block, /\bthis\.actualTree\.inventory\.get\(loc\)/g).rest;
    block = dropAll(block, /\bthis\.actualTree\.inventory\.entries\(\)/g).rest;
    if (/\bactualTree\b/.test(block)) {
      return false;
    }
    before = before.slice(0, reconcile.start) + before.slice(reconcile.end);
  }
  if (/\bactualTree\b/.test(before)) {
    return false;
  }

  let rest = after;
  rest = dropAll(rest, /\bthis\.actualTree\.meta\.save\(\)/g).rest;
  rest = dropAll(rest, /\bthis\.actualTree\.target\b/g).rest;
  rest = dropAll(rest, /\btreeCheck\(this\.actualTree\)/g).rest;
  return !/\bactualTree\b/.test(rest);
}

function diffTreesReadsOnlyRoot(body) {
  // Every use of the wrapper is one of the audited reads below; an assignment rejects.
  const wrapperUses = [...body.matchAll(/#linkedActualForDiff\b/g)].length;
  let rest = body;
  const global = reifyStatementBlock(
    rest,
    /\n {4}if \(this\.options\.global && this\.explicitRequests\.size\) \{\n/,
    '\n    } else {\n',
  );
  if (global) {
    let block = global.block;
    block = dropAll(block, /\bconst actualTree = this\.actualTree\.target\n/g).rest;
    block = dropAll(block, /\bactualTree\.children\.get\(name\)/g).rest;
    if (/\bactualTree\b/.test(block)) {
      return false;
    }
    rest = rest.slice(0, global.start) + rest.slice(global.end);
  }
  const fallback = dropAll(rest, /\bactual: this\.#linkedActualForDiff \|\| this\.actualTree,/g);
  if (fallback.count !== 1) {
    return false;
  }
  const guard = dropAll(
    fallback.rest,
    /\bif \(!this\.#linkedActualForDiff\) \{\n\s*const actual = this\.actualTree\.children\.get\(ws\)\n/g,
  );
  const trees = dropAll(
    guard.rest,
    /\bconst trees = this\.#linkedActualForDiff \? \[this\.idealTree\] : \[this\.idealTree, this\.actualTree\]\n/g,
  );
  if (wrapperUses !== fallback.count + guard.count + trees.count) {
    return false;
  }
  rest = trees.rest;
  // npm 10.9 reads the actual root's edges whenever `includeRootDeps`, which is false for an
  // install without `--workspaces=false` or a workspace filter.
  if (body.includes(DIFF_TREES_INCLUDE_ROOT_DEPS)) {
    rest = dropAll(
      rest,
      /\n {6}if \(includeRootDeps\) \{\n\s*for \(const tree of \[this\.idealTree, this\.actualTree\]\) \{\n/g,
    ).rest;
  }
  return !/\bactualTree\b/.test(rest) && !/#linkedActualForDiff\b/.test(rest);
}

function builderReadsOnlyRoot(body) {
  // The builder must always hand back the wrapper it built: a falsy result would expose the
  // root-only `actualTree` to `Diff.calculate`.
  if (
    /#linkedActualForDiff\b/.test(body) ||
    [...body.matchAll(/\breturn\b/g)].length !== 1 ||
    !body.endsWith('\n    return wrapper')
  ) {
    return false;
  }
  for (const m of body.matchAll(/\bwrapper\s*=(?!=)/g)) {
    const value = body.slice(m.index + m[0].length);
    if (!/^ new Isolated(?:Link|Node)\(actualTree\)\n/.test(value)) {
      return false;
    }
  }
  if (
    !body.includes('const combined = new Map()') ||
    !body.includes('for (const child of idealTree.children.values())') ||
    !body.includes('wrapper.children = combined') ||
    !body.includes('wrapper.fsChildren = new Set()')
  ) {
    return false;
  }
  // Remove each use the root-only tree satisfies. Any other use of `actualTree` (a destructure,
  // a call, `?.`, `[...]`, a deeper property such as `actualTree.inventory.values()`) rejects.
  const rest = body
    .replace(/\bactualTree\.children\.get\.bind\(actualTree\.children\)/g, '')
    .replace(/\bnew Isolated(?:Link|Node)\(actualTree\)/g, '')
    .replace(
      /\bactualTree\.(?:isLink|binPaths|edgesOut|integrity|inventory)\b(?!\s*(?:\??\.|\[|\())/g,
      '',
    );
  return rest !== body && !/\bactualTree\b/.test(rest);
}

// Whether an `Arborist.prototype.reify(options)` call is an unfiltered local `linked` install
// whose `loadActual()` tree children will be discarded by `#buildLinkedActualForDiff`.
function canSkipLinkedLoadActual(arb, options = {}) {
  if (!arb || typeof arb !== 'object') {
    return false;
  }
  const base = arb.options && typeof arb.options === 'object' ? arb.options : {};
  const call = options && typeof options === 'object' ? options : {};
  if (base.global || call.global) {
    return false;
  }
  const strategy = call.installStrategy || base.installStrategy;
  if (strategy !== 'linked') {
    return false;
  }
  if (base.packageLockOnly || call.packageLockOnly) {
    return false;
  }
  if (
    base.workspacesEnabled === false ||
    call.workspacesEnabled === false ||
    (Array.isArray(base.workspaces) && base.workspaces.length > 0) ||
    (Array.isArray(call.workspaces) && call.workspaces.length > 0)
  ) {
    return false;
  }
  if (arb.actualTree) {
    return false;
  }
  return typeof arb.path === 'string' && arb.path.length > 0;
}

function isPlainJsonObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

// Post-resolve Fast-Path Install (#146): why it can't take this `Arborist.prototype.reify(options)`
// call, checked before anything resolves, or `null`. It takes a bare local `npm install` or
// `npm ci` only: whatever else reify does there (saving `package.json` for named or removed
// packages, filtering workspaces, printing each change of the diff) stays npm's. `npm ci` has
// resolved and validated its lockfile and emptied `node_modules` by the time it calls reify.
// `env` is npm's environment, where npm exports `npm_command` and each non-default config as
// `npm_config_<key>`.
function postResolveOptionsDecline(arb, options = {}, env = process.env) {
  if (!arb || typeof arb !== 'object' || typeof arb.path !== 'string' || arb.path === '') {
    return 'no project path';
  }
  const base = isPlainJsonObject(arb.options) ? arb.options : {};
  const call = isPlainJsonObject(options) ? options : {};
  const opts = { ...base, ...call };
  const named = (value) => (Array.isArray(value) ? value.length > 0 : Boolean(value));
  if (env.npm_command !== 'install' && env.npm_command !== 'ci') {
    return `npm ${env.npm_command || 'without a command'}`;
  }
  if (opts.global) {
    return 'global install';
  }
  if (opts.dryRun) {
    return 'dry run';
  }
  if (opts.packageLockOnly) {
    return 'package-lock-only';
  }
  if (named(call.add)) {
    return 'packages named on the command line';
  }
  if (named(call.rm)) {
    return 'packages removed';
  }
  if (opts.update) {
    return 'update';
  }
  if (opts.workspacesEnabled === false || named(opts.workspaces)) {
    return 'workspace filter';
  }
  // `reify-output.js` prints each change's name and version with these.
  if (opts.json || env.npm_config_json === 'true') {
    return 'json output';
  }
  if (env.npm_config_long === 'true') {
    return 'long output';
  }
  if (arb.actualTree) {
    return 'actual tree already loaded';
  }
  return null;
}

// Post-resolve Fast-Path Install: why it can't install `tree`, the ideal tree Arborist resolved
// for `arb`, or `null`. Each check is something reify would do with the tree that the Fast-Path
// doesn't: save `package.json` (explicit requests, `npm update`), trash nodes, write
// `npm-shrinkwrap.json`, record manifest extensions or patches (whose lockfile upgrade warns
// when serialized), skip an optional dependency that failed to load (inert with everything only
// it depends on), extract a package to read bundled dependencies the lockfile lacks
// (`[_loadBundlesAndUpdateTrees]`), or run the root's `dependencies` scripts. The nodes inert
// because this platform or engine can't install them go to the Fast-Path, which checks that its
// plan leaves out the same ones (`postResolveTreeFacts`).
function postResolveTreeDecline(arb, tree, { ignoreScripts = false } = {}) {
  if (!tree || !tree.inventory || !tree.meta || !tree.package) {
    return 'no ideal tree';
  }
  if (arb.explicitRequests && arb.explicitRequests.size > 0) {
    return 'explicit requests';
  }
  for (const name of ['resolvedAdd', 'updateNames']) {
    const list = arb[Symbol.for(name)];
    if (Array.isArray(list) && list.length > 0) {
      return name;
    }
  }
  if (arb[Symbol.for('updateAll')]) {
    return 'updateAll';
  }
  const trash = arb[Symbol.for('trashList')];
  if (trash && trash.size > 0) {
    return 'trash list';
  }
  const { meta } = tree;
  if (typeof meta.filename !== 'string' || !/(^|[\\/])package-lock\.json$/.test(meta.filename)) {
    return `lockfile ${meta.filename}`;
  }
  if (meta.packageExtensionsHash || meta.npmExtensionHash) {
    return 'manifest extensions';
  }
  const scripts = isPlainJsonObject(tree.package.scripts) ? tree.package.scripts : {};
  if (
    !ignoreScripts &&
    ['predependencies', 'dependencies', 'postdependencies'].some((event) =>
      Object.hasOwn(scripts, event),
    )
  ) {
    return 'root dependencies scripts';
  }
  for (const node of tree.inventory.values()) {
    // `[_pruneFailedOptional]` keeps an optional node whose manifest failed to load, with its
    // `errors`, and makes it inert: its lockfile entry is no package the Fast-Path can install.
    if (Array.isArray(node.errors) && node.errors.length > 0) {
      return `failed to load ${node.location}`;
    }
    if (node.patched || node.packageExtensionsApplied || node.npmExtensionApplied) {
      return `extended ${node.location}`;
    }
    // `diff.js` treats an inert node as absent, so reify never unpacks it to read its bundle.
    const bundled = node.package && node.package.bundleDependencies;
    if (!node.isProjectRoot && !node.inert && bundled && bundled.length) {
      let loaded = false;
      for (const child of node.children.values()) {
        if (child.inBundle) {
          loaded = true;
          break;
        }
      }
      if (!loaded) {
        return `bundled dependencies of ${node.location}`;
      }
    }
  }
  return null;
}

// Post-resolve Fast-Path Install: what the `fast-path` run learns about `tree` beyond the
// lockfile, by lockfile location. `inert` lists the nodes reify skips, which the run's plan must
// leave out too. Under `install-strategy=linked`, `manifestIntegrity` maps each node whose
// manifest carries `_integrity` (Arborist resolved it from a packument rather than loading it
// from the lockfile) to it: `#saveLinkedHiddenLockfile` records a store package's `integrity`
// only from there. `depOrder` (also `linked` only, and only when not empty) maps each node whose
// dependency maps are in another key order than the lockfile saves them (a packument's manifest
// keeps its publisher's order) to that order (`postResolveDepOrder`). `flaggedInstallScript`
// (also `linked` only, and only when not empty) lists the nodes whose package itself carries
// `hasInstallScript` (one Arborist loaded from the lockfile): reify reads every other store
// package's scripts back from its unpacked `package.json`, so the Fast-Path takes the flag from
// there instead of from the lockfile, which also counts a manifest's `scripts`.
function postResolveTreeFacts(tree, { linked = false } = {}) {
  const inert = [];
  const manifestIntegrity = {};
  const depOrder = {};
  const flaggedInstallScript = [];
  const compareKeys = linked ? lockfileKeyCompare(tree) : null;
  for (const node of tree.inventory.values()) {
    if (node === tree || node.isProjectRoot) {
      continue;
    }
    const location = node.location.replace(/\\/g, '/');
    if (node.inert) {
      inert.push(location);
    }
    const integrity = !node.isLink && node.package && node.package._integrity;
    if (linked && typeof integrity === 'string' && integrity) {
      manifestIntegrity[location] = integrity;
    }
    const order = linked && !node.isLink && !node.isWorkspace && postResolveDepOrder(node, compareKeys);
    if (order) {
      depOrder[location] = order;
    }
    if (linked && !node.isLink && !node.isWorkspace && node.package && node.package.hasInstallScript) {
      flaggedInstallScript.push(location);
    }
  }
  if (!linked) {
    return { inert };
  }
  const facts = { manifestIntegrity, inert };
  if (Object.keys(depOrder).length > 0) {
    facts.depOrder = depOrder;
  }
  if (flaggedInstallScript.length > 0) {
    facts.flaggedInstallScript = flaggedInstallScript;
  }
  return facts;
}

// The dependency maps of a node whose `edgesOut` order the store key of an
// `install-strategy=linked` package follows (`isolated-reifier.js` `getKey` walks them depth
// first, visiting each package once).
const POST_RESOLVE_DEP_ORDER_FIELDS = [
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'peerDependenciesMeta',
];

// How `json-stringify-nice` orders the keys of an object in the lockfile `tree.meta` saves: the
// `Shrinkwrap.keyOrder` keys first, in that order, then the rest by `localeCompare(b, 'en')`.
// The dependency maps hold values of one kind, so the object-or-not grouping never applies.
function lockfileKeyCompare(tree) {
  const Shrinkwrap = tree && tree.meta && tree.meta.constructor;
  const prefKeys = Shrinkwrap && Array.isArray(Shrinkwrap.keyOrder) ? Shrinkwrap.keyOrder : [];
  const collator = new Intl.Collator('en');
  return (a, b) => {
    const ia = prefKeys.indexOf(a);
    const ib = prefKeys.indexOf(b);
    if (ia !== -1 || ib !== -1) {
      return ia === -1 ? 1 : ib === -1 ? -1 : ia - ib;
    }
    return collator.compare(a, b);
  };
}

// The key order of `node.package`'s dependency maps when any of them differs from the order the
// lockfile saves (`compareKeys`), or `null`. Arborist builds a node it loads from the lockfile
// from the saved, sorted maps, and keeps the manifest's own order for a node it resolves from a
// packument (`form-data@4.0.7` lists `hasown` before `asynckit`).
function postResolveDepOrder(node, compareKeys) {
  const pkg = node && node.package;
  if (!isPlainJsonObject(pkg)) {
    return null;
  }
  let differs = false;
  const order = {};
  for (const field of POST_RESOLVE_DEP_ORDER_FIELDS) {
    const map = pkg[field];
    if (!isPlainJsonObject(map)) {
      continue;
    }
    const keys = Object.keys(map);
    if (keys.length === 0) {
      continue;
    }
    order[field] = keys;
    for (let i = 1; i < keys.length && !differs; i++) {
      differs = compareKeys(keys[i - 1], keys[i]) > 0;
    }
  }
  return differs ? order : null;
}

// Post-resolve Fast-Path Install declined after it started the quick audit of `tree` (`audit`,
// from `AuditReport.load`): reify's `[_submitQuickAudit]` audits that same tree with the same
// options next (`this.idealTree`, or under `install-strategy=linked` the tree it keeps for the
// audit), so its next `AuditReport.load` of `tree` returns `audit` instead of auditing again. A
// workspace filter (`options.filterSet`) would audit less, but the post-resolve Fast-Path never
// takes one.
function handOffQuickAudit(AuditReport, tree, audit) {
  const load = AuditReport.load;
  AuditReport.load = function loadOnce(auditTree, options) {
    if (auditTree !== tree || (options && options.filterSet)) {
      return load.apply(this, arguments);
    }
    AuditReport.load = load;
    return audit;
  };
}

// Post-resolve Fast-Path Install, `hoisted`: reify's `[_build]` links the bins of every package it
// adds or replaces, and `bin-links` normalizes each one's `node.package.bin` in place
// (`link-bins.js`), which the lockfile Arborist saves then records. The Fast-Path linked the
// same packages (`result.diff`), so their nodes get the same normalization before
// `tree.meta.save()`. Under `install-strategy=linked`, npm links copies of the nodes, and the
// lockfile keeps every `bin` as it is. `normalize` is `npm-normalize-package-bin`.
// Returns whether any `bin` changed, which the lockfile records.
function postResolveNormalizeBins(result, tree, normalize) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  let changed = false;
  for (const key of ['added', 'changed']) {
    const locations = Array.isArray(lists[key]) ? lists[key] : [];
    for (const location of locations) {
      const node = typeof location === 'string' ? tree.inventory.get(location) : null;
      // `rebuild.js` queues a node whose package has a `bin`, and `bin-links` links nothing
      // (and changes nothing) for a top node.
      if (!node || node.isLink || node.isTop || !node.package || !node.package.bin) {
        continue;
      }
      const before = JSON.stringify(node.package.bin);
      normalize(node.package);
      if (JSON.stringify(node.package.bin) !== before) {
        changed = true;
      }
    }
  }
  return changed;
}

// `Shrinkwrap#save(options)`, given `text`, which `toString(options)` returned for the tree as it
// is now. `save` serializes the tree again with `this.toString(options)`: this hands it `text`
// for that one call, and keeps the rest of `save` (the conversion warning, the file write, the
// `yarn.lock`). `toString` committed the same tree to `data` when it made `text`.
function saveLockfileText(meta, options, text) {
  if (typeof text !== 'string' || Object.hasOwn(meta, 'toString')) {
    return meta.save(options);
  }
  Object.defineProperty(meta, 'toString', {
    configurable: true,
    writable: true,
    value(opts) {
      delete meta.toString;
      return opts === options ? text : meta.toString(opts);
    },
  });
  try {
    return meta.save(options);
  } finally {
    if (Object.hasOwn(meta, 'toString')) {
      delete meta.toString;
    }
  }
}

// Post-resolve Fast-Path Install: the hook's side of the run's publication grant, which works
// like the prefetch session's. The run asks before it first changes `node_modules`
// (`{"notice":"publishing"}`) and waits for the answer. `ask()` grants (`grant()`) unless the run
// was withdrawn: it clears the timer first, so from then on nothing ends the run. `withdraw()`
// (or the timeout, through `refuse()`) ends a run that hasn't been granted, which then can't
// have changed anything. Each returns whether the run is granted (`ask`) or withdrawn.
function postResolveGrant({ timeout, grant, refuse, timers = { setTimeout, clearTimeout } }) {
  let granted = false;
  let withdrawn = false;
  let timedOut = false;
  const timer = timers.setTimeout(() => {
    timedOut = true;
    if (!granted && !withdrawn) {
      withdrawn = true;
      refuse();
    }
  }, timeout);
  return {
    get granted() {
      return granted;
    },
    get timedOut() {
      return timedOut;
    },
    ask() {
      if (!granted && !withdrawn) {
        timers.clearTimeout(timer);
        granted = true;
        grant();
      }
      return granted;
    },
    withdraw() {
      timers.clearTimeout(timer);
      if (!granted) {
        withdrawn = true;
      }
      return withdrawn;
    },
  };
}

// Post-resolve Fast-Path Install: the diff npm's `reify-output.js` (and the install UI) reads
// after reify, built from the locations the `fast-path` answer `result` lists as added, changed
// and removed, so npm counts exactly the answer's `added`, `changed` and `removed`. Each added or
// changed entry's `ideal` is the node of `tree` (now npm's actual tree) at that location. A
// linked store package (`node_modules/.store/<name>@<version>-<hash>/node_modules/<name>`) maps to
// a node of the same package in `tree`, which npm 11 and 12 both count.
function postResolveDiff(result, tree) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  const list = (key) =>
    Array.isArray(lists[key]) ? lists[key].filter((loc) => typeof loc === 'string') : [];
  const nameOf = (loc) => {
    const at = loc.lastIndexOf('node_modules/');
    return at === -1 ? loc : loc.slice(at + 'node_modules/'.length);
  };
  let byName = null;
  const nodeFor = (loc) => {
    const node = tree.inventory.get(loc);
    if (node) {
      return node;
    }
    const name = nameOf(loc);
    if (!byName) {
      byName = new Map();
      for (const candidate of tree.inventory.values()) {
        if (!candidate.isProjectRoot && !candidate.isLink && candidate.packageName) {
          const same = byName.get(candidate.packageName);
          if (same) {
            same.push(candidate);
          } else {
            byName.set(candidate.packageName, [candidate]);
          }
        }
      }
    }
    const store = /(?:^|\/)node_modules\/\.store\/([^/]+)\/node_modules\//.exec(loc);
    const key = store ? store[1] : '';
    const same = byName.get(name) || [];
    const exact = same.find((candidate) => key.startsWith(`${name}@${candidate.version}-`));
    return (
      exact ||
      same[0] || {
        name,
        packageName: name,
        location: loc,
        path: `${tree.path}/${loc}`,
        isLink: false,
        isInStore: true,
        package: {},
      }
    );
  };
  const left = (loc) => ({
    name: nameOf(loc),
    location: loc,
    path: `${tree.path}/${loc}`,
    package: {},
  });
  const entry = (action, ideal, actual) => ({ action, ideal, actual, children: [] });
  const children = [
    ...list('added').map((loc) => entry('ADD', nodeFor(loc), null)),
    ...list('changed').map((loc) => entry('CHANGE', nodeFor(loc), left(loc))),
    ...list('removed').map((loc) => entry('REMOVE', null, left(loc))),
  ];
  return {
    action: null,
    ideal: tree,
    actual: tree,
    children,
    leaves: children.slice(),
    unchanged: [],
    removed: children.filter((d) => d.action === 'REMOVE').map((d) => d.actual),
    filterSet: new Set(),
  };
}

// A `resolved` that is already a normalized relative path: `/`-separated segments that are not
// empty, `.` or `..` and hold no `\` or `:`. Arborist's `relpath(root, resolve(root, resolved))`
// returns such a string unchanged on POSIX and Windows.
const CANONICAL_RELATIVE_LOCATION =
  /^(?!\.\.?(?:\/|$))[^/\\:]+(?:\/(?!\.\.?(?:\/|$))[^/\\:]+)*$/;

// The dependency maps Arborist's `Node` turns into `Edge`s.
const LOCKFILE_EDGE_FIELDS = [
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'devDependencies',
];

// `Object.prototype` member names. npm reads lockfile maps with plain lookups (`accepts[name]`,
// `meta.optional`), so such a key either resolves to an inherited function or shadows one, and an
// own `toString` or `valueOf` makes the object throw wherever npm turns it into a string.
const OBJECT_PROTOTYPE_KEYS = new Set(Object.getOwnPropertyNames(Object.prototype));

function isStringArray(value) {
  if (!Array.isArray(value)) {
    return false;
  }
  for (const item of value) {
    if (typeof item !== 'string') {
      return false;
    }
  }
  return true;
}

// A plain object of string values, none keyed by an `Object.prototype` member name.
function isStringMap(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if (OBJECT_PROTOTYPE_KEYS.has(key) || typeof value[key] !== 'string') {
      return false;
    }
  }
  return true;
}

// Whether `value` (a parsed JSON value) has no `Object.prototype` member name as an object key
// anywhere inside it. Used for manifest metadata fields that npm copies verbatim without reading.
function hasNoProtoKeys(value) {
  if (value === null || typeof value !== 'object') {
    return true;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      if (!hasNoProtoKeys(item)) {
        return false;
      }
    }
    return true;
  }
  for (const key of Object.keys(value)) {
    if (OBJECT_PROTOTYPE_KEYS.has(key) || !hasNoProtoKeys(value[key])) {
      return false;
    }
  }
  return true;
}

// `license` and `funding` as `metaFieldFromPkg` copies them from a manifest: a string, an object
// (such as `{ type, url }`, possibly with extra manifest fields), or a list of either.
function isStringOrSafeObjectList(value) {
  if (typeof value === 'string' || (isPlainJsonObject(value) && hasNoProtoKeys(value))) {
    return true;
  }
  if (!Array.isArray(value)) {
    return false;
  }
  for (const item of value) {
    if (typeof item !== 'string' && !(isPlainJsonObject(item) && hasNoProtoKeys(item))) {
      return false;
    }
  }
  return true;
}

// `{ [peer]: { optional?: boolean, ... } }`: npm copies `peerDependenciesMeta` verbatim from
// manifests (preserving extra fields such as `reason`), and Arborist only reads `meta.optional`.
function isPeerDependenciesMeta(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const name of Object.keys(value)) {
    const meta = value[name];
    if (OBJECT_PROTOTYPE_KEYS.has(name) || !isPlainJsonObject(meta)) {
      return false;
    }
    if (meta.optional !== undefined && typeof meta.optional !== 'boolean') {
      return false;
    }
    if (!hasNoProtoKeys(meta)) {
      return false;
    }
  }
  return true;
}

// A workspace pattern list, or `{ packages, ... }` (`@npmcli/map-workspaces` reads `packages` and
// throws on an object without a `packages` array; extra manifest fields are preserved verbatim).
function isWorkspaces(value) {
  if (isStringArray(value)) {
    return true;
  }
  if (!isPlainJsonObject(value) || !isStringArray(value.packages)) {
    return false;
  }
  return hasNoProtoKeys(value);
}

// npm 12's `patched` record: `{ path, integrity }`.
function isPatchRecord(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if ((key !== 'path' && key !== 'integrity') || typeof value[key] !== 'string') {
      return false;
    }
  }
  return true;
}

// The manifest fields npm 12's extension provenance lists the changed names of.
const EXTENSION_PROVENANCE_FIELDS = new Set([
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'peerDependenciesMeta',
]);

// npm 12's `packageExtensionsApplied` (`idKey` `selector`) or `npmExtensionApplied`
// (`extensionPoint`): `{ [idKey]: string, [field]?: string[] }`.
function isExtensionProvenance(value, idKey) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if (key === idKey) {
      if (typeof value[key] !== 'string') {
        return false;
      }
    } else if (!EXTENSION_PROVENANCE_FIELDS.has(key) || !isStringArray(value[key])) {
      return false;
    }
  }
  return true;
}

// Whether a non-link Hidden Lockfile entry has only the keys and value shapes that
// `Shrinkwrap.metaFromNode` writes in npm 10.9 to 12.2: the `pkgMetaKeys` it copies from the
// manifest (`metaFieldFromPkg` drops falsy values and empty objects and turns a license object
// into its `type`), its `nodeMetaKeys` (`hasShrinkwrap` before npm 12, `patched` and the extension
// provenance from npm 12), `name`, `devDependencies`, `resolved` and the dependency flags, plus the
// hashes npm 12 records on the root entry (`isRoot`). Anything else may make npm's loader throw
// (`new Node`, `Edge`, `consistentResolve` and `Shrinkwrap.add` turn values into strings, and
// `Edge` throws on a non-string spec or `acceptDependencies[name]`), so the caller falls back.
function hiddenLockfileEntryLoadsCleanly(meta, isRoot = false) {
  for (const key of Object.keys(meta)) {
    const value = meta[key];
    switch (key) {
      case 'name':
      case 'version':
      case 'resolved':
      case 'integrity':
      case 'deprecated':
        if (typeof value !== 'string') {
          return false;
        }
        break;
      case 'dev':
      case 'optional':
      case 'peer':
      case 'devOptional':
      case 'extraneous':
      case 'inBundle':
      case 'hasInstallScript':
      case 'hasShrinkwrap':
        if (typeof value !== 'boolean') {
          return false;
        }
        break;
      case 'dependencies':
      case 'optionalDependencies':
      case 'peerDependencies':
      case 'devDependencies':
      case 'acceptDependencies':
      case 'bin':
        if (!isStringMap(value)) {
          return false;
        }
        break;
      case 'engines':
        if (typeof value !== 'string' && !isStringMap(value) && !isStringArray(value)) {
          return false;
        }
        break;
      case 'os':
      case 'cpu':
      case 'libc':
        if (typeof value !== 'string' && !isStringArray(value)) {
          return false;
        }
        break;
      case 'bundleDependencies':
        if (!isStringArray(value)) {
          return false;
        }
        break;
      case 'license':
      case 'funding':
        if (!isStringOrSafeObjectList(value)) {
          return false;
        }
        break;
      case 'peerDependenciesMeta':
        if (!isPeerDependenciesMeta(value)) {
          return false;
        }
        break;
      case 'workspaces':
        if (!isWorkspaces(value)) {
          return false;
        }
        break;
      case 'patched':
        if (!isPatchRecord(value)) {
          return false;
        }
        break;
      case 'packageExtensionsApplied':
        if (!isExtensionProvenance(value, 'selector')) {
          return false;
        }
        break;
      case 'npmExtensionApplied':
        if (!isExtensionProvenance(value, 'extensionPoint')) {
          return false;
        }
        break;
      case 'packageExtensionsHash':
      case 'npmExtensionHash':
        if (!isRoot || typeof value !== 'string') {
          return false;
        }
        break;
      default:
        return false;
    }
  }
  // `Edge` reads `acceptDependencies[name]` for every edge (`|| {}`, so `Object.prototype` names
  // too) and throws unless it is a string or missing.
  const accepts = meta.acceptDependencies || {};
  for (const field of LOCKFILE_EDGE_FIELDS) {
    const deps = meta[field];
    if (deps === undefined) {
      continue;
    }
    for (const name of Object.keys(deps)) {
      const accept = accepts[name];
      if (accept !== undefined && typeof accept !== 'string') {
        return false;
      }
    }
  }
  return true;
}

// Whether a link entry has only what `metaFromNode` writes for a link (`link: true` and a string
// `resolved`), and at most the dependency flags older npm wrote on links.
function hiddenLockfileLinkLoadsCleanly(meta) {
  if (typeof meta.resolved !== 'string') {
    return false;
  }
  for (const key of Object.keys(meta)) {
    switch (key) {
      case 'link':
        if (meta.link !== true) {
          return false;
        }
        break;
      case 'resolved':
        break;
      case 'dev':
      case 'optional':
      case 'peer':
      case 'devOptional':
      case 'extraneous':
      case 'inBundle':
        if (typeof meta[key] !== 'boolean') {
          return false;
        }
        break;
      default:
        return false;
    }
  }
  return true;
}

// Whether the top level of a Hidden Lockfile has only the keys npm 10.9 to 12.2 write there:
// `name` and `version` carried over from `package-lock.json`, `lockfileVersion` 2 or 3 (npm 12
// pins Hidden Lockfiles to 3 and throws `ELOCKFILEVERSION` above 4), `requires` and `packages`.
// npm deletes `dependencies` from every Hidden Lockfile it writes.
function hiddenLockfileTopLevelLoadsCleanly(data) {
  if (data.lockfileVersion !== 2 && data.lockfileVersion !== 3) {
    return false;
  }
  if (!isPlainJsonObject(data.packages)) {
    return false;
  }
  for (const key of Object.keys(data)) {
    switch (key) {
      case 'name':
      case 'version':
        if (typeof data[key] !== 'string') {
          return false;
        }
        break;
      case 'requires':
        if (typeof data.requires !== 'boolean') {
          return false;
        }
        break;
      case 'lockfileVersion':
      case 'packages':
        break;
      default:
        return false;
    }
  }
  return true;
}

// Whether npm 10.9 to 12.2's `loadActual()` reads the Hidden Lockfile text `text` of the project
// at `rootPath` without throwing, so the root-only loader may skip reading it. `''` is a missing
// or empty file, which `Shrinkwrap.load` ignores. Anything else must have the schema npm writes
// (`hiddenLockfileTopLevelLoadsCleanly`, `hiddenLockfileEntryLoadsCleanly` for the root entry and
// every non-link entry, `hiddenLockfileLinkLoadsCleanly` for links), and every link must resolve
// to a non-link entry or the root, as `#resolveLinks` requires (a missing target throws
// `EMISSINGTARGET`, a link to a link a `TypeError`). On `false` npm's own loader runs: it throws
// when the file is fresh and ignores it when it is stale.
function hiddenLockfileLoadsCleanly(text, rootPath, path) {
  if (text === '') {
    return true;
  }
  let data;
  try {
    data = JSON.parse(text.charCodeAt(0) === 0xfeff ? text.slice(1) : text);
  } catch {
    return false;
  }
  if (!isPlainJsonObject(data) || !hiddenLockfileTopLevelLoadsCleanly(data)) {
    return false;
  }
  const packages = data.packages;
  const nodes = new Set(['']);
  const links = [];
  for (const location of Object.keys(packages)) {
    const meta = packages[location];
    if (!isPlainJsonObject(meta)) {
      return false;
    }
    if (!location) {
      if (!hiddenLockfileEntryLoadsCleanly(meta, true)) {
        return false;
      }
    } else if (meta.link !== undefined) {
      if (!hiddenLockfileLinkLoadsCleanly(meta)) {
        return false;
      }
      links.push(meta.resolved);
    } else {
      if (!hiddenLockfileEntryLoadsCleanly(meta)) {
        return false;
      }
      nodes.add(location);
    }
  }
  for (const resolved of links) {
    const target = CANONICAL_RELATIVE_LOCATION.test(resolved)
      ? resolved
      : path.relative(rootPath, path.resolve(rootPath, resolved)).replace(/\\/g, '/');
    if (!nodes.has(target)) {
      return false;
    }
  }
  return true;
}

// Reads the Hidden Lockfile of `rootPath` for `hiddenLockfileLoadsCleanly`: `''` when it is
// missing, `null` when it can't be read.
function readHiddenLockfile(fs, path, rootPath) {
  return fs.promises
    .readFile(path.join(rootPath, 'node_modules', '.package-lock.json'), 'utf8')
    .catch((err) => (err && err.code === 'ENOENT' ? '' : null));
}

// Loads only the root `Node` of `arb.path` (without walking `node_modules`) for unfiltered
// `install-strategy=linked` `reify()`, where Arborist immediately rebuilds the diff actual tree
// from `idealTree` + disk and overwrites `arb.actualTree`. Returns `null` when `arb.path` is a
// symlink, a required Arborist internal isn't available, or the Hidden Lockfile could make npm's
// loader throw, so the caller falls back to npm's full `loadActual()`.
async function loadRootOnlyActualTree(arb, { fs, path, arboristLib, cache }) {
  if (!cache.loaded) {
    cache.loaded = true;
    try {
      cache.Node = require(path.join(arboristLib, 'node.js'));
      cache.realpath = require(path.join(arboristLib, 'realpath.js'));
      // Read the root `package.json` with the module `load-actual.js` itself requires, resolved
      // from its directory: npm 10.9 uses `read-package-json-fast`, npm 11 and 12 use
      // `@npmcli/package-json`, and npm 10.9 ships both.
      const loaderDir = path.join(arboristLib, 'arborist');
      const loaderSource = fs.readFileSync(path.join(loaderDir, 'load-actual.js'), 'utf8');
      if (/\brequire\('@npmcli\/package-json'\)/.test(loaderSource)) {
        const PackageJson = require(
          require.resolve('@npmcli/package-json', { paths: [loaderDir] }),
        );
        if (PackageJson && typeof PackageJson.normalize === 'function') {
          cache.readPkg = async (dir) => {
            try {
              return (await PackageJson.normalize(dir)).content;
            } catch (err) {
              // As `load-actual.js` does with `@npmcli/package-json`.
              if (err && err.code === 'EJSONPARSE') {
                err.path = path.join(dir, 'package.json');
              }
              throw err;
            }
          };
        }
      } else if (/\brequire\('read-package-json-fast'\)/.test(loaderSource)) {
        const rpj = require(require.resolve('read-package-json-fast', { paths: [loaderDir] }));
        if (typeof rpj === 'function') {
          cache.readPkg = (dir) => rpj(path.join(dir, 'package.json'));
        }
      }
    } catch (err) {
      debugLog(`linked loadActual skip unavailable: ${err && err.message}`);
      cache.Node = null;
      cache.realpath = null;
      cache.readPkg = null;
    }
  }
  if (
    typeof cache.Node !== 'function' ||
    typeof cache.realpath !== 'function' ||
    typeof cache.readPkg !== 'function'
  ) {
    return null;
  }
  const rpcache = arb[Symbol.for('realpathCache')] || new Map();
  const stcache = arb[Symbol.for('statCache')] || new Map();
  const real = await cache.realpath(arb.path, rpcache, stcache);
  if (path.normalize(arb.path) !== real) {
    return null;
  }
  const params = {
    installLinks: arb.installLinks,
    legacyPeerDeps: arb.legacyPeerDeps,
    path: arb.path,
    realpath: real,
    loadOverrides: true,
  };
  const [pkg, hiddenLockfile] = await Promise.all([
    cache.readPkg(real).then(
      (content) => ({ content }),
      (error) => ({ failed: true, error }),
    ),
    readHiddenLockfile(fs, path, arb.path),
  ]);
  if (pkg.failed) {
    params.error = pkg.error;
  } else {
    params.pkg = pkg.content;
  }
  const root = new cache.Node(params);
  // npm checks overrides before it reads the Hidden Lockfile, so `EOVERRIDE` wins.
  root.assertRootOverrides();
  if (hiddenLockfile === null || !hiddenLockfileLoadsCleanly(hiddenLockfile, arb.path, path)) {
    debugLog('linked loadActual skip fell back: Hidden Lockfile needs npm loader');
    return null;
  }
  arb.actualTree = root;
  return root;
}

// Extract Hook: wraps npm's bundled `pacote.extract` so registry tarballs with a SHA-512 integrity
// are served from the Package Store (or bridged from `_cacache`) by `npm-reflink worker`. On a
// miss, npm extracts the package itself and the worker ingests it before the promise resolves, so
// no lifecycle script has touched it yet. Git dependencies pinned to a full commit are served from
// the Store Entry the Git Memo records for their key (`gitExtract`). Everything else goes straight
// to the original function.
// Run detached by `undoInterruptedReify` as `node -e <this> <trash> <worker pid> <dir>...`: once
// the killed worker is surely gone, deletes the trash (and `node_modules`, if that leaves it empty)
// and the worker's staging directories.
const INTERRUPT_CLEANER = `setTimeout(() => {
  const fs = require('fs');
  const path = require('path');
  const [trash, pid, ...dirs] = process.argv.slice(1);
  fs.rmSync(trash, { recursive: true, force: true });
  try { fs.rmdirSync(path.dirname(trash)); } catch {}
  for (const dir of dirs) {
    let names = [];
    try { names = fs.readdirSync(dir); } catch {}
    for (const name of names) {
      if (name.startsWith('.npm-reflink-x-' + pid + '-')) {
        fs.rmSync(path.join(dir, name), { recursive: true, force: true });
      }
    }
  }
}, 500);`;

// Undoes an Arborist reify that a signal stopped before its build step, synchronously: what
// Arborist's own rollback does once in-flight extracts finish (`[_rollbackCreateSparseTree]`,
// `[_rollbackRetireShallowNodes]`), without waiting for them. The packages it added or changed
// move into `node_modules/.npm-reflink-interrupted-<pid>` (a dot directory, which npm never
// reads as a package), which a detached process deletes. Then every move Arborist made aside
// (`moves`, `[from, to]` as `[_renamePath]` got them: retired nodes and bins, and paths its sparse
// tree moved out of the way) goes back, latest first. `worker` is what `client.abandon()`
// returned: the detached process also deletes the staging directories the killed worker may still
// have written. Returns `null` when it can't run, else whether everything went back.
function undoInterruptedReify(fs, path, arb, moves, worker) {
  const root = typeof arb.path === 'string' ? path.resolve(arb.path) : null;
  const diff = arb.diff;
  if (!root || !diff || !Array.isArray(diff.children)) {
    return null;
  }
  // Only paths under one of the project's `node_modules`: never a workspace or the project.
  const inTree = (p) => {
    const rel = typeof p === 'string' ? path.relative(root, p) : '';
    return (
      rel !== '' &&
      !rel.startsWith('..') &&
      !path.isAbsolute(rel) &&
      rel.split(path.sep).includes('node_modules')
    );
  };
  const exists = (p) => {
    try {
      fs.lstatSync(p);
      return true;
    } catch {
      return false;
    }
  };
  const trash = path.join(root, 'node_modules', `.npm-reflink-interrupted-${process.pid}`);
  let parked = 0;
  const park = (p) => {
    if (!inTree(p) || !exists(p)) {
      return;
    }
    try {
      fs.mkdirSync(trash, { recursive: true });
      fs.renameSync(p, path.join(trash, String(parked)));
      parked += 1;
    } catch {
      fs.rmSync(p, { recursive: true, force: true });
    }
  };
  const added = [];
  const walk = (d) => {
    for (const child of d.children || []) {
      if ((child.action === 'ADD' || child.action === 'CHANGE') && child.ideal) {
        added.push(child.ideal.path);
      } else {
        walk(child);
      }
    }
  };
  walk(diff);
  for (const p of added) {
    park(p);
    // Arborist's rollback removes the directories its sparse tree created, such as a scope's.
    for (let dir = path.dirname(p); inTree(dir); dir = path.dirname(dir)) {
      try {
        fs.rmdirSync(dir);
      } catch {
        break;
      }
    }
  }
  let restored = true;
  for (const [from, to] of [...moves].reverse()) {
    if (!inTree(from) || !inTree(to) || !exists(to)) {
      continue;
    }
    // A directory the sparse tree made where a link or file was; `park` keeps what's left in it.
    try {
      fs.rmdirSync(from);
    } catch {
      park(from);
    }
    try {
      fs.renameSync(to, from);
    } catch (err) {
      restored = false;
      debugLog(`interrupt: cannot restore ${from}: ${err && err.message}`);
    }
  }
  const stagingDirs = worker ? worker.stagingDirs.filter(inTree) : [];
  if (parked > 0 || stagingDirs.length > 0) {
    const env = { ...process.env };
    delete env.NODE_OPTIONS;
    try {
      const { spawn } = require('node:child_process');
      spawn(
        process.execPath,
        ['-e', INTERRUPT_CLEANER, trash, String(worker ? worker.pid : 0), ...stagingDirs],
        { detached: true, stdio: 'ignore', env, windowsHide: true },
      ).unref();
    } catch {
      fs.rmSync(trash, { recursive: true, force: true });
    }
  }
  return restored;
}

// Returns the hook's hit and miss counts, or nothing when npm's pacote can't be hooked.
// Resolution Prefetch: while Arborist's `buildIdealTree` resolves, walk the graph it is about to
// resolve breadth-first and fetch every packument at once through npm's own pacote and options,
// instead of the few at a time Arborist asks for. Arborist reads the same parsed packuments from
// memory (or awaits the request already in flight) through its `packumentCache`. The tarball of
// each version the walk expects npm to install downloads behind the packuments and goes into the
// Package Store, so reify's extractions are Store hits. A wrong guess costs a request, never
// correctness: Arborist resolves exactly as it would, and nothing here fails the install.

// Tarball downloads at once while packuments are still in flight: once cold packument ingestion
// runs off the main thread in Rust, tarballs can overlap up to npm's socket cap (`maxsockets`)
// without starving resolution. `visit` walks transitive packuments before queuing a node's
// tarball, so newly discovered packuments enter the agent's socket queue first.
const RESOLVE_TARBALLS_RESOLVING = 15;
// Parsed packuments stay in memory for Arborist until the heap holds this share of its limit.
const RESOLVE_HEAP_SHARE = 0.5;
// Why the walk reached a version: without a dev edge, without an optional edge, and through no
// package whose `os`/`cpu`/`libc` excludes this platform. Flags only grow as more paths reach it.
const DEP_PROD = 1;
const DEP_REQUIRED = 2;
const DEP_INSTALLABLE = 4;
// Reached through an edge other than a peer's: npm's `omit=peer` leaves the rest out.
const DEP_NOT_PEER = 8;
const DEP_ALL = DEP_PROD | DEP_REQUIRED | DEP_INSTALLABLE | DEP_NOT_PEER;
// An alias edge whose name picks another registry than the package's own. Arborist picks the
// registry by the alias, so the walk can't establish npm's `allow-remote` exemption. Not inherited.
const DEP_CROSS_REGISTRY = 16;
const DEP_FIELDS = ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies'];

// The switch that turns Resolution Prefetch off, or `null`.
function resolutionPrefetchOff(env = process.env) {
  if (env.NPM_REFLINK_PREFETCH === '0') {
    return 'NPM_REFLINK_PREFETCH=0';
  }
  if (env.NPM_REFLINK_RESOLVE_PREFETCH === '0') {
    return 'NPM_REFLINK_RESOLVE_PREFETCH=0';
  }
  return null;
}

// npm's own copies of the modules Arborist resolves with. Throws when one is missing.
function loadResolutionDeps(path, npmDir, arboristLib) {
  const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
  const deps = {
    npa: load('npm-package-arg'),
    pickManifest: load('npm-pick-manifest'),
    semver: load('semver'),
    checkPlatform: load('npm-install-checks').checkPlatform,
    mapWorkspaces: load('@npmcli/map-workspaces'),
    pickRegistry: load('npm-registry-fetch').pickRegistry,
    releaseAge: null,
  };
  try {
    // npm 11.10+: `min-release-age-exclude` (Arborist's `#releaseAgeBefore`).
    deps.releaseAge = require(path.join(arboristLib, 'release-age-exclude.js'));
  } catch {
    // Older npm: `before` applies to every package.
  }
  if (
    typeof deps.npa !== 'function' ||
    typeof deps.pickManifest !== 'function' ||
    typeof deps.pickRegistry !== 'function'
  ) {
    throw new Error('unsupported npm-package-arg, npm-pick-manifest or npm-registry-fetch');
  }
  return deps;
}

// The root `overrides` the walk can apply without a tree: `name` or `name@range` keys whose value
// is a spec (or an object's `.` spec), with `$name` taken from the root's own dependencies. Nested
// overrides scope to a subtree, which the walk doesn't track; a miss only costs a request.
function rootOverrides(npa, pkg) {
  const out = new Map();
  const overrides = pkg && typeof pkg.overrides === 'object' && pkg.overrides ? pkg.overrides : null;
  if (!overrides) {
    return out;
  }
  const rootSpec = (name) => {
    for (const field of DEP_FIELDS) {
      const value = pkg[field] && pkg[field][name];
      if (typeof value === 'string') {
        return value;
      }
    }
    return null;
  };
  for (const [key, raw] of Object.entries(overrides)) {
    let value =
      typeof raw === 'string'
        ? raw
        : raw && typeof raw === 'object' && typeof raw['.'] === 'string'
          ? raw['.']
          : null;
    if (value && value.startsWith('$')) {
      value = rootSpec(value.slice(1));
    }
    let parsed;
    try {
      parsed = npa(key);
    } catch {
      continue;
    }
    if (!value || !parsed.name) {
      continue;
    }
    const range =
      (parsed.type === 'range' || parsed.type === 'version') && parsed.fetchSpec !== '*'
        ? parsed.fetchSpec
        : null;
    if (!out.has(parsed.name)) {
      out.set(parsed.name, []);
    }
    out.get(parsed.name).push({ range, value });
  }
  return out;
}

// The `packages` of the lockfile Arborist starts from, `npm-shrinkwrap.json`, `package-lock.json`,
// or the Hidden Lockfile of an existing `node_modules`, as `{ packages, hidden }`. `null` without
// one.
async function readLockedPackages(fs, path, root) {
  for (const file of ['npm-shrinkwrap.json', 'package-lock.json', 'node_modules/.package-lock.json']) {
    const hidden = file.startsWith('node_modules/');
    let text;
    try {
      text = await fs.promises.readFile(path.join(root, file), 'utf8');
    } catch {
      continue;
    }
    try {
      const lock = JSON.parse(text);
      if (lock && lock.packages && typeof lock.packages === 'object') {
        return { packages: lock.packages, hidden };
      }
      if (lock && lock.dependencies && typeof lock.dependencies === 'object') {
        const packages = {};
        for (const [name, dep] of Object.entries(lock.dependencies)) {
          if (dep && typeof dep.version === 'string') {
            packages[`node_modules/${name}`] = { version: dep.version };
          }
        }
        return { packages, hidden };
      }
    } catch {
      // A lockfile Arborist can't read either: resolve as if there were none.
    }
    return null;
  }
  return null;
}

// The lockfile `packages` locations npm installs on this platform: those reached from the root
// and its workspaces through dependency edges, resolved as Node resolves them, without passing
// through a package whose `os`, `cpu` or `libc` excludes this platform. npm leaves such an optional
// package out, with everything only it depends on (Arborist's inert optional set). `nonRegistry`
// holds the locations some edge reaches with a spec that isn't a registry one (Arborist's
// `isRegistryDependency` is false for those).
function lockedInstallSet(packages, installable, isRegistrySpec) {
  const visited = new Set();
  const reached = new Set();
  const nonRegistry = new Set();
  const queue = [];
  const reach = (location) => {
    let at = location;
    for (let hops = 0; hops < 8; hops += 1) {
      const entry = packages[at];
      if (!entry || typeof entry !== 'object' || visited.has(at)) {
        return;
      }
      visited.add(at);
      if (entry.link && typeof entry.resolved === 'string') {
        at = entry.resolved;
        continue;
      }
      if (at !== '' && !installable(entry)) {
        return;
      }
      reached.add(at);
      queue.push(at);
      return;
    }
  };
  // Where `name` resolves from the package at `from`: its own `node_modules`, then each enclosing
  // one, as Node's lookup walks up.
  const resolve = (from, name) => {
    let base = from;
    for (;;) {
      const candidate = `${base ? `${base}/` : ''}node_modules/${name}`;
      if (Object.hasOwn(packages, candidate)) {
        return candidate;
      }
      if (!base) {
        return null;
      }
      const up = base.lastIndexOf('/node_modules/');
      base = up === -1 ? '' : base.slice(0, up);
    }
  };
  reach('');
  for (const location of Object.keys(packages)) {
    if (location !== '' && !location.includes('node_modules/')) {
      // A workspace folder: the root links it.
      reach(location);
    }
  }
  while (queue.length > 0) {
    const from = queue.shift();
    const entry = packages[from];
    // Each name, and whether every spec for it is a registry one.
    const names = new Map();
    // The root and workspaces install their dev dependencies too.
    const fields = from.includes('node_modules/')
      ? ['dependencies', 'optionalDependencies', 'peerDependencies']
      : DEP_FIELDS;
    for (const field of fields) {
      if (entry[field] && typeof entry[field] === 'object') {
        for (const [name, spec] of Object.entries(entry[field])) {
          names.set(name, names.get(name) !== false && isRegistrySpec(name, spec));
        }
      }
    }
    for (const [name, registry] of names) {
      const to = resolve(from, name);
      if (to) {
        if (!registry) {
          nonRegistry.add(to);
        }
        reach(to);
      }
    }
  }
  return { reached, nonRegistry };
}

// Starts a Resolution Prefetch for one `buildIdealTree(options)` call on `arb`. Returns `null` when
// it does not apply, or `{ run(build) }`, which runs `build()` (the original `buildIdealTree`) with
// Arborist reading packuments through the prefetch, and settles the prefetch once it returns.
// `ctx.inflight` maps a SHA-512 to the download and Ingestion of its tarball, for the Extract Hook
// to wait on; `ctx.prefetched` collects what this run downloaded into the Package Store.
// Whether `replace-registry-host` leaves `url` where it is, both as Arborist's `#registryResolved`
// rewrites a lockfile URL (a host, or a URL prefix) and as pacote's `RemoteFetcher` rewrites the
// spec the prefetch hands it (a host). Only then is the URL npm checks the one the prefetch
// requests.
function unrewrittenByRegistryHost(url, opts) {
  const rrh =
    !opts.replaceRegistryHost || opts.replaceRegistryHost === 'npmjs'
      ? 'registry.npmjs.org'
      : String(opts.replaceRegistryHost);
  if (rrh === 'never') {
    return true;
  }
  let registry;
  try {
    registry = new URL(opts.registry || 'https://registry.npmjs.org');
  } catch {
    return false;
  }
  const registryPath = registry.pathname.replace(/\/$/, '');
  const hasPrefix = (pathname, prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`);
  // pacote: the whole path moves onto the configured registry's origin.
  if ((rrh === 'always' || rrh === url.host) && new URL(url.pathname, registry).href !== url.href) {
    return false;
  }
  // Arborist: the host (and, for a URL value, its path prefix) moves onto the registry.
  let match = null;
  try {
    match = new URL(rrh);
  } catch {
    match = null;
  }
  const matchHost = match ? match.hostname : rrh;
  const matchPath = match ? match.pathname.replace(/\/$/, '') : null;
  if (
    (rrh === 'always' || matchHost === url.hostname) &&
    (!matchPath || hasPrefix(url.pathname, matchPath))
  ) {
    const moved = new URL(url.href);
    moved.protocol = registry.protocol;
    moved.hostname = registry.hostname;
    moved.port = registry.port;
    if (matchPath) {
      moved.pathname = registryPath + url.pathname.slice(matchPath.length);
    } else if (registryPath && !hasPrefix(url.pathname, registryPath)) {
      moved.pathname = registryPath + url.pathname;
    }
    if (moved.href !== url.href) {
      return false;
    }
  }
  return true;
}

// Arborist's `#isRegistryResolvedTarball` for a prefetch download of `name` from `resolved`:
// every edge in is a registry spec (`registryEdges`), and the URL npm fetches is on the registry
// `pickRegistry` (npm-registry-fetch's) picks for `name`. Only then does reify pass
// `allowRemote: 'all'` (npm 11 and 12); otherwise pacote applies the user's `allow-remote`, and
// under a restrictive one refuses before it makes a request, leaving the package to npm. A URL
// that `replace-registry-host` moves gets no exemption: the hook doesn't follow the rewrite.
function registryExemption(name, resolved, registryEdges, opts, pickRegistry) {
  if (!registryEdges) {
    return false;
  }
  let url;
  let registry;
  try {
    url = new URL(resolved);
    registry = new URL(pickRegistry(name, opts));
  } catch {
    return false;
  }
  if (!unrewrittenByRegistryHost(url, opts)) {
    return false;
  }
  const prefix = registry.pathname.replace(/\/?$/, '/');
  return url.origin === registry.origin && (prefix === '/' || url.pathname.startsWith(prefix));
}

function startResolutionPrefetch(ctx, arb, options) {
  const { fs, path, pacote, deps, stats } = ctx;
  const opts = { ...(arb.options || {}), ...(options || {}) };
  if (opts.offline) {
    debugLog('resolution prefetch off: offline');
    return null;
  }
  const root = typeof arb.path === 'string' ? arb.path : null;
  if (!root) {
    return null;
  }
  const inner = arb.options && arb.options.packumentCache ? arb.options.packumentCache : null;
  const tarballs = !opts.dryRun && !opts.packageLockOnly;
  const omit = new Set(Array.isArray(opts.omit) ? opts.omit : []);
  const platform = { os: opts.os, cpu: opts.cpu, libc: opts.libc };
  const legacyPeerDeps = Boolean(opts.legacyPeerDeps);
  const idleTarballs =
    Number.isInteger(opts.maxSockets) && opts.maxSockets > 0 ? opts.maxSockets : 15;
  // `npm ci` empties `node_modules` after resolving, so nothing installed there is kept.
  const ci = process.env.npm_command === 'ci';
  const startedAt = Date.now();

  const packumentAbort = new AbortController();
  const baseOpts = { ...opts };
  delete baseOpts.signal;
  delete baseOpts.packumentCache;
  delete baseOpts.add;
  delete baseOpts.rm;
  delete baseOpts.update;
  const fetchOpts = { ...baseOpts, fullMetadata: true, packumentCache: null };
  const local = {
    packuments: 0,
    fetched: 0,
    failed: 0,
    served: 0,
    versions: 0,
    dropped: 0,
    adopted: 0,
  };
  const tally = {
    streamed: 0,
    queued: 0,
    stored: 0,
    downloaded: 0,
    cancelled: 0,
    failed: 0,
  };

  // `full:<packument URL>` (pacote's packument cache key) -> { spec, promise, value }.
  const packuments = new Map();
  const heapLimit = (() => {
    try {
      return require('node:v8').getHeapStatistics().heap_size_limit;
    } catch {
      return 0;
    }
  })();
  let retaining = true;
  let settled = false;
  let packumentsInFlight = 0;

  const keyFor = (fetcher) => `${fetcher.fullMetadata ? 'full' : 'corgi'}:${fetcher.packumentUrl}`;

  // The packument for a registry `spec`, from this prefetch, or fetched once now.
  function packumentFor(spec) {
    let fetcher;
    try {
      fetcher = new pacote.RegistryFetcher(spec, { ...fetchOpts, signal: packumentAbort.signal });
    } catch {
      return Promise.resolve(null);
    }
    const key = keyFor(fetcher);
    const known = packuments.get(key);
    if (known) {
      return known.value !== undefined ? Promise.resolve(known.value) : known.promise;
    }
    if (inner && typeof inner.has === 'function' && inner.has(key)) {
      return Promise.resolve(inner.get(key)).catch(() => null);
    }
    return track(key, spec, fetcher.packument(), false).catch(() => null);
  }

  // Keeps the packument `request` resolves to for Arborist, under pacote's cache `key`. `adopted`
  // is a request Arborist's own fetcher made, which the walk then waits on instead of repeating.
  function track(key, spec, request, adopted) {
    const entry = { spec, value: undefined, promise: null };
    local.packuments += adopted ? 0 : 1;
    local.adopted += adopted ? 1 : 0;
    packumentsInFlight += 1;
    entry.promise = request.then(
      (packument) => {
        packumentsInFlight -= 1;
        local.fetched += adopted ? 0 : 1;
        if (!retaining || settled || heapTooFull()) {
          // Arborist reads it from `_cacache`, as without the prefetch.
          retaining = false;
          local.dropped += 1;
          packuments.delete(key);
        } else {
          entry.value = packument;
        }
        pump();
        return packument;
      },
      (err) => {
        packumentsInFlight -= 1;
        local.failed += adopted ? 0 : 1;
        packuments.delete(key);
        if (!settled && !adopted) {
          debugLog(`resolution prefetch: packument ${spec.name}: ${err && (err.code || err.message)}`);
        }
        pump();
        throw err;
      },
    );
    // Arborist may never ask for it; a failure here is only the walk's.
    entry.promise.catch(() => {});
    packuments.set(key, entry);
    return entry.promise;
  }

  function heapTooFull() {
    if (!heapLimit) {
      return false;
    }
    try {
      return process.memoryUsage().heapUsed > heapLimit * RESOLVE_HEAP_SHARE;
    } catch {
      return false;
    }
  }

  // What Arborist's pacote reads packuments through while it resolves: the prefetched packument,
  // or the request already in flight. A prefetch request that failed is retried with Arborist's own
  // fetcher, so npm sees the error (or the success) it would have without the prefetch.
  const shared = {
    has(key) {
      return packuments.has(key) || Boolean(inner && inner.has(key));
    },
    get(key) {
      const entry = packuments.get(key);
      if (!entry) {
        return inner ? inner.get(key) : undefined;
      }
      local.served += 1;
      if (entry.value !== undefined) {
        return entry.value;
      }
      return entry.promise.catch(() =>
        new pacote.RegistryFetcher(entry.spec, { ...fetchOpts, packumentCache: inner }).packument(),
      );
    },
    set(key, value, ...rest) {
      return inner ? inner.set(key, value, ...rest) : undefined;
    },
    delete(key) {
      packuments.delete(key);
      return inner ? inner.delete(key) : false;
    },
    // Arborist's fetcher is about to request a packument the walk hasn't (see
    // `patchArboristBuildIdealTree`): `fetch()` starts it, and the walk shares it.
    npmReflinkShare(fetcher, fetch) {
      const key = keyFor(fetcher);
      if (settled || packuments.has(key) || (inner && inner.has(key))) {
        return fetch();
      }
      return track(key, fetcher.spec, fetch(), true);
    },
  };

  // The registry spec an edge fetches, unwrapping `npm:` aliases; `null` for git, file, directory
  // and remote specs, which Arborist resolves without a packument.
  function registrySpec(name, raw) {
    let spec;
    try {
      spec = deps.npa.resolve(name, raw, root);
    } catch {
      return null;
    }
    if (spec.type === 'alias' && spec.subSpec) {
      spec = spec.subSpec;
    }
    if (!spec.registry || !['version', 'range', 'tag'].includes(spec.type)) {
      return null;
    }
    return spec;
  }

  function beforeFor(spec) {
    const before = opts.before;
    if (!before || !deps.releaseAge || !opts.minReleaseAgeExclude) {
      return before;
    }
    try {
      const { isReleaseAgeExcluded, trustedSpecName } = deps.releaseAge;
      return isReleaseAgeExcluded(trustedSpecName(spec), opts.minReleaseAgeExclude) ? null : before;
    } catch {
      return before;
    }
  }

  function pick(packument, spec) {
    try {
      return deps.pickManifest(packument, spec.fetchSpec, {
        ...fetchOpts,
        defaultTag: opts.defaultTag || 'latest',
        before: beforeFor(spec),
      });
    } catch {
      return null;
    }
  }

  // The lockfile this tree starts from, and the overrides and workspaces of the root.
  let locked = null;
  let overrides = new Map();
  let workspaceNames = new Set();
  const updateAll = opts.update === true || Boolean(opts.update && opts.update.all);
  const updateNames = new Set(
    Array.isArray(opts.update)
      ? opts.update
      : opts.update && Array.isArray(opts.update.names)
        ? opts.update.names
        : [],
  );

  // Whether the lockfile already has a version at `location` that Arborist keeps for this edge.
  function lockedSatisfies(location, name, spec) {
    if (!locked || updateAll || updateNames.has(name)) {
      return false;
    }
    const prefix = location ? `${location}/` : '';
    const entry = locked[`${prefix}node_modules/${name}`] || locked[`node_modules/${name}`];
    if (!entry || entry.link || typeof entry.version !== 'string') {
      return false;
    }
    if (spec.type === 'tag') {
      return true;
    }
    try {
      return deps.semver.satisfies(entry.version, spec.fetchSpec, true);
    } catch {
      return false;
    }
  }

  // `name@version` -> { flags, mani, tarball }
  const versions = new Map();

  function overrideFor(name, mani) {
    const list = overrides.get(name);
    if (!list) {
      return null;
    }
    for (const { range, value } of list) {
      if (!range) {
        return value;
      }
      if (mani && deps.semver.satisfies(mani.version, range, true)) {
        return value;
      }
    }
    return null;
  }

  async function resolveEdge(name, raw, flags, location) {
    if (settled || typeof raw !== 'string' || workspaceNames.has(name)) {
      return;
    }
    let spec = registrySpec(name, raw);
    if (!spec || lockedSatisfies(location, name, spec)) {
      return;
    }
    const direct = overrides.get(name);
    if (direct && direct.some((o) => !o.range)) {
      spec = registrySpec(name, overrideFor(name, null));
      if (!spec) {
        return;
      }
    }
    let packument = await packumentFor(spec);
    if (!packument || settled) {
      return;
    }
    let mani = pick(packument, spec);
    if (mani && direct) {
      const value = overrideFor(name, mani);
      const overridden = value ? registrySpec(name, value) : null;
      if (overridden && overridden.raw !== spec.raw) {
        spec = overridden;
        packument = await packumentFor(spec);
        if (!packument || settled) {
          return;
        }
        mani = pick(packument, spec);
      }
    }
    if (mani) {
      visit(mani, name !== mani.name && !sameRegistry(name, mani.name) ? flags | DEP_CROSS_REGISTRY : flags);
    }
  }

  function installable(mani) {
    if (!mani.os && !mani.cpu && !mani.libc) {
      return true;
    }
    try {
      deps.checkPlatform(mani, false, platform);
      return true;
    } catch {
      return false;
    }
  }

  function visit(mani, flags) {
    const id = `${mani.name}@${mani.version}`;
    let node = versions.get(id);
    if (!installable(mani)) {
      flags &= ~DEP_INSTALLABLE;
    }
    if (node) {
      const merged = node.flags | flags;
      if (merged === node.flags) {
        return;
      }
      node.flags = merged;
    } else {
      node = { flags, mani, tarball: false };
      versions.set(id, node);
      local.versions += 1;
    }
    walk(mani, node.flags & ~DEP_CROSS_REGISTRY, null, false);
    considerTarball(node);
  }

  // Follows a manifest's edges as Arborist would: optional dependencies win over dependencies,
  // bundled ones come in the tarball, and peers install unless `legacy-peer-deps` or optional.
  function walk(mani, flags, location, isRoot) {
    const edges = new Map();
    const add = (field, edgeFlags) => {
      const map = mani[field];
      if (!map || typeof map !== 'object') {
        return;
      }
      for (const [name, raw] of Object.entries(map)) {
        edges.set(name, [raw, edgeFlags]);
      }
    };
    if (!legacyPeerDeps) {
      const meta = mani.peerDependenciesMeta || {};
      const peers = mani.peerDependencies;
      if (peers && typeof peers === 'object') {
        for (const [name, raw] of Object.entries(peers)) {
          if (!(meta[name] && meta[name].optional)) {
            edges.set(name, [raw, flags & ~DEP_NOT_PEER]);
          }
        }
      }
    }
    if (isRoot) {
      add('devDependencies', flags & ~DEP_PROD);
    }
    add('dependencies', flags);
    add('optionalDependencies', flags & ~DEP_REQUIRED);
    const bundled = mani.bundleDependencies || mani.bundledDependencies;
    const bundledNames = isRoot
      ? new Set()
      : new Set(Array.isArray(bundled) ? bundled : bundled === true ? Object.keys(mani.dependencies || {}) : []);
    for (const [name, [raw, edgeFlags]] of edges) {
      if (!bundledNames.has(name)) {
        resolveEdge(name, raw, edgeFlags, location).catch(() => {});
      }
    }
  }

  // Tarball downloads: queued as the walk picks versions, started by `pump` behind packuments.
  const queue = [];
  const running = new Map();

  function considerTarball(node) {
    if (!tarballs || settled || node.tarball) {
      return;
    }
    const { flags, mani } = node;
    if (
      !(flags & DEP_INSTALLABLE) ||
      (omit.has('dev') && !(flags & DEP_PROD)) ||
      (omit.has('optional') && !(flags & DEP_REQUIRED)) ||
      (omit.has('peer') && !(flags & DEP_NOT_PEER))
    ) {
      return;
    }
    node.tarball = true;
    // The walk follows registry specs only, so every edge it saw is a registry one.
    queueTarball(
      mani.name,
      mani.dist && typeof mani.dist.tarball === 'string' ? mani.dist.tarball : null,
      pickSha512(mani.dist && mani.dist.integrity),
      () => !(node.flags & DEP_CROSS_REGISTRY),
    );
  }

  // The registry npm fetches `name` from (npm-registry-fetch's `pickRegistry`), or null.
  function registryFor(name) {
    try {
      return new URL(deps.pickRegistry(name, opts));
    } catch {
      return null;
    }
  }

  function sameRegistry(a, b) {
    const ra = registryFor(a);
    const rb = registryFor(b);
    return Boolean(ra && rb && ra.href === rb.href);
  }

  function registryResolved(job) {
    const registryEdges =
      typeof job.registryEdges === 'function' ? job.registryEdges() : job.registryEdges;
    return registryExemption(job.name, job.resolved, registryEdges, opts, deps.pickRegistry);
  }

  const queuedIntegrity = new Set();
  function queueTarball(name, resolved, integrity, registryEdges) {
    if (!tarballs || settled || !integrity || !resolved || queuedIntegrity.has(integrity)) {
      return;
    }
    if (ctx.inflight.has(integrity) || fastPathFailed.has(integrity)) {
      return;
    }
    queuedIntegrity.add(integrity);
    tally.queued += 1;
    queue.push({ name, resolved, integrity, registryEdges });
    pump();
  }

  // The tarballs the lockfile pins that npm will extract: every registry or remote entry with a
  // SHA-512 that `omit` and this platform keep, unless the Hidden Lockfile (or, without one, the
  // folder itself) shows `node_modules` already holds it. An entry npm replaces after all is a
  // wrong guess, cancelled when `buildIdealTree` returns.
  async function queueLockedTarballs(lock) {
    if (!tarballs || updateAll || !lock || lock.hidden) {
      return;
    }
    let installed = null;
    let nodeModules = false;
    if (!ci) {
      try {
        const text = await fs.promises.readFile(
          path.join(root, 'node_modules', '.package-lock.json'),
          'utf8',
        );
        const hidden = JSON.parse(text);
        installed = hidden && typeof hidden.packages === 'object' ? hidden.packages : null;
      } catch {
        installed = null;
      }
      nodeModules = !installed && fs.existsSync(path.join(root, 'node_modules'));
    }
    const installs = lockedInstallSet(lock.packages, installable, (name, spec) => {
      try {
        return typeof spec === 'string' && Boolean(deps.npa.resolve(name, spec, root).registry);
      } catch {
        return false;
      }
    });
    for (const [location, entry] of Object.entries(lock.packages)) {
      if (settled) {
        return;
      }
      const at = location.lastIndexOf('node_modules/');
      if (at === -1 || !entry || typeof entry !== 'object' || entry.link || entry.inBundle) {
        continue;
      }
      const name = location.slice(at + 'node_modules/'.length);
      const integrity = pickSha512(entry.integrity);
      if (
        !integrity ||
        typeof entry.resolved !== 'string' ||
        !/^https?:\/\//.test(entry.resolved) ||
        updateNames.has(name) ||
        (omit.has('dev') && entry.dev) ||
        (omit.has('optional') && entry.optional) ||
        (omit.has('dev') && omit.has('optional') && entry.devOptional) ||
        (omit.has('peer') && entry.peer) ||
        !installs.reached.has(location)
      ) {
        continue;
      }
      if (installed && installed[location] && installed[location].integrity === entry.integrity) {
        continue;
      }
      if (nodeModules && fs.existsSync(path.join(root, location, 'package.json'))) {
        continue;
      }
      queueTarball(name, entry.resolved, integrity, !installs.nonRegistry.has(location));
    }
  }

  function pump() {
    const resolvingLimit = Math.min(RESOLVE_TARBALLS_RESOLVING, idleTarballs);
    while (!settled && queue.length > 0) {
      const limit = packumentsInFlight > 0 ? resolvingLimit : idleTarballs;
      if (running.size >= limit) {
        return;
      }
      startTarball(queue.shift());
    }
  }

  function startTarball(job) {
    if (ctx.inflight.has(job.integrity)) {
      return;
    }
    const abort = new AbortController();
    // Settles once the Package Store lookup is done: the tarball is stored, or downloading.
    let looked;
    const lookup = new Promise((resolve) => {
      looked = resolve;
    });
    const task = (async () => {
      let worker;
      try {
        worker = ctx.ensureClient(opts);
        const found = await worker.request({ op: 'ingest-cached', integrity: job.integrity });
        if (!found || !found.ok) {
          throw new Error(found ? found.error : 'worker unavailable');
        }
        if (found.ingested === 'present' || found.ingested === 'cacache') {
          tally.stored += 1;
          return;
        }
        if (ctx.downloading) {
          ctx.downloading.add(job.integrity);
        }
      } finally {
        looked();
      }
      const how = await downloadIntoStore({
        spawn: ctx.spawn,
        bin: ctx.bin,
        pacote,
        worker,
        spec: `${job.name}@${job.resolved}`,
        opts: {
          ...baseOpts,
          resolved: job.resolved,
          // As Arborist's reify extracts a registry tarball (npm 11 and 12 `allow-remote`).
          ...(registryResolved(job) ? { allowRemote: 'all' } : {}),
          signal: abort.signal,
        },
        integrity: job.integrity,
      });
      tally.downloaded += 1;
      tally.streamed += how === 'streamed' ? 1 : 0;
      ctx.prefetched.add(job.integrity);
    })();
    const done = task
      .catch((err) => {
        if (abort.signal.aborted) {
          tally.cancelled += 1;
        } else {
          tally.failed += 1;
          debugLog(`resolution prefetch: tarball ${job.name}: ${err && (err.code || err.message)}`);
        }
      })
      .finally(() => {
        running.delete(job.integrity);
        if (ctx.inflight.get(job.integrity) === done) {
          ctx.inflight.delete(job.integrity);
        }
        if (ctx.lookups && ctx.lookups.get(job.integrity) === lookup) {
          ctx.lookups.delete(job.integrity);
        }
        if (ctx.downloading) {
          ctx.downloading.delete(job.integrity);
        }
        pump();
      });
    running.set(job.integrity, abort);
    ctx.inflight.set(job.integrity, done);
    if (ctx.lookups) {
      ctx.lookups.set(job.integrity, lookup);
    }
  }

  // Settles once the lockfile's tarballs are queued (or there is no lockfile). With a complete
  // lockfile, Arborist can finish `buildIdealTree` before these local reads do, as npm 10 does;
  // `run` waits for them, so `settle` still starts every locked tarball npm's tree needs.
  let lockSeeded;
  const lockSeeding = new Promise((resolve) => {
    lockSeeded = resolve;
  });

  // Seeds: the root's and workspaces' edges the lockfile doesn't already satisfy, and the specs
  // npm was asked to add. A global install has only those.
  (async () => {
    const rm = new Set(Array.isArray(opts.rm) ? opts.rm : []);
    let pkg = null;
    if (!opts.global) {
      try {
        pkg = JSON.parse(await fs.promises.readFile(path.join(root, 'package.json'), 'utf8'));
      } catch {
        pkg = null;
      }
    }
    if (pkg && typeof pkg === 'object') {
      overrides = rootOverrides(deps.npa, pkg);
      const lock = await readLockedPackages(fs, path, root);
      locked = lock ? lock.packages : null;
      await queueLockedTarballs(lock);
      lockSeeded();
      let workspaces = new Map();
      if (pkg.workspaces) {
        try {
          workspaces = await deps.mapWorkspaces({ cwd: root, pkg });
        } catch {
          workspaces = new Map();
        }
      }
      workspaceNames = new Set(workspaces.keys());
      if (settled) {
        return;
      }
      const rootPkg = { ...pkg };
      for (const field of DEP_FIELDS) {
        if (rootPkg[field] && rm.size) {
          rootPkg[field] = Object.fromEntries(
            Object.entries(rootPkg[field]).filter(([name]) => !rm.has(name)),
          );
        }
      }
      walk(rootPkg, DEP_ALL, '', true);
      for (const dir of workspaces.values()) {
        let wsPkg;
        try {
          wsPkg = JSON.parse(await fs.promises.readFile(path.join(dir, 'package.json'), 'utf8'));
        } catch {
          continue;
        }
        const location = path.relative(root, dir).split(path.sep).join('/');
        walk(wsPkg, DEP_ALL, location, true);
      }
    }
    for (const raw of Array.isArray(opts.add) ? opts.add : []) {
      let parsed;
      try {
        parsed = deps.npa(String(raw), root);
      } catch {
        continue;
      }
      if (parsed.name) {
        resolveEdge(parsed.name, parsed.rawSpec || '*', DEP_ALL, '').catch(() => {});
      }
    }
  })()
    .catch((err) => debugLog(`resolution prefetch: seeding failed (${err && err.message})`))
    .finally(() => lockSeeded());

  // Once `buildIdealTree` returns `tree` (or `null` when it threw): no new request starts, a
  // download npm's tree doesn't need is cancelled, and Arborist's packument cache is its own again.
  function settle(tree) {
    if (settled) {
      return;
    }
    settled = true;
    packumentAbort.abort();
    const needed = new Set();
    if (tree && tree.inventory && typeof tree.inventory.values === 'function') {
      for (const node of tree.inventory.values()) {
        const sha512 = node && pickSha512(node.integrity);
        if (sha512) {
          needed.add(sha512);
        }
      }
    }
    let kept = 0;
    let cancelled = 0;
    for (const [integrity, abort] of running) {
      if (needed.has(integrity)) {
        kept += 1;
      } else {
        cancelled += 1;
        abort.abort();
      }
    }
    // What npm's tree needs and is still queued starts now, so reify's extractions wait on these
    // downloads (npm's agent still opens at most `maxsockets` at once) instead of making their own.
    const waiting = queue.splice(0).filter((job) => needed.has(job.integrity));
    for (const job of waiting) {
      startTarball(job);
    }
    packuments.clear();
    stats.resolvePackuments += local.fetched;
    stats.resolveVersions += local.versions;
    debugLog(
      `resolution prefetch: ${local.fetched}/${local.packuments} packuments (${local.failed} failed${local.dropped ? `, ${local.dropped} not kept in memory` : ''}${local.adopted ? `, ${local.adopted} joined from Arborist` : ''}), Arborist read ${local.served} from it, ${local.versions} versions walked, tarballs: ${tally.queued} queued, ${tally.stored} already stored, ${tally.downloaded} downloaded (${tally.streamed} streamed), ${kept} still downloading and ${waiting.length} starting for npm, ${cancelled} cancelled in ${Date.now() - startedAt}ms`,
    );
    process.once('exit', () => {
      if (tally.queued) {
        debugLog(
          `resolution prefetch: tarballs finally ${tally.downloaded} downloaded (${tally.streamed} streamed), ${tally.cancelled} cancelled, ${tally.failed} failed`,
        );
      }
    });
  }

  debugLog(`resolution prefetch: started${tarballs ? '' : ' (packuments only)'}`);
  return {
    async run(build) {
      const target = arb.options;
      target.packumentCache = shared;
      let tree = null;
      try {
        tree = await build();
        if (process.env.NPM_REFLINK_RESOLVE_PREFETCH_DRAIN === '1') {
          // Benchmark mirror recording (`scripts/bench.sh`): finish the walk and every queued
          // download, so the mirror records each request a replay could make.
          while (packumentsInFlight > 0 || queue.length > 0 || running.size > 0) {
            await new Promise((resolve) => setTimeout(resolve, 20));
          }
        }
        return tree;
      } finally {
        if (target.packumentCache === shared) {
          target.packumentCache = inner;
        }
        if (tree) {
          await lockSeeding;
        }
        settle(tree);
      }
    },
  };
}

// Packument Index: serves cached packuments from `<store>/v2/packument/<hh>/<rest>` without
// reading or parsing the full `_cacache` body (ADR 0006).
//
// Installed before `pacote` loads so its top-level bindings to `npm-registry-fetch` and
// `npm-pick-manifest` see the wrappers. `installExtractHook` later attaches the worker queueing
// callback and debug stats via `attachPackumentIndexRuntime`.
const PACKUMENT_INDEX_VERSION = 1;
const PACKUMENT_LRU_TOUCH_MS = 3_600_000;
const PACKUMENT_HYDRATE_THRESHOLD = 16;
const STANDIN_META = Symbol('npmReflinkStandInMeta');
const indexedPackuments = new WeakMap();
let packumentIndexState = null;

// Zero-allocation pure-JS BLAKE3 (32-byte digest, standard base64) matching Rust's `blake3` crate.
const BLAKE3_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
const B3_OUT = new Uint32Array(8);
const B3_CV = new Uint32Array(8);
const B3_M = new Uint32Array(16);
const B3_PB = new Uint32Array(16);
const B3_STACK = new Uint32Array(54 * 8);

function blake3Compress(cv, cvOff, m, counterLo, counterHi, blockLen, flags, out, outOff) {
  let s0 = cv[cvOff];
  let s1 = cv[cvOff + 1];
  let s2 = cv[cvOff + 2];
  let s3 = cv[cvOff + 3];
  let s4 = cv[cvOff + 4];
  let s5 = cv[cvOff + 5];
  let s6 = cv[cvOff + 6];
  let s7 = cv[cvOff + 7];
  let s8 = 0x6a09e667;
  let s9 = 0xbb67ae85;
  let s10 = 0x3c6ef372;
  let s11 = 0xa54ff53a;
  let s12 = counterLo;
  let s13 = counterHi;
  let s14 = blockLen;
  let s15 = flags;
  let m0 = m[0];
  let m1 = m[1];
  let m2 = m[2];
  let m3 = m[3];
  let m4 = m[4];
  let m5 = m[5];
  let m6 = m[6];
  let m7 = m[7];
  let m8 = m[8];
  let m9 = m[9];
  let m10 = m[10];
  let m11 = m[11];
  let m12 = m[12];
  let m13 = m[13];
  let m14 = m[14];
  let m15 = m[15];

  for (let round = 0; round < 7; round += 1) {
    s0 = (s0 + s4 + m0) | 0; s12 ^= s0; s12 = (s12 >>> 16) | (s12 << 16);
    s8 = (s8 + s12) | 0; s4 ^= s8; s4 = (s4 >>> 12) | (s4 << 20);
    s0 = (s0 + s4 + m1) | 0; s12 ^= s0; s12 = (s12 >>> 8) | (s12 << 24);
    s8 = (s8 + s12) | 0; s4 ^= s8; s4 = (s4 >>> 7) | (s4 << 25);

    s1 = (s1 + s5 + m2) | 0; s13 ^= s1; s13 = (s13 >>> 16) | (s13 << 16);
    s9 = (s9 + s13) | 0; s5 ^= s9; s5 = (s5 >>> 12) | (s5 << 20);
    s1 = (s1 + s5 + m3) | 0; s13 ^= s1; s13 = (s13 >>> 8) | (s13 << 24);
    s9 = (s9 + s13) | 0; s5 ^= s9; s5 = (s5 >>> 7) | (s5 << 25);

    s2 = (s2 + s6 + m4) | 0; s14 ^= s2; s14 = (s14 >>> 16) | (s14 << 16);
    s10 = (s10 + s14) | 0; s6 ^= s10; s6 = (s6 >>> 12) | (s6 << 20);
    s2 = (s2 + s6 + m5) | 0; s14 ^= s2; s14 = (s14 >>> 8) | (s14 << 24);
    s10 = (s10 + s14) | 0; s6 ^= s10; s6 = (s6 >>> 7) | (s6 << 25);

    s3 = (s3 + s7 + m6) | 0; s15 ^= s3; s15 = (s15 >>> 16) | (s15 << 16);
    s11 = (s11 + s15) | 0; s7 ^= s11; s7 = (s7 >>> 12) | (s7 << 20);
    s3 = (s3 + s7 + m7) | 0; s15 ^= s3; s15 = (s15 >>> 8) | (s15 << 24);
    s11 = (s11 + s15) | 0; s7 ^= s11; s7 = (s7 >>> 7) | (s7 << 25);

    s0 = (s0 + s5 + m8) | 0; s15 ^= s0; s15 = (s15 >>> 16) | (s15 << 16);
    s10 = (s10 + s15) | 0; s5 ^= s10; s5 = (s5 >>> 12) | (s5 << 20);
    s0 = (s0 + s5 + m9) | 0; s15 ^= s0; s15 = (s15 >>> 8) | (s15 << 24);
    s10 = (s10 + s15) | 0; s5 ^= s10; s5 = (s5 >>> 7) | (s5 << 25);

    s1 = (s1 + s6 + m10) | 0; s12 ^= s1; s12 = (s12 >>> 16) | (s12 << 16);
    s11 = (s11 + s12) | 0; s6 ^= s11; s6 = (s6 >>> 12) | (s6 << 20);
    s1 = (s1 + s6 + m11) | 0; s12 ^= s1; s12 = (s12 >>> 8) | (s12 << 24);
    s11 = (s11 + s12) | 0; s6 ^= s11; s6 = (s6 >>> 7) | (s6 << 25);

    s2 = (s2 + s7 + m12) | 0; s13 ^= s2; s13 = (s13 >>> 16) | (s13 << 16);
    s8 = (s8 + s13) | 0; s7 ^= s8; s7 = (s7 >>> 12) | (s7 << 20);
    s2 = (s2 + s7 + m13) | 0; s13 ^= s2; s13 = (s13 >>> 8) | (s13 << 24);
    s8 = (s8 + s13) | 0; s7 ^= s8; s7 = (s7 >>> 7) | (s7 << 25);

    s3 = (s3 + s4 + m14) | 0; s14 ^= s3; s14 = (s14 >>> 16) | (s14 << 16);
    s9 = (s9 + s14) | 0; s4 ^= s9; s4 = (s4 >>> 12) | (s4 << 20);
    s3 = (s3 + s4 + m15) | 0; s14 ^= s3; s14 = (s14 >>> 8) | (s14 << 24);
    s9 = (s9 + s14) | 0; s4 ^= s9; s4 = (s4 >>> 7) | (s4 << 25);

    if (round < 6) {
      const t0 = m0; const t1 = m1; const t2 = m2; const t3 = m3;
      const t4 = m4; const t5 = m5; const t6 = m6; const t7 = m7;
      const t8 = m8; const t9 = m9; const t10 = m10; const t11 = m11;
      const t12 = m12; const t13 = m13; const t14 = m14; const t15 = m15;
      m0 = t2; m1 = t6; m2 = t3; m3 = t10; m4 = t7; m5 = t0; m6 = t4; m7 = t13;
      m8 = t1; m9 = t11; m10 = t12; m11 = t5; m12 = t9; m13 = t14; m14 = t15; m15 = t8;
    }
  }
  out[outOff] = s0 ^ s8;
  out[outOff + 1] = s1 ^ s9;
  out[outOff + 2] = s2 ^ s10;
  out[outOff + 3] = s3 ^ s11;
  out[outOff + 4] = s4 ^ s12;
  out[outOff + 5] = s5 ^ s13;
  out[outOff + 6] = s6 ^ s14;
  out[outOff + 7] = s7 ^ s15;
}

function blake3Base64(buf) {
  const len = buf.length;
  const compressChunk = (chunkOffset, chunkLen, chunkIndex, isRoot, out, outOff) => {
    B3_CV.set(BLAKE3_IV);
    const counterLo = chunkIndex >>> 0;
    const counterHi = Math.floor(chunkIndex / 0x100000000) >>> 0;
    const blocks = chunkLen === 0 ? 1 : (chunkLen + 63) >>> 6;
    for (let b = 0; b < blocks; b += 1) {
      const bOff = chunkOffset + (b << 6);
      const bLen = Math.min(64, chunkLen - (b << 6));
      B3_M.fill(0);
      const fullWords = bLen >>> 2;
      for (let w = 0; w < fullWords; w += 1) {
        const p = bOff + (w << 2);
        B3_M[w] = buf[p] | (buf[p + 1] << 8) | (buf[p + 2] << 16) | (buf[p + 3] << 24);
      }
      for (let i = fullWords << 2; i < bLen; i += 1) {
        B3_M[i >>> 2] |= buf[bOff + i] << ((i & 3) << 3);
      }
      let flags = 0;
      if (b === 0) flags |= 1;
      if (b === blocks - 1) {
        flags |= 2;
        if (isRoot) flags |= 8;
      }
      const isLastBlock = b === blocks - 1;
      blake3Compress(
        B3_CV,
        0,
        B3_M,
        counterLo,
        counterHi,
        bLen,
        flags,
        isLastBlock ? out : B3_CV,
        isLastBlock ? outOff : 0,
      );
    }
  };

  if (len <= 1024) {
    compressChunk(0, len, 0, true, B3_OUT, 0);
  } else {
    let stackLen = 0;
    let offset = 0;
    let chunkIndex = 0;
    while (offset < len) {
      const chunkLen = Math.min(1024, len - offset);
      const isLast = offset + chunkLen === len;
      compressChunk(offset, chunkLen, chunkIndex, false, B3_OUT, 0);
      offset += chunkLen;
      chunkIndex += 1;
      if (!isLast) {
        let total = chunkIndex;
        while ((total & 1) === 0) {
          stackLen -= 1;
          const off = stackLen * 8;
          for (let i = 0; i < 8; i += 1) {
            B3_PB[i] = B3_STACK[off + i];
            B3_PB[8 + i] = B3_OUT[i];
          }
          blake3Compress(BLAKE3_IV, 0, B3_PB, 0, 0, 64, 4, B3_OUT, 0);
          total >>>= 1;
        }
        B3_STACK.set(B3_OUT, stackLen * 8);
        stackLen += 1;
      } else {
        while (stackLen > 0) {
          stackLen -= 1;
          const off = stackLen * 8;
          for (let i = 0; i < 8; i += 1) {
            B3_PB[i] = B3_STACK[off + i];
            B3_PB[8 + i] = B3_OUT[i];
          }
          blake3Compress(BLAKE3_IV, 0, B3_PB, 0, 0, 64, stackLen === 0 ? 12 : 4, B3_OUT, 0);
        }
      }
    }
  }
  const out = Buffer.allocUnsafe(32);
  for (let i = 0; i < 8; i += 1) {
    out.writeUInt32LE(B3_OUT[i] >>> 0, i * 4);
  }
  return out.toString('base64');
}

// Decodes a `sha512-<base64>` SRI token into 128 lowercase hex characters, or `null`.
function sha512HexOf(sri) {
  if (typeof sri !== 'string' || !sri.startsWith('sha512-')) {
    return null;
  }
  try {
    const buf = Buffer.from(sri.slice(7), 'base64');
    if (buf.length !== 64) {
      return null;
    }
    return buf.toString('hex');
  } catch {
    return null;
  }
}

function isValidSliceRef(ref, bodySize) {
  return (
    Array.isArray(ref) &&
    ref.length === 3 &&
    Number.isInteger(ref[0]) &&
    Number.isInteger(ref[1]) &&
    ref[0] >= 0 &&
    ref[1] > 0 &&
    ref[0] + ref[1] <= bodySize &&
    typeof ref[2] === 'string'
  );
}

function isValidVersionTuple(entry, bodySize, enginesLen) {
  if (!Array.isArray(entry) || entry.length < 4 || entry.length > 7) {
    return false;
  }
  if (typeof entry[0] !== 'string') {
    return false;
  }
  if (
    !Number.isInteger(entry[1]) ||
    !Number.isInteger(entry[2]) ||
    entry[1] < 0 ||
    entry[2] <= 0 ||
    entry[1] + entry[2] > bodySize ||
    typeof entry[3] !== 'string'
  ) {
    return false;
  }
  if (entry.length >= 5 && entry[4] !== 0 && entry[4] !== 1) {
    return false;
  }
  if (
    entry.length >= 6 &&
    (!Number.isInteger(entry[5]) || entry[5] < -1 || entry[5] >= enginesLen)
  ) {
    return false;
  }
  if (entry.length >= 7 && (!Array.isArray(entry[6]) || entry[6].length > 1)) {
    return false;
  }
  return true;
}

function isValidOtherMap(other, bodySize) {
  if (other === undefined) {
    return true;
  }
  if (!other || typeof other !== 'object' || Array.isArray(other)) {
    return false;
  }
  for (const key of Object.keys(other)) {
    if (!isValidSliceRef(other[key], bodySize)) {
      return false;
    }
  }
  return true;
}

function isValidSubVersions(sub, bodySize, enginesLen) {
  if (sub === undefined) {
    return true;
  }
  if (!sub || typeof sub !== 'object' || Array.isArray(sub)) {
    return false;
  }
  if (!Array.isArray(sub.keys) || !sub.keys.every((k) => typeof k === 'string')) {
    return false;
  }
  if (sub.versions !== undefined) {
    if (!Array.isArray(sub.versions)) {
      return false;
    }
    for (const entry of sub.versions) {
      if (!isValidVersionTuple(entry, bodySize, enginesLen)) {
        return false;
      }
    }
  }
  if (!isValidOtherMap(sub.other, bodySize)) {
    return false;
  }
  return true;
}

function validatePackumentIndex(data, sha512, bodySize) {
  if (!data || typeof data !== 'object' || Array.isArray(data)) {
    return false;
  }
  if (data.v !== PACKUMENT_INDEX_VERSION) {
    return false;
  }
  if (data.integrity !== sha512) {
    return false;
  }
  if (!Number.isInteger(data.bodySize) || data.bodySize !== bodySize) {
    return false;
  }
  if (!Array.isArray(data.keys) || !data.keys.every((k) => typeof k === 'string')) {
    return false;
  }
  if (data.engines !== undefined && !Array.isArray(data.engines)) {
    return false;
  }
  const enginesLen = Array.isArray(data.engines) ? data.engines.length : 0;
  if (data.versions !== undefined) {
    if (!Array.isArray(data.versions)) {
      return false;
    }
    for (const entry of data.versions) {
      if (!isValidVersionTuple(entry, bodySize, enginesLen)) {
        return false;
      }
    }
  }
  if (!isValidOtherMap(data.other, bodySize)) {
    return false;
  }
  if (!isValidSubVersions(data.stagedVersions, bodySize, enginesLen)) {
    return false;
  }
  if (!isValidSubVersions(data.policyRestrictions, bodySize, enginesLen)) {
    return false;
  }
  return true;
}

async function readPackumentIndexFile(fs, indexPath) {
  let handle;
  try {
    handle = await fs.promises.open(indexPath, 'r');
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return { kind: 'missing' };
    }
    return { kind: 'corrupt' };
  }
  try {
    const [stat, raw] = await Promise.all([handle.stat(), handle.readFile('utf8')]);
    if (!stat.isFile()) {
      return { kind: 'corrupt' };
    }
    return { kind: 'ok', data: JSON.parse(raw), mtimeMs: stat.mtimeMs };
  } catch {
    return { kind: 'corrupt' };
  } finally {
    await handle.close().catch(() => {});
  }
}

function readSliceSync(fs, bodyPath, bodySize, start, len, expectedHash) {
  if (
    !Number.isInteger(start) ||
    !Number.isInteger(len) ||
    start < 0 ||
    len <= 0 ||
    start + len > bodySize ||
    typeof expectedHash !== 'string'
  ) {
    return { ok: false };
  }
  let fd;
  try {
    fd = fs.openSync(bodyPath, 'r');
    const buf = Buffer.allocUnsafe(len);
    let offset = 0;
    while (offset < len) {
      const n = fs.readSync(fd, buf, offset, len - offset, start + offset);
      if (n <= 0) {
        return { ok: false };
      }
      offset += n;
    }
    if (blake3Base64(buf) !== expectedHash) {
      return { ok: false };
    }
    return { ok: true, value: JSON.parse(buf.toString('utf8')) };
  } catch {
    return { ok: false };
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {
        // Ignore close failures on read-only fd.
      }
    }
  }
}

function buildVersionMapLookup(entries) {
  const map = new Map();
  if (Array.isArray(entries)) {
    for (const entry of entries) {
      if (Array.isArray(entry) && typeof entry[0] === 'string') {
        map.set(entry[0], entry);
      }
    }
  }
  return map;
}

function createIndexedPackument({
  fs,
  crypto,
  index,
  sha512,
  bodyPath,
  indexPath,
  contentLength,
  onFallback,
  onCorruptBody,
}) {
  const packument = {};
  const engines = Array.isArray(index.engines) ? index.engines : [];
  const versionLookups = {
    versions: buildVersionMapLookup(index.versions),
    staged: buildVersionMapLookup(index.stagedVersions && index.stagedVersions.versions),
    restricted: buildVersionMapLookup(
      index.policyRestrictions && index.policyRestrictions.versions,
    ),
  };
  const loadedVersions = {
    versions: new Map(),
    staged: new Map(),
    restricted: new Map(),
  };
  let fullPackument = null;
  let standIn = null;
  let sliceReads = 0;

  function hydrateFullSync(isErrorFallback) {
    if (fullPackument !== null) {
      return fullPackument;
    }
    let raw;
    try {
      raw = fs.readFileSync(bodyPath);
    } catch (err) {
      onCorruptBody(err && err.code);
      throw err;
    }
    const actualSha512 = `sha512-${crypto.createHash('sha512').update(raw).digest('base64')}`;
    if (actualSha512 !== sha512) {
      onCorruptBody('EINTEGRITY');
      try {
        fs.unlinkSync(bodyPath);
      } catch {
        // Best-effort cleanup of corrupt blob, matching cacache.
      }
      const err = new Error(
        `${sha512} integrity checksum failed when using sha512: wanted ${sha512} but got ${actualSha512}`,
      );
      err.code = 'EINTEGRITY';
      throw err;
    }
    const parsed = JSON.parse(raw.toString('utf8'));
    if (isErrorFallback) {
      onFallback();
    }
    // Keep object identity for any version manifest already returned to callers.
    const preserve = (target, map) => {
      if (!target || typeof target !== 'object') {
        return;
      }
      for (const [ver, existing] of map) {
        if (Object.hasOwn(target, ver)) {
          target[ver] = existing;
        }
      }
    };
    preserve(parsed.versions, loadedVersions.versions);
    preserve(parsed.stagedVersions && parsed.stagedVersions.versions, loadedVersions.staged);
    preserve(
      parsed.policyRestrictions && parsed.policyRestrictions.versions,
      loadedVersions.restricted,
    );

    const savedContentLength = Object.hasOwn(packument, '_contentLength')
      ? packument._contentLength
      : undefined;
    for (const k of Object.keys(packument)) {
      delete packument[k];
    }
    for (const k of Object.keys(parsed)) {
      Object.defineProperty(packument, k, {
        value: parsed[k],
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    if (savedContentLength !== undefined) {
      packument._contentLength = savedContentLength;
    }
    fullPackument = parsed;
    indexedPackuments.delete(packument);
    return parsed;
  }

  function fullCollectionOf(parsed, col) {
    if (col === 'versions') {
      return parsed.versions;
    }
    if (col === 'staged') {
      return parsed.stagedVersions && parsed.stagedVersions.versions;
    }
    if (col === 'restricted') {
      return parsed.policyRestrictions && parsed.policyRestrictions.versions;
    }
    return null;
  }

  function loadVersion(col, ver) {
    const cache = loadedVersions[col];
    if (cache.has(ver)) {
      return cache.get(ver);
    }
    if (fullPackument !== null) {
      const target = fullCollectionOf(fullPackument, col);
      return target ? target[ver] : undefined;
    }
    const entry = versionLookups[col].get(ver);
    if (!entry) {
      return undefined;
    }
    // If a consumer is walking many versions (e.g. signature identity verification),
    // upgrade once to a full verified read instead of issuing thousands of separate preads.
    if (sliceReads >= PACKUMENT_HYDRATE_THRESHOLD) {
      const parsed = hydrateFullSync(false);
      const target = fullCollectionOf(parsed, col);
      return target ? target[ver] : undefined;
    }
    sliceReads += 1;
    const res = readSliceSync(fs, bodyPath, index.bodySize, entry[1], entry[2], entry[3]);
    if (!res.ok) {
      const parsed = hydrateFullSync(true);
      const target = fullCollectionOf(parsed, col);
      return target ? target[ver] : undefined;
    }
    cache.set(ver, res.value);
    return res.value;
  }

  function buildLazyVersionsObj(entries, col) {
    const obj = {};
    for (const entry of entries) {
      const ver = entry[0];
      Object.defineProperty(obj, ver, {
        enumerable: true,
        configurable: true,
        get() {
          const val = loadVersion(col, ver);
          Object.defineProperty(obj, ver, {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(obj, ver, {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    }
    return obj;
  }

  function defineLazySlice(target, prop, sliceRef, fullGetter) {
    Object.defineProperty(target, prop, {
      enumerable: true,
      configurable: true,
      get() {
        let val;
        if (fullPackument !== null) {
          val = fullGetter(fullPackument);
        } else {
          const res = readSliceSync(
            fs,
            bodyPath,
            index.bodySize,
            sliceRef[0],
            sliceRef[1],
            sliceRef[2],
          );
          if (!res.ok) {
            const parsed = hydrateFullSync(true);
            val = fullGetter(parsed);
          } else {
            val = res.value;
          }
        }
        Object.defineProperty(target, prop, {
          value: val,
          writable: true,
          enumerable: true,
          configurable: true,
        });
        return val;
      },
      set(val) {
        Object.defineProperty(target, prop, {
          value: val,
          writable: true,
          enumerable: true,
          configurable: true,
        });
      },
    });
  }

  function buildLazySubVersionsObj(subIndex, col, topKey) {
    const sub = {};
    const subKeys = Array.isArray(subIndex.keys) ? subIndex.keys : [];
    const subOther = subIndex.other || {};
    for (const k of subKeys) {
      if (k === 'versions' && Array.isArray(subIndex.versions)) {
        Object.defineProperty(sub, 'versions', {
          enumerable: true,
          configurable: true,
          get() {
            const val = buildLazyVersionsObj(subIndex.versions, col);
            Object.defineProperty(sub, 'versions', {
              value: val,
              writable: true,
              enumerable: true,
              configurable: true,
            });
            return val;
          },
          set(val) {
            Object.defineProperty(sub, 'versions', {
              value: val,
              writable: true,
              enumerable: true,
              configurable: true,
            });
          },
        });
      } else if (k === 'message' && Object.hasOwn(subIndex, 'message')) {
        sub.message = subIndex.message;
      } else if (Object.hasOwn(subOther, k)) {
        defineLazySlice(sub, k, subOther[k], (parsed) => parsed[topKey] && parsed[topKey][k]);
      }
    }
    return sub;
  }

  function buildStandInVersions(entries, col) {
    const out = {};
    for (const entry of entries) {
      const ver = entry[0];
      const deprecated = entry.length >= 5 && entry[4] === 1;
      const engIdx = entry.length >= 6 ? entry[5] : -1;
      const hasAlt = entry.length >= 7;
      const stub = {};
      if (!hasAlt) {
        stub.version = ver;
      } else if (Array.isArray(entry[6]) && entry[6].length === 1) {
        stub.version = entry[6][0];
      }
      if (deprecated) {
        stub.deprecated = true;
      }
      if (engIdx >= 0 && engIdx < engines.length) {
        stub.engines = engines[engIdx];
      }
      stub[STANDIN_META] = { col, key: ver, orig: stub };
      out[ver] = stub;
    }
    return out;
  }

  function getStandIn() {
    if (standIn !== null) {
      return standIn;
    }
    const obj = {};
    if (Object.hasOwn(index, 'name')) {
      obj.name = index.name;
    }
    if (Object.hasOwn(index, 'distTags')) {
      obj['dist-tags'] = index.distTags;
    }
    if (Object.hasOwn(index, 'time')) {
      obj.time = index.time;
    }
    if (Array.isArray(index.versions)) {
      obj.versions = buildStandInVersions(index.versions, 'versions');
    }
    if (index.stagedVersions && Array.isArray(index.stagedVersions.versions)) {
      obj.stagedVersions = {
        versions: buildStandInVersions(index.stagedVersions.versions, 'staged'),
      };
    }
    if (index.policyRestrictions) {
      const pr = {};
      if (Object.hasOwn(index.policyRestrictions, 'message')) {
        pr.message = index.policyRestrictions.message;
      }
      if (Array.isArray(index.policyRestrictions.versions)) {
        pr.versions = buildStandInVersions(index.policyRestrictions.versions, 'restricted');
      }
      obj.policyRestrictions = pr;
    }
    standIn = obj;
    return standIn;
  }

  const other = index.other || {};
  for (const key of index.keys) {
    if (key === 'name' && Object.hasOwn(index, 'name')) {
      packument.name = index.name;
    } else if (key === 'dist-tags' && Object.hasOwn(index, 'distTags')) {
      packument['dist-tags'] = index.distTags;
    } else if (key === 'time' && Object.hasOwn(index, 'time')) {
      packument.time = index.time;
    } else if (key === 'versions' && Array.isArray(index.versions)) {
      Object.defineProperty(packument, 'versions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazyVersionsObj(index.versions, 'versions');
          Object.defineProperty(packument, 'versions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'versions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (key === 'stagedVersions' && index.stagedVersions) {
      Object.defineProperty(packument, 'stagedVersions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazySubVersionsObj(index.stagedVersions, 'staged', 'stagedVersions');
          Object.defineProperty(packument, 'stagedVersions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'stagedVersions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (key === 'policyRestrictions' && index.policyRestrictions) {
      Object.defineProperty(packument, 'policyRestrictions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazySubVersionsObj(
            index.policyRestrictions,
            'restricted',
            'policyRestrictions',
          );
          Object.defineProperty(packument, 'policyRestrictions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'policyRestrictions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (Object.hasOwn(other, key)) {
      defineLazySlice(packument, key, other[key], (parsed) => parsed[key]);
    }
  }

  if (contentLength !== null && Number.isFinite(contentLength)) {
    packument._contentLength = contentLength;
  }

  indexedPackuments.set(packument, {
    getStandIn,
    loadVersion,
    hydrateFullSync,
    isHydrated: () => fullPackument !== null,
  });
  return packument;
}

// Resolution wrappers: npm repeats some pure work while it resolves a tree without a lockfile.
// Each wrapper returns what the function it wraps returns, and throws what it throws, for the
// module versions npm 10 to 12 ship.

// `npm-package-arg` asks `hosted-git-info`'s `fromUrl` about every spec, such as `^4.17.21`.
// For a spec with no `:`, `/` or `@`, `fromUrl` returns `undefined` in `hosted-git-info` 7 to 10:
// it isn't a GitHub shorthand (no `/`), and `parse-url.js` prefixes `//`, which `new URL` rejects
// twice, at the cost of two exceptions.
const HOSTED_GIT_URL_CHARS = /[:/@]/;
const HOSTED_GIT_MAJORS = new Set([7, 8, 9, 10]);

function wrapHostedGitFromUrl(fromUrl) {
  const wrapped = function npmReflinkFromUrl(giturl, opts) {
    if (typeof giturl === 'string' && !HOSTED_GIT_URL_CHARS.test(giturl)) {
      // `fromUrl` builds its cache key from `opts` first, and throws where this throws.
      JSON.stringify(opts || {});
      return undefined;
    }
    return fromUrl.apply(this, arguments);
  };
  wrapped.npmReflinkHostedGit = true;
  return wrapped;
}

// `semver.satisfies` parses its range again on every call, and `npm-pick-manifest` calls it once
// per published version. A `Range` depends only on its text and on the truthiness of `loose` and
// `includePrerelease`, which semver 7 also keys its comparator cache by, and `satisfies` never
// hands its `Range` to the caller.
const SEMVER_RANGE_OPTIONS = [
  Object.freeze({}),
  Object.freeze({ loose: true }),
  Object.freeze({ includePrerelease: true }),
  Object.freeze({ loose: true, includePrerelease: true }),
];
const SEMVER_RANGE_CACHE_MAX = 50000;

function wrapSemverSatisfies(satisfies, Range) {
  const ranges = new Map();
  const wrapped = function npmReflinkSatisfies(version, range, options) {
    if (typeof range !== 'string') {
      return satisfies(version, range, options);
    }
    // semver's `parseOptions`: no options, `loose` for a non-object, or the object's flags.
    let flags = 0;
    if (options) {
      flags =
        typeof options !== 'object'
          ? 1
          : (options.loose ? 1 : 0) | (options.includePrerelease ? 2 : 0);
    }
    const key = `${flags}${range}`;
    let parsed = ranges.get(key);
    if (parsed === undefined) {
      try {
        parsed = new Range(range, SEMVER_RANGE_OPTIONS[flags]);
      } catch {
        parsed = null;
      }
      if (ranges.size >= SEMVER_RANGE_CACHE_MAX) {
        ranges.clear();
      }
      ranges.set(key, parsed);
    }
    return parsed === null ? false : parsed.test(version);
  };
  wrapped.npmReflinkSatisfies = true;
  return wrapped;
}

// The major version of the package `name` that `base` resolves, or `null`.
function resolvedMajor(name, base) {
  try {
    const pkg = require(require.resolve(`${name}/package.json`, { paths: [base] }));
    const major = Number.parseInt(String(pkg.version), 10);
    return Number.isInteger(major) ? major : null;
  } catch {
    return null;
  }
}

// Wraps `fromUrl` on each `hosted-git-info` that npm's copies of `npm-package-arg` load, and
// `satisfies` on each semver 7 npm's resolution code loads. Both are looked up on the export at
// each call, so wrapping works whenever it happens. Idempotent.
let resolutionWrappersInstalled = false;
function installResolutionWrappers(path, npmDir) {
  if (resolutionWrappersInstalled) {
    return;
  }
  resolutionWrappersInstalled = true;
  const dirOf = (name, base) => {
    try {
      return path.dirname(require.resolve(`${name}/package.json`, { paths: [base] }));
    } catch {
      return null;
    }
  };
  const bases = new Set([npmDir]);
  for (const name of ['pacote', '@npmcli/arborist', 'npm-pick-manifest', 'npm-package-arg']) {
    const dir = dirOf(name, npmDir);
    if (dir) {
      bases.add(dir);
    }
  }
  for (const name of ['pacote', '@npmcli/arborist', 'npm-pick-manifest']) {
    const dir = dirOf(name, npmDir);
    const npa = dir && dirOf('npm-package-arg', dir);
    if (npa) {
      bases.add(npa);
    }
  }
  const wrapped = { 'hosted-git-info': 0, semver: 0 };
  const wrapEach = (name, majors, wrap) => {
    const seen = new Set();
    for (const base of bases) {
      let modPath;
      try {
        modPath = require.resolve(name, { paths: [base] });
      } catch {
        continue;
      }
      if (seen.has(modPath)) {
        continue;
      }
      seen.add(modPath);
      if (!majors.has(resolvedMajor(name, base))) {
        continue;
      }
      try {
        if (wrap(require(modPath))) {
          wrapped[name] += 1;
        }
      } catch (err) {
        debugLog(`resolution wrappers: ${name}: ${err && err.message}`);
      }
    }
  };
  wrapEach('hosted-git-info', HOSTED_GIT_MAJORS, (hosted) => {
    if (typeof hosted.fromUrl !== 'function' || hosted.fromUrl.npmReflinkHostedGit) {
      return false;
    }
    hosted.fromUrl = wrapHostedGitFromUrl(hosted.fromUrl);
    return true;
  });
  wrapEach('semver', new Set([7]), (semver) => {
    if (
      typeof semver.satisfies !== 'function' ||
      semver.satisfies.npmReflinkSatisfies ||
      typeof semver.Range !== 'function'
    ) {
      return false;
    }
    semver.satisfies = wrapSemverSatisfies(semver.satisfies, semver.Range);
    return true;
  });
  debugLog(
    `resolution wrappers: hosted-git-info=${wrapped['hosted-git-info']} semver=${wrapped.semver}`,
  );
}

// `npm-pick-manifest` 9 to 12 reads these options, and returns a manifest from the packument's
// `versions`, `stagedVersions` or `policyRestrictions`, normalized in place, unless `avoid` or
// `avoidStrict` makes it return a copy. The key of a pick it returns the same object for, as long as
// the packument doesn't change, or `null`. npm's code changes no packument and no field of a
// manifest a pick reads (`deprecated`, `engines`).
function pickCacheKey(wanted, opts) {
  if (!opts || typeof opts !== 'object' || opts.avoid || opts.avoidStrict) {
    return null;
  }
  const tag = (value) =>
    value === undefined
      ? 'u'
      : value === null
        ? 'n'
        : typeof value === 'string'
          ? `s${value}`
          : null;
  const { defaultTag, before, nodeVersion, npmVersion, includeStaged } = opts;
  let beforeKey;
  if (!before) {
    beforeKey = 'f';
  } else if (typeof before === 'string' || typeof before === 'number' || before instanceof Date) {
    beforeKey = `t${+new Date(before)}`;
  } else {
    return null;
  }
  const parts = [tag(wanted), tag(defaultTag), tag(nodeVersion), tag(npmVersion)];
  if (parts.includes(null)) {
    return null;
  }
  parts.push(beforeKey, includeStaged ? '1' : '0');
  return JSON.stringify(parts);
}

// `pick` (`npm-pick-manifest`'s export, or a wrapper of it) that returns the manifest it returned
// before for the same packument object and `pickCacheKey`. It returns no copy, and throws anew.
function cachePicks(pick) {
  const picks = new WeakMap();
  return function npmReflinkPickManifest(packument, wanted, opts = {}) {
    const key = packument && typeof packument === 'object' ? pickCacheKey(wanted, opts) : null;
    if (key === null) {
      return pick(packument, wanted, opts);
    }
    let byKey = picks.get(packument);
    const known = byKey && byKey.get(key);
    if (known !== undefined) {
      return known;
    }
    const picked = pick(packument, wanted, opts);
    if (picked && typeof picked === 'object') {
      if (!byKey) {
        byKey = new Map();
        picks.set(packument, byKey);
      }
      byKey.set(key, picked);
    }
    return picked;
  };
}

// Wraps `npm-pick-manifest` and `npm-registry-fetch` in `require.cache` before `pacote` loads.
// Idempotent across calls; `attachPackumentIndexRuntime` wires up the worker queue and debug stats
// once `installExtractHook` starts.
function installPackumentIndexHook(fs, path, npmDir) {
  if (process.env.NPM_REFLINK_PACKUMENT_INDEX === '0') {
    return null;
  }
  if (packumentIndexState) {
    return packumentIndexState;
  }
  const storeRoot = storeRootOf(path);
  if (!storeRoot) {
    return null;
  }
  let pacoteDir;
  try {
    pacoteDir = path.dirname(require.resolve('pacote', { paths: [npmDir] }));
  } catch {
    return null;
  }
  const searchPaths = [pacoteDir, npmDir];
  const resolveAll = (modName) => {
    const out = new Set();
    for (const base of searchPaths) {
      try {
        out.add(require.resolve(modName, { paths: [base] }));
      } catch {
        // Try next search path.
      }
    }
    return [...out];
  };

  const pickPaths = resolveAll('npm-pick-manifest');
  const fetchPaths = resolveAll('npm-registry-fetch');
  if (pickPaths.length === 0 || fetchPaths.length === 0) {
    return null;
  }
  let normalizeBin = null;
  try {
    normalizeBin = require(
      require.resolve('npm-normalize-package-bin', {
        paths: [path.dirname(pickPaths[0]), npmDir],
      }),
    );
  } catch {
    return null;
  }
  if (typeof normalizeBin !== 'function') {
    return null;
  }

  const crypto = require('node:crypto');
  const state = {
    stats: { hit: 0, miss: 0, fallback: 0, ingested: 0 },
    queueIndex: null,
    ingestRawPackument: null,
    queued: new Map(),
    pendingQueue: [],
  };

  const enqueueIndex = (sha512, cachePath, force) => {
    const prev = state.queued.get(sha512);
    if (prev === true || (prev === false && !force)) {
      return;
    }
    state.queued.set(sha512, Boolean(force));
    if (state.queueIndex) {
      state.queueIndex(sha512, cachePath, Boolean(force));
    } else {
      state.pendingQueue.push([sha512, cachePath, Boolean(force)]);
    }
  };

  const makeIndexedCallbacks = (sha512, cachePath, cacheKey, indexPath) => ({
    onFallback: () => {
      state.stats.fallback += 1;
      enqueueIndex(sha512, cachePath, true);
    },
    onCorruptBody: (errCode) => {
      state.stats.fallback += 1;
      try {
        fs.unlinkSync(indexPath);
      } catch {
        // Best-effort cleanup of stale index.
      }
      if ((errCode === 'ENOENT' || errCode === 'EINTEGRITY') && cacheKey) {
        try {
          const keyHash = crypto.createHash('sha256').update(cacheKey).digest('hex');
          const bucketPath = path.join(
            cachePath,
            'index-v5',
            keyHash.slice(0, 2),
            keyHash.slice(2, 4),
            keyHash.slice(4),
          );
          fs.rmSync(bucketPath, { recursive: true, force: true });
        } catch {
          // Best-effort HTTP cache invalidation, matching make-fetch-happen.
        }
      }
    },
  });

  // Cold packument Rust ingestion: intercept `minipass-fetch` and `make-fetch-happen`'s
  // `CacheEntry.prototype.store` BEFORE `npm-registry-fetch` loads so eligible cold/updated
  // packument misses skip main-thread `minizlib` decompression, `ssri` SHA-512, `cacache` stream
  // writes, and full-document `JSON.parse`, while keeping HTTP transport, headers, retries,
  // redirects, `CachePolicy`, and `_cacache` index metadata in npm (ADR 0002, ADR 0006).
  const RAW_PACKUMENT = Symbol('npmReflinkRawPackument');
  const RUST_PACKUMENT_STORE = Symbol('npmReflinkRustPackumentStore');
  const KEEP_CACHE_REQ_HEADERS = [
    'accept-charset',
    'accept-encoding',
    'accept-language',
    'accept',
    'cache-control',
  ];
  const KEEP_CACHE_RES_HEADERS = [
    'cache-control',
    'content-encoding',
    'content-language',
    'content-type',
    'date',
    'etag',
    'expires',
    'last-modified',
    'link',
    'location',
    'pragma',
    'vary',
  ];
  const buildCacheMetadata = (request, response, options) => {
    const metadata = {
      time: Date.now(),
      url: request.url,
      reqHeaders: {},
      resHeaders: {},
      options: {
        compress: options.compress != null ? options.compress : request.compress,
      },
    };
    if (response.status !== 200 && response.status !== 304) {
      metadata.status = response.status;
    }
    for (const name of KEEP_CACHE_REQ_HEADERS) {
      if (request.headers.has(name)) {
        metadata.reqHeaders[name] = request.headers.get(name);
      }
    }
    const host = request.headers.get('host');
    try {
      const parsedUrl = new URL(request.url);
      if (host && parsedUrl.host !== host) {
        metadata.reqHeaders.host = host;
      }
    } catch {
      // Ignore unparseable URL; make-fetch-happen already validated it.
    }
    if (response.headers.has('vary')) {
      const vary = response.headers.get('vary');
      if (vary !== '*') {
        for (const name of vary.trim().toLowerCase().split(/\s*,\s*/)) {
          if (request.headers.has(name)) {
            metadata.reqHeaders[name] = request.headers.get(name);
          }
        }
      }
    }
    for (const name of KEEP_CACHE_RES_HEADERS) {
      if (response.headers.has(name)) {
        metadata.resHeaders[name] = response.headers.get(name);
      }
    }
    if (Array.isArray(options.cacheAdditionalHeaders)) {
      for (const name of options.cacheAdditionalHeaders) {
        if (response.headers.has(name)) {
          metadata.resHeaders[name] = response.headers.get(name);
        }
      }
    }
    return metadata;
  };

  let coldHelpers = null;
  let coldSeq = 0;
  const createdTmpDirs = new Set();

  const responseInitFrom = (res) => ({
    url: res.url,
    status: res.status,
    statusText: res.statusText,
    headers: res.headers,
    size: res.size,
    timeout: res.timeout,
    counter: res.redirected ? 1 : 0,
    trailer: res.trailer,
  });

  // Restore minipass-fetch's exact content-encoding decompression for any
  // response excluded from the Rust packument path (non-200 error bodies,
  // deflate/br bodies, or non-storable responses), preserving its 204/304
  // no-decode exceptions.
  const decodeMinipassResponse = (res, helpers) => {
    if (!res || !res.body || !helpers || res.status === 204 || res.status === 304) {
      return res;
    }
    const codings = res.headers ? res.headers.get('content-encoding') : null;
    if (codings === null) {
      return res;
    }
    if (codings === 'gzip' || codings === 'x-gzip') {
      const unzip = new helpers.minizlib.Gunzip({
        flush: helpers.minizlib.constants.Z_SYNC_FLUSH,
        finishFlush: helpers.minizlib.constants.Z_SYNC_FLUSH,
      });
      res.body.on('error', (er) => unzip.emit('error', er));
      return new helpers.origMpFetch.Response(res.body.pipe(unzip), responseInitFrom(res));
    }
    if (codings === 'deflate' || codings === 'x-deflate') {
      return new Promise((resolve) => {
        let settled = false;
        res.body.once('data', (chunk) => {
          if (settled) {
            return;
          }
          settled = true;
          const dec =
            (chunk[0] & 0x0f) === 0x08
              ? new helpers.minizlib.Inflate()
              : new helpers.minizlib.InflateRaw();
          res.body.on('error', (er) => dec.emit('error', er));
          dec.write(chunk);
          res.body.pipe(dec);
          resolve(new helpers.origMpFetch.Response(dec, responseInitFrom(res)));
        });
        res.body.once('end', () => {
          if (!settled) {
            settled = true;
            resolve(res);
          }
        });
        res.body.once('error', (er) => {
          if (!settled) {
            settled = true;
            const errBody = new helpers.Minipass();
            errBody.once('resume', () => errBody.emit('error', er));
            resolve(new helpers.origMpFetch.Response(errBody, responseInitFrom(res)));
          }
        });
      });
    }
    if (codings === 'br') {
      const dec = new helpers.minizlib.BrotliDecompress();
      res.body.on('error', (er) => dec.emit('error', er));
      return new helpers.origMpFetch.Response(res.body.pipe(dec), responseInitFrom(res));
    }
    return res;
  };

  const restoreCompressedResponse = (res, helpers) => {
    const rawInfo = res && res[RAW_PACKUMENT];
    if (!rawInfo || !helpers) {
      return res;
    }
    delete res[RAW_PACKUMENT];
    return decodeMinipassResponse(res, helpers);
  };

  try {
    const fetchBase = path.dirname(fetchPaths[0]);
    const mfhPath = require.resolve('make-fetch-happen', { paths: [fetchBase, npmDir] });
    const mfhDir = path.dirname(mfhPath);
    const mpFetchPath = require.resolve('minipass-fetch', { paths: [mfhDir, fetchBase, npmDir] });
    const cacachePath = require.resolve('cacache', { paths: [mfhDir, fetchBase, npmDir] });
    const minizlibPath = require.resolve('minizlib', {
      paths: [path.dirname(mpFetchPath), mfhDir, npmDir],
    });
    const minipassPath = require.resolve('minipass', {
      paths: [mfhDir, path.dirname(mpFetchPath), npmDir],
    });
    const mpFlushPath = require.resolve('minipass-flush', { paths: [mfhDir, npmDir] });
    const entryPath = path.join(mfhDir, 'cache', 'entry.js');
    const policyPath = path.join(mfhDir, 'cache', 'policy.js');
    const pipelinePath = path.join(mfhDir, 'pipeline.js');

    const origMpFetch = require(mpFetchPath);
    const cacacheMod = require(cacachePath);
    const minizlibMod = require(minizlibPath);
    const { Minipass } = require(minipassPath);
    const MinipassFlush = require(mpFlushPath);
    const CachePolicy = require(policyPath);
    const CachingMinipassPipeline = require(pipelinePath);

    const helpers = {
      origMpFetch,
      cacacheMod,
      minizlib: minizlibMod,
      Minipass,
      MinipassFlush,
      CachePolicy,
      CachingMinipassPipeline,
    };

    const isDefaultSha512 = (algos) =>
      !algos || (Array.isArray(algos) && algos.length === 1 && algos[0] === 'sha512');

    if (
      typeof origMpFetch === 'function' &&
      typeof origMpFetch.Headers === 'function' &&
      typeof origMpFetch.Response === 'function' &&
      typeof origMpFetch.FetchError === 'function' &&
      typeof cacacheMod.put === 'function' &&
      typeof cacacheMod.put.stream === 'function' &&
      cacacheMod.index &&
      typeof cacacheMod.index.insert === 'function' &&
      typeof CachePolicy.storable === 'function'
    ) {
      if (!origMpFetch.npmReflinkColdPackument) {
        const wrappedMpFetch = function npmReflinkMinipassFetch(req, opts) {
          const eligible =
            Boolean(state.ingestRawPackument) &&
            req &&
            typeof req === 'object' &&
            req.headers &&
            typeof req.headers.get === 'function' &&
            req.method === 'GET' &&
            req.compress === true &&
            req.headers.get('pacote-req-type') === 'packument' &&
            opts &&
            typeof opts.cachePath === 'string' &&
            opts.cachePath.length > 0 &&
            !opts.integrity &&
            isDefaultSha512(opts.algorithms) &&
            CachePolicy.storable(req, opts);
          if (!eligible) {
            return origMpFetch.apply(this, arguments);
          }
          const nextHeaders = new origMpFetch.Headers(req.headers);
          if (!nextHeaders.has('accept-encoding')) {
            nextHeaders.set('accept-encoding', 'gzip,deflate');
          }
          const nextOpts = { ...opts, headers: nextHeaders, compress: false };
          return origMpFetch.call(this, req, nextOpts).then((res) => {
            if (!res || !res.body) {
              return res;
            }
            if (res.status === 200) {
              const codings = res.headers ? res.headers.get('content-encoding') : null;
              if (
                codings === null ||
                codings === 'gzip' ||
                codings === 'x-gzip' ||
                (codings !== 'deflate' && codings !== 'x-deflate' && codings !== 'br')
              ) {
                res[RAW_PACKUMENT] = {
                  encoding: codings === 'gzip' || codings === 'x-gzip' ? codings : 'identity',
                  rawBody: res.body,
                };
                return res;
              }
            }
            return decodeMinipassResponse(res, helpers);
          });
        };
        Object.assign(wrappedMpFetch, origMpFetch);
        wrappedMpFetch.npmReflinkColdPackument = true;
        if (require.cache[mpFetchPath]) {
          require.cache[mpFetchPath].exports = wrappedMpFetch;
        }
      }

      const CacheEntry = require(entryPath);
      if (
        CacheEntry &&
        CacheEntry.prototype &&
        typeof CacheEntry.prototype.store === 'function' &&
        !CacheEntry.prototype.store.npmReflinkColdPackument
      ) {
        const origStore = CacheEntry.prototype.store;
        CacheEntry.prototype.store = async function npmReflinkCacheEntryStore(status) {
          const rawInfo = this.response && this.response[RAW_PACKUMENT];
          if (
            !rawInfo ||
            !state.ingestRawPackument ||
            !isDefaultSha512(this.options && this.options.algorithms) ||
            this.request.method !== 'GET' ||
            this.response.status !== 200 ||
            !this.policy.storable()
          ) {
            if (rawInfo) {
              const restored = restoreCompressedResponse(this.response, helpers);
              const freshEntry = new this.constructor({
                request: this.request,
                response: restored,
                options: this.options,
              });
              return origStore.call(freshEntry, status);
            }
            return origStore.call(this, status);
          }

          delete this.response[RAW_PACKUMENT];
          const metadata = buildCacheMetadata(this.request, this.response, this.options);
          const cachePath = this.options.cachePath;
          const cacheKey = this.key;
          const rawBody = rawInfo.rawBody;
          const encoding = rawInfo.encoding;
          const respUrl = this.response.url;
          const respTimeout = this.response.timeout || 0;
          const cacheSizeHeader = this.response.headers.get('content-length');
          const cacheOpts = {
            algorithms: this.options.algorithms,
            metadata,
            size: cacheSizeHeader,
            integrity: this.options.integrity,
          };

          this.response.headers.set('x-local-cache', encodeURIComponent(cachePath));
          this.response.headers.set('x-local-cache-key', encodeURIComponent(cacheKey));
          this.response.headers.set('x-local-cache-mode', 'stream');
          this.response.headers.set('x-local-cache-status', status);
          this.response.headers.set('x-local-cache-time', new Date().toISOString());

          let bodyClaimed = false;
          let rawError = null;
          rawBody.on('error', (er) => {
            if (!rawError) {
              rawError = er;
            }
          });

          // Lazy fallback stream for any caller that reads `res.body`, `res.text()`, or
          // `res.buffer()` instead of `res.json()`: restores normal decompression + cacache write.
          let cacheWriteResolve;
          let cacheWriteReject;
          const cacheWritePromise = new Promise((resolve, reject) => {
            cacheWriteResolve = resolve;
            cacheWriteReject = reject;
          }).catch((err) => {
            fallbackBody.emit('error', err);
          });
          const fallbackBody = new CachingMinipassPipeline(
            { events: ['integrity', 'size'] },
            new MinipassFlush({
              flush() {
                return cacheWritePromise;
              },
            }),
          );
          fallbackBody.hasIntegrityEmitter = true;

          const onFallbackResume = () => {
            if (bodyClaimed) {
              return;
            }
            bodyClaimed = true;
            if (rawError) {
              fallbackBody.emit('error', rawError);
              return;
            }
            const decoded =
              encoding === 'gzip' || encoding === 'x-gzip'
                ? (() => {
                    const unzip = new minizlibMod.Gunzip({
                      flush: minizlibMod.constants.Z_SYNC_FLUSH,
                      finishFlush: minizlibMod.constants.Z_SYNC_FLUSH,
                    });
                    rawBody.on('error', (er) => unzip.emit('error', er));
                    return rawBody.pipe(unzip);
                  })()
                : rawBody;
            const tee = new Minipass();
            const cacheStream = cacacheMod.put.stream(cachePath, cacheKey, cacheOpts);
            cacheStream.on('integrity', (i) => fallbackBody.emit('integrity', i));
            cacheStream.on('size', (s) => fallbackBody.emit('size', s));
            tee.pipe(cacheStream);
            cacheStream.promise().then(cacheWriteResolve, cacheWriteReject);
            fallbackBody.unshift(tee);
            fallbackBody.unshift(decoded);
          };
          fallbackBody.once('resume', onFallbackResume);
          fallbackBody.once('end', () => fallbackBody.removeListener('resume', onFallbackResume));

          const res = new origMpFetch.Response(fallbackBody, {
            url: respUrl,
            status: this.response.status,
            headers: this.response.headers,
            counter: this.options.counter,
            timeout: respTimeout,
          });
          res[RUST_PACKUMENT_STORE] = true;

          const parseJsonOrThrow = (text) => {
            try {
              return JSON.parse(text);
            } catch (er) {
              throw new origMpFetch.FetchError(
                `invalid json response body at ${respUrl} reason: ${er.message}`,
                'invalid-json',
              );
            }
          };

          const jsFallbackFromRawBuf = async (rawBuf) => {
            let uncompressed = rawBuf;
            if (encoding === 'gzip' || encoding === 'x-gzip') {
              try {
                uncompressed = await new Promise((resolve, reject) => {
                  const unzip = new minizlibMod.Gunzip({
                    flush: minizlibMod.constants.Z_SYNC_FLUSH,
                    finishFlush: minizlibMod.constants.Z_SYNC_FLUSH,
                  });
                  unzip.on('error', reject);
                  unzip.concat().then(resolve, reject);
                  unzip.end(rawBuf);
                });
              } catch (er) {
                throw new origMpFetch.FetchError(
                  `Invalid response body while trying to fetch ${respUrl}: ${er.message}`,
                  'system',
                  er,
                );
              }
            }
            try {
              const written = await cacacheMod.put(cachePath, cacheKey, uncompressed, {
                algorithms: this.options.algorithms,
                metadata,
                size: uncompressed.length,
              });
              const sha512 = pickSha512(written && String(written));
              if (sha512) {
                enqueueIndex(sha512, cachePath, false);
              }
            } catch {
              // Best-effort cache write, matching make-fetch-happen.
            }
            return parseJsonOrThrow(uncompressed.toString('utf8'));
          };

          res.json = async function npmReflinkRustColdJson() {
            if (bodyClaimed || res.bodyUsed) {
              throw new TypeError(`body used already for: ${respUrl}`);
            }
            bodyClaimed = true;
            fallbackBody.removeListener('resume', onFallbackResume);
            if (rawError) {
              if (rawError.name === 'AbortError' || rawError.name === 'FetchError') {
                throw rawError;
              }
              throw new origMpFetch.FetchError(
                `Invalid response while trying to fetch ${respUrl}: ${rawError.message}`,
                'system',
                rawError,
              );
            }

            let resTimer = null;
            if (respTimeout > 0 && rawBody.writable) {
              resTimer = setTimeout(() => {
                rawBody.emit(
                  'error',
                  new origMpFetch.FetchError(
                    `Response timeout while trying to fetch ${respUrl} (over ${respTimeout}ms)`,
                    'body-timeout',
                  ),
                );
              }, respTimeout);
              if (resTimer.unref) {
                resTimer.unref();
              }
            }

            let rawBuf;
            try {
              rawBuf = await rawBody.concat();
            } catch (er) {
              if (er && (er.name === 'AbortError' || er.name === 'FetchError')) {
                throw er;
              }
              throw new origMpFetch.FetchError(
                `Invalid response body while trying to fetch ${respUrl}: ${er && er.message}`,
                'system',
                er,
              );
            } finally {
              if (resTimer) {
                clearTimeout(resTimer);
              }
            }

            const tmpDir = path.join(cachePath, 'tmp');
            const tmpFile = path.join(tmpDir, `npm-reflink-pk-${process.pid}-${++coldSeq}.tmp`);
            let wroteTmp = false;
            try {
              if (!createdTmpDirs.has(tmpDir)) {
                await fs.promises.mkdir(tmpDir, { recursive: true });
                createdTmpDirs.add(tmpDir);
              }
              try {
                await fs.promises.writeFile(tmpFile, rawBuf, { mode: 0o600 });
              } catch (err) {
                if (err && err.code === 'ENOENT') {
                  await fs.promises.mkdir(tmpDir, { recursive: true });
                  await fs.promises.writeFile(tmpFile, rawBuf, { mode: 0o600 });
                } else {
                  throw err;
                }
              }
              wroteTmp = true;

              const out = await state.ingestRawPackument(tmpFile, encoding, cachePath);
              if (out && out.ok && out.integrity && out.bodyPath) {
                wroteTmp = false;
                try {
                  await cacacheMod.index.insert(cachePath, cacheKey, out.integrity, {
                    size: out.size,
                    metadata,
                  });
                } catch {
                  // Best-effort cache index insert, matching make-fetch-happen.
                }
                if (out.indexed && out.indexPath) {
                  const idxRes = await readPackumentIndexFile(fs, out.indexPath);
                  if (
                    idxRes.kind === 'ok' &&
                    validatePackumentIndex(idxRes.data, out.integrity, out.size)
                  ) {
                    state.stats.ingested += 1;
                    return createIndexedPackument({
                      fs,
                      crypto,
                      index: idxRes.data,
                      sha512: out.integrity,
                      bodyPath: out.bodyPath,
                      indexPath: out.indexPath,
                      contentLength: out.size,
                      ...makeIndexedCallbacks(out.integrity, cachePath, cacheKey, out.indexPath),
                    });
                  }
                  state.stats.fallback += 1;
                  enqueueIndex(out.integrity, cachePath, true);
                }
                const rawJson = await fs.promises.readFile(out.bodyPath, 'utf8');
                return parseJsonOrThrow(rawJson);
              }
              if (out && out.code === 'EDECOMPRESS') {
                // Rust's gzip decoder validates trailers strictly, while
                // minipass-fetch uses Z_SYNC_FLUSH and accepts some truncated
                // streams. Let npm's own Gunzip decoder decide parity.
                wroteTmp = false;
                state.stats.fallback += 1;
                debugLog(`cold packument rust decode fallback: ${out.error}`);
              }
            } catch (err) {
              if (err && (err.name === 'FetchError' || err.name === 'AbortError')) {
                throw err;
              }
              debugLog(`cold packument rust ingest fallback: ${err && err.message}`);
            } finally {
              if (wroteTmp) {
                fs.promises.unlink(tmpFile).catch(() => {});
              }
            }

            return jsFallbackFromRawBuf(rawBuf);
          };
          return res;
        };
        CacheEntry.prototype.store.npmReflinkColdPackument = true;
        coldHelpers = helpers;
        debugLog('cold packument rust ingest hook installed');
      }
    }
  } catch (err) {
    debugLog(`cold packument rust ingest hook disabled: ${err && err.message}`);
  }

  let pickWrapped = false;
  for (const pickPath of pickPaths) {
    let origPick;
    try {
      origPick = require(pickPath);
    } catch {
      continue;
    }
    if (typeof origPick !== 'function') {
      continue;
    }
    if (origPick.npmReflinkPackumentIndex) {
      pickWrapped = true;
      continue;
    }
    // Resolution Prefetch and Arborist pick the same versions from the same packument objects.
    const wrappedPick = cachePicks((packument, wanted, opts) => {
      const idxState = packument && typeof packument === 'object' ? indexedPackuments.get(packument) : null;
      if (!idxState) {
        return origPick(packument, wanted, opts);
      }
      const pickedStandIn = origPick(idxState.getStandIn(), wanted, opts);
      const meta = pickedStandIn && pickedStandIn[STANDIN_META];
      if (!meta) {
        idxState.hydrateFullSync(true);
        return origPick(packument, wanted, opts);
      }
      const realManifest = idxState.loadVersion(meta.col, meta.key);
      if (idxState.isHydrated()) {
        return origPick(packument, wanted, opts);
      }
      if (pickedStandIn !== meta.orig) {
        const copy = { ...realManifest };
        for (const k of Object.keys(pickedStandIn)) {
          if (!Object.hasOwn(meta.orig, k)) {
            copy[k] = pickedStandIn[k];
          }
        }
        return normalizeBin(copy);
      }
      return normalizeBin(realManifest);
    });
    Object.assign(wrappedPick, origPick);
    wrappedPick.npmReflinkPackumentIndex = true;
    if (require.cache[pickPath]) {
      require.cache[pickPath].exports = wrappedPick;
      pickWrapped = true;
    }
  }
  if (!pickWrapped) {
    return null;
  }

  let fetchWrapped = false;
  for (const fetchPath of fetchPaths) {
    let origFetch;
    try {
      origFetch = require(fetchPath);
    } catch {
      continue;
    }
    if (typeof origFetch !== 'function') {
      continue;
    }
    if (origFetch.npmReflinkPackumentIndex) {
      fetchWrapped = true;
      continue;
    }
    const wrappedFetch = function npmReflinkRegFetch(uri, opts) {
      const promise = origFetch.apply(this, arguments);
      const isPackument = Boolean(
        opts && opts.headers && opts.headers['pacote-req-type'] === 'packument',
      );
      if (!isPackument) {
        return promise;
      }
      return promise.then((res) => {
        if (res && res[RAW_PACKUMENT] && !res[RUST_PACKUMENT_STORE]) {
          res = restoreCompressedResponse(res, coldHelpers);
        }
        if (!res || !res.headers || typeof res.json !== 'function') {
          return res;
        }
        const status = res.headers.get('x-local-cache-status');
        const rawCache = res.headers.get('x-local-cache');
        if (!rawCache) {
          return res;
        }
        let cachePath;
        try {
          cachePath = decodeURIComponent(rawCache);
        } catch {
          return res;
        }
        if (status === 'hit' || status === 'stale' || status === 'revalidated') {
          const rawHash = res.headers.get('x-local-cache-hash');
          const rawKey = res.headers.get('x-local-cache-key');
          let cacheHash = null;
          let cacheKey = null;
          try {
            cacheHash = rawHash ? decodeURIComponent(rawHash) : null;
          } catch {
            cacheHash = null;
          }
          try {
            cacheKey = rawKey ? decodeURIComponent(rawKey) : null;
          } catch {
            cacheKey = null;
          }
          const sha512 = pickSha512(cacheHash);
          const hex = sha512HexOf(sha512);
          if (!sha512 || !hex) {
            return res;
          }
          const indexPath = path.join(storeRoot, 'v2', 'packument', hex.slice(0, 2), hex.slice(2));
          const bodyPath = path.join(
            cachePath,
            'content-v2',
            'sha512',
            hex.slice(0, 2),
            hex.slice(2, 4),
            hex.slice(4),
          );
          const origJson = res.json.bind(res);
          res.json = async function npmReflinkPackumentJson() {
            const [indexResult, bodyStat] = await Promise.all([
              readPackumentIndexFile(fs, indexPath),
              fs.promises.stat(bodyPath).catch(() => null),
            ]);
            if (indexResult.kind === 'missing') {
              state.stats.miss += 1;
              const full = await origJson();
              enqueueIndex(sha512, cachePath, false);
              return full;
            }
            if (
              indexResult.kind !== 'ok' ||
              !bodyStat ||
              !bodyStat.isFile() ||
              !validatePackumentIndex(indexResult.data, sha512, bodyStat.size)
            ) {
              state.stats.fallback += 1;
              const full = await origJson();
              enqueueIndex(sha512, cachePath, true);
              return full;
            }
            if (
              typeof indexResult.mtimeMs === 'number' &&
              Date.now() - indexResult.mtimeMs > PACKUMENT_LRU_TOUCH_MS
            ) {
              const now = new Date();
              fs.promises.utimes(indexPath, now, now).catch(() => {});
            }
            state.stats.hit += 1;
            const rawLen = res.headers.get('content-length');
            return createIndexedPackument({
              fs,
              crypto,
              index: indexResult.data,
              sha512,
              bodyPath,
              indexPath,
              contentLength: rawLen ? Number(rawLen) : null,
              ...makeIndexedCallbacks(sha512, cachePath, cacheKey, indexPath),
            });
          };
        } else if (
          !res[RUST_PACKUMENT_STORE] &&
          (status === 'miss' || status === 'updated') &&
          res.body &&
          typeof res.body.once === 'function'
        ) {
          let writtenIntegrity = null;
          res.body.once('integrity', (i) => {
            writtenIntegrity = pickSha512(String(i));
          });
          const origJson = res.json.bind(res);
          res.json = async function npmReflinkPackumentMissJson() {
            const full = await origJson();
            if (writtenIntegrity) {
              enqueueIndex(writtenIntegrity, cachePath, false);
            }
            return full;
          };
        }
        return res;
      });
    };
    Object.assign(wrappedFetch, origFetch);
    wrappedFetch.npmReflinkPackumentIndex = true;
    if (require.cache[fetchPath]) {
      require.cache[fetchPath].exports = wrappedFetch;
      fetchWrapped = true;
    }
  }
  if (!fetchWrapped) {
    return null;
  }

  packumentIndexState = state;
  debugLog('packument index hook installed');
  return state;
}

function attachPackumentIndexRuntime(state, queueIndex, ingestRawPackument) {
  if (!state) {
    return;
  }
  state.queueIndex = queueIndex;
  state.ingestRawPackument = typeof ingestRawPackument === 'function' ? ingestRawPackument : null;
  if (state.pendingQueue.length > 0) {
    const queued = state.pendingQueue.splice(0);
    for (const [sha512, cachePath, force] of queued) {
      queueIndex(sha512, cachePath, force);
    }
  }
}

function installExtractHook(
  fs,
  path,
  npmDir,
  bin,
  npmVersion,
  probedSources = new Map(),
  startedAt = Date.now(),
  postResolve = null,
) {
  const packumentIndex = installPackumentIndexHook(fs, path, npmDir);
  installResolutionWrappers(path, npmDir);
  let pacote;
  let getFetcher;
  let pacotePath;
  try {
    pacotePath = require.resolve('pacote', { paths: [npmDir] });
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
    typeof pacote.GitFetcher !== 'function' ||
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
  const stats = {
    hit: 0,
    miss: 0,
    bypass: 0,
    memo: 0,
    bridge: 0,
    gitHit: 0,
    gitMiss: 0,
    gitProbe: 0,
    // Store hits whose Store Entry Resolution Prefetch downloaded in this run.
    prefetched: 0,
    resolvePackuments: 0,
    resolveVersions: 0,
  };
  // Resolution Prefetch: the download and Ingestion of each tarball still running, by SHA-512, and
  // the SHA-512s it put into the Package Store in this run.
  const resolveInflight = new Map();
  const resolvePrefetched = new Set();
  // The SHA-512s of the tarballs among `resolveInflight` that are downloading, not just being
  // looked up in the Package Store.
  const resolveDownloading = new Set();
  // The Package Store lookup of each tarball in `resolveInflight`, settled once it is stored or
  // downloading.
  const resolveLookups = new Map();
  const gitCacheEnabled = process.env.NPM_REFLINK_GIT_CACHE !== '0';
  const clonedSpecs = new WeakSet();
  const clonesTracked = gitCacheEnabled && trackGitClones(path, pacotePath, clonedSpecs);
  const tarballFallsBack = gitCacheEnabled ? gitTarballFallbackRule(fs, path, pacotePath) : null;
  const npmConfig = captureNpmConfig(path, npmDir);
  const linkedIntegrity = new Map();
  // Bridging during a reify (`bridgeExtracted`): the SHA-512 of each package extracted without one
  // in its lockfile entry, by folder, and the bridge requests still learning a SHA-512 from a
  // SHA-1 tarball, which the build cache waits for.
  const extractedIntegrity = new Map();
  const pendingResolutions = new Set();
  // Directories served from the Package Store in this process (with trailing path separator), so
  // `bin-links`' `fixBin` breaks any hardlink to the read-only Store before calling `chmod`.
  const storeExtractedDirs = new Set();
  const recordStoreDest = (dest) => {
    if (typeof dest === 'string' && dest.length > 0) {
      const add = (dir) => {
        storeExtractedDirs.add(dir.endsWith(path.sep) ? dir : `${dir}${path.sep}`);
      };
      const resolved = path.resolve(dest);
      add(resolved);
      try {
        add(fs.realpathSync(resolved));
      } catch {
        // Best-effort canonical path for symlinked roots or linked `.store` targets.
      }
    }
  };
  let client = null;
  let projectMutablePromise = null;
  // The build cache session of the Arborist `rebuild` running now (`extractHookBuildSession`).
  let activeBuild = null;

  // Shared once-per-prefix retained-tree isolation helper used by both `Arborist#reify` and
  // `@npmcli/run-script`. On npm 12, `npm install` runs root `preinstall` before calling
  // `Arborist#reify`, so isolating before `@npmcli/run-script` ensures fallback installs
  // (`--install-strategy=nested`, positional args, `npm update`, etc.) break retained Store
  // hardlinks before root `preinstall` can write to dependencies.
  const isolatedPrefixes = new Map();
  function isolateTreeOnce(prefix, opts) {
    const resolved = path.resolve(prefix);
    if (isolatedPrefixes.has(resolved)) {
      return isolatedPrefixes.get(resolved);
    }
    const promise = (async () => {
      if (!fs.existsSync(path.join(resolved, 'node_modules'))) {
        return;
      }
      const hardlinksDisabled = process.env.NPM_REFLINK_HARDLINKS === '0';
      const needsPrivate = hardlinksDisabled || (await needsMutableForProjectScripts(opts));
      if (!needsPrivate) {
        return;
      }
      ensureClient(opts);
      if (client && !client.dead) {
        await client.request({
          op: 'isolate-tree',
          cwd: resolved,
          umask: typeof opts.umask === 'number' ? opts.umask : undefined,
        });
      }
    })();
    isolatedPrefixes.set(resolved, promise);
    return promise;
  }

  // `@npmcli/arborist`'s `lib` directory, and whether its `rebuild.js` hasn't loaded yet. It binds
  // `@npmcli/run-script` as it loads, so only a wrapper in place before then sees its calls.
  let arboristLib = null;
  let rebuildUnloaded = false;
  // Set once a signal stops Arborist's reify (`interruptReifyAtOnce`): no script starts after it.
  let reifyInterrupted = null;
  try {
    arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    rebuildUnloaded = !require.cache[path.join(arboristLib, 'arborist', 'rebuild.js')];
  } catch {
    // npm can't reify without Arborist, so nothing below applies.
  }

  // Wrap `@npmcli/run-script` before npm loads its command modules, and before Arborist loads:
  // - npm 12's pre-reify root `preinstall` sees private writable dependency files even when the
  //   Fast-Path fell back early.
  // - The build cache skips the install scripts of a dependency it served while Arborist's
  //   `rebuild` runs (`activeBuild`), and saves what dependency scripts built before the first
  //   workspace or link script runs.
  // Whether `rebuild.js` will call the wrapper.
  const runScriptHooked = (function patchRunScript() {
    let arboristRunScript = null;
    const rsPaths = new Set();
    try {
      rsPaths.add(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
    } catch {
      // npm without its own `@npmcli/run-script`.
    }
    try {
      if (arboristLib) {
        arboristRunScript = require.resolve('@npmcli/run-script', {
          paths: [path.join(arboristLib, 'arborist')],
        });
        rsPaths.add(arboristRunScript);
      }
    } catch {
      // Arborist without `@npmcli/run-script`.
    }
    let arboristWrapped = false;
    for (const rsPath of rsPaths) {
      let originalRunScript;
      try {
        originalRunScript = require(rsPath);
      } catch {
        continue;
      }
      if (typeof originalRunScript !== 'function') {
        continue;
      }
      if (originalRunScript.npmReflinkRunScriptHook) {
        arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
        continue;
      }
      const wrappedRunScript = async function npmReflinkRunScript(options = {}) {
        try {
          const cfg = npmConfig && npmConfig.config;
          const getCfg = (key) => (cfg && typeof cfg.get === 'function' ? cfg.get(key) : undefined);
          const isDry = Boolean(
            getCfg('dry-run') || getCfg('package-lock-only') || getCfg('global'),
          );
          if (!isDry) {
            const prefix = path.resolve(
              (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) ||
                (typeof options.path === 'string' && options.path) ||
                process.cwd(),
            );
            await isolateTreeOnce(prefix, {
              cache: getCfg('cache'),
              umask: getCfg('umask'),
              ignoreScripts: Boolean(getCfg('ignore-scripts')),
            });
          }
        } catch (err) {
          debugLog(`isolate-tree before run-script failed: ${err && err.message}`);
        }
        const build = activeBuild;
        const dir =
          build && options && typeof options.path === 'string' ? path.resolve(options.path) : null;
        const buildEvent = Boolean(dir) && BUILD_SCRIPT_EVENTS.includes(options.event);
        if (buildEvent && build.hitDirs.has(dir)) {
          // Served from a built Store Entry: what this script built is already there.
          build.ran(dir, options.event);
          return { code: 0, signal: null };
        }
        if (dir && build.linkDirs.has(dir)) {
          // A workspace or link script may change a dependency's folder: save before it runs.
          await build.save().catch((err) => debugLog(`build save failed: ${err && err.message}`));
        }
        if (reifyInterrupted) {
          throw reifyInterrupted;
        }
        const result = await originalRunScript.call(this, options);
        if (buildEvent) {
          build.ran(dir, options.event);
        }
        return result;
      };
      Object.assign(wrappedRunScript, originalRunScript);
      wrappedRunScript.npmReflinkRunScriptHook = true;
      if (require.cache[rsPath]) {
        require.cache[rsPath].exports = wrappedRunScript;
        arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
      }
    }
    return rebuildUnloaded && arboristWrapped;
  })();

  // Wrap `bin-links/lib/fix-bin.js` before Arborist loads `bin-links` so `chmod` / `dos2Unix`
  // never mutates a hardlinked read-only Package Store inode even when a bin is declared only in
  // the registry manifest (absent from the tarball's `package.json`).
  (function patchBinLinksFixBin() {
    const fixBinPaths = new Set();
    const roots = [npmDir];
    if (arboristLib) {
      roots.push(arboristLib, path.join(arboristLib, 'arborist'));
    }
    for (const root of roots) {
      try {
        fixBinPaths.add(require.resolve('bin-links/lib/fix-bin.js', { paths: [root] }));
      } catch {
        // Not installed under this search root.
      }
    }
    let detachSeq = 0;
    for (const fixBinPath of fixBinPaths) {
      let origFixBin;
      try {
        origFixBin = require(fixBinPath);
      } catch {
        continue;
      }
      if (typeof origFixBin !== 'function' || origFixBin.npmReflinkFixBin) {
        continue;
      }
      const wrappedFixBin = function npmReflinkFixBin(file, ...rest) {
        if (storeExtractedDirs.size > 0 && typeof file === 'string') {
          let resolved = path.resolve(file);
          try {
            resolved = fs.realpathSync(resolved);
          } catch {
            // Let `origFixBin` report missing or broken targets as npm does.
          }
          let inStoreDest = false;
          for (const prefix of storeExtractedDirs) {
            if (resolved.startsWith(prefix)) {
              inStoreDest = true;
              break;
            }
          }
          if (inStoreDest) {
            let st = null;
            try {
              st = fs.lstatSync(resolved);
            } catch {
              // Let `origFixBin` report missing or unreadable targets as npm does.
            }
            if (st && st.isFile() && st.nlink > 1) {
              const dir = path.dirname(resolved);
              let tmp = null;
              let dstFd = null;
              let srcFd = null;
              try {
                for (let attempt = 0; attempt < 10000; attempt += 1) {
                  const candidate = path.join(
                    dir,
                    `.npm-reflink-bin-${process.pid}-${++detachSeq}.tmp`,
                  );
                  try {
                    dstFd = fs.openSync(candidate, 'wx', 0o600);
                    tmp = candidate;
                    break;
                  } catch (openErr) {
                    if (openErr && openErr.code === 'EEXIST') {
                      continue;
                    }
                    throw openErr;
                  }
                }
                if (dstFd === null) {
                  throw new Error('Could not allocate temporary file to detach hardlinked bin');
                }
                srcFd = fs.openSync(resolved, 'r');
                const buf = Buffer.allocUnsafe(64 * 1024);
                let bytesRead;
                while ((bytesRead = fs.readSync(srcFd, buf, 0, buf.length, null)) > 0) {
                  let offset = 0;
                  while (offset < bytesRead) {
                    offset += fs.writeSync(dstFd, buf, offset, bytesRead - offset);
                  }
                }
                if (process.platform !== 'win32' && typeof st.mode === 'number') {
                  fs.fchmodSync(dstFd, st.mode & 0o777);
                }
                fs.closeSync(srcFd);
                srcFd = null;
                fs.closeSync(dstFd);
                dstFd = null;
                fs.renameSync(tmp, resolved);
                tmp = null;
              } catch (err) {
                if (srcFd !== null) {
                  try {
                    fs.closeSync(srcFd);
                  } catch {
                    // Best-effort close on error.
                  }
                }
                if (dstFd !== null) {
                  try {
                    fs.closeSync(dstFd);
                  } catch {
                    // Best-effort close on error.
                  }
                }
                if (tmp !== null) {
                  try {
                    fs.unlinkSync(tmp);
                  } catch {
                    // Best-effort cleanup of temp file created by this detachment.
                  }
                }
                return Promise.reject(err);
              }
            }
          }
        }
        return origFixBin.call(this, file, ...rest);
      };
      wrappedFixBin.npmReflinkFixBin = true;
      if (require.cache[fixBinPath]) {
        require.cache[fixBinPath].exports = wrappedFixBin;
      }
    }
  })();

  // Loads Arborist, so it comes after the `@npmcli/run-script` and `bin-links` wrappers, and after
  // the Packument Index wrappers, since `isolated-reifier.js` loads `pacote`.
  preloadIsolatedReifier(fs, path, npmDir);
  patchCreateIsolatedTree(npmDir, linkedIntegrity);

  // Wrap `Arborist.prototype.reify` so any fallback incremental install (`--install-strategy=nested`,
  // positional args, `npm update`, etc.) that retains existing hardlinked packages isolates their
  // Store-backed files before Arborist runs project lifecycle scripts or returns under
  // `NPM_REFLINK_HARDLINKS=0`.
  // Also wraps `Arborist.prototype.loadActual` so unfiltered `install-strategy=linked` `reify()`
  // loads only the root node instead of parsing the entire Hidden Lockfile and scanning every
  // `.store` entry into an `actualTree` whose children `#buildLinkedActualForDiff` immediately
  // discards.
  (function patchArboristReify() {
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalReify = proto && proto.reify;
    if (typeof originalReify !== 'function' || originalReify.npmReflinkReifyHook) {
      return;
    }
    const originalLoadActual = proto && proto.loadActual;
    const linkedReifyPending = new WeakSet();
    const linkedActualPromises = new WeakMap();
    const rootLoaderCache = { loaded: false, Node: null, realpath: null, readPkg: null };
    let linkedSkipSupport = null;

    if (typeof originalLoadActual === 'function' && !originalLoadActual.npmReflinkLoadActualHook) {
      const wrappedLoadActual = function npmReflinkLoadActual(loadOpts = {}) {
        if (this.actualTree) {
          return Promise.resolve(this.actualTree);
        }
        const inflight = linkedActualPromises.get(this);
        if (inflight) {
          return inflight;
        }
        if (
          !linkedReifyPending.has(this) ||
          (loadOpts &&
            (loadOpts.root ||
              loadOpts.global ||
              loadOpts.forceActual ||
              loadOpts.filter ||
              loadOpts.transplantFilter))
        ) {
          return originalLoadActual.call(this, loadOpts);
        }
        linkedReifyPending.delete(this);
        const promise = (async () => {
          let root = null;
          let overrideErr = null;
          try {
            root = await loadRootOnlyActualTree(this, {
              fs,
              path,
              arboristLib,
              cache: rootLoaderCache,
            });
          } catch (err) {
            if (err && err.code === 'EOVERRIDE') {
              overrideErr = err;
            } else {
              debugLog(`linked loadActual skip fell back: ${err && err.message}`);
            }
          }
          if (overrideErr) {
            throw overrideErr;
          }
          if (root) {
            debugLog('linked loadActual skipped: unfiltered linked reify');
            return root;
          }
          return originalLoadActual.call(this, loadOpts);
        })();
        linkedActualPromises.set(this, promise);
        const clearInflight = () => {
          if (linkedActualPromises.get(this) === promise) {
            linkedActualPromises.delete(this);
          }
        };
        promise.then(clearInflight, clearInflight);
        return promise;
      };
      wrappedLoadActual.npmReflinkLoadActualHook = true;
      proto.loadActual = wrappedLoadActual;
    }

    // `reify.js` of this npm, read once, or `null` when it can't be read.
    let reifySource;
    const readReifySource = () => {
      if (reifySource === undefined) {
        try {
          reifySource = fs.readFileSync(path.join(arboristLib, 'arborist', 'reify.js'), 'utf8');
        } catch {
          reifySource = null;
        }
      }
      return reifySource;
    };

    // Post-resolve Fast-Path Install (#146). The hook's first `fast-path` run fell back only
    // because this `npm install`'s lockfile is missing or out of sync (`postResolve`). Arborist
    // resolves the ideal tree as reify would, then `npm-reflink fast-path
    // --resolved-lockfile-stdin` installs the lockfile Arborist is about to save, in place or
    // fresh, hoisted or linked. Arborist then saves that lockfile itself, and npm prints its
    // summary from the diff the run reports. Every decline comes before `node_modules` or the
    // lockfile changes, and reify carries on with the ideal tree already resolved. Resolves to
    // npm's actual tree once installed, or `null` when reify must install.
    let postResolveTried = !postResolve;
    const tryPostResolve = async (arb, options) => {
      if (postResolveTried) {
        return null;
      }
      // Only the install's own reify, once.
      postResolveTried = true;
      const decline = (why) => {
        debugLog(`post-resolve fast-path: fallback: ${why}`);
        return null;
      };
      const early = postResolveOptionsDecline(arb, options);
      if (early) {
        return decline(early);
      }
      const opts = { ...arb.options, ...options };
      const linked = opts.installStrategy === 'linked';
      // npm 11 and later audit the tree Arborist resolved (not the isolated one) and don't warn
      // that `linked` is experimental, as npm 10 does.
      if (linked && !(readReifySource() || '').includes('#linkedIdealForAudit')) {
        return decline("this npm's linked reify");
      }
      // reify replaces a `node_modules` that isn't a folder before it resolves. `npm ci` has
      // emptied it already, so its install starts from no tree.
      const ci = process.env.npm_command === 'ci';
      let fresh = ci;
      try {
        if (!fs.lstatSync(path.join(arb.path, 'node_modules')).isDirectory()) {
          return decline('node_modules is not a folder');
        }
      } catch (err) {
        if (!err || err.code !== 'ENOENT') {
          return decline(`node_modules: ${err && err.message}`);
        }
        fresh = true;
      }

      // A Hidden Lockfile only npm's loader reads (it may throw, as `EMISSINGTARGET`, or ignore
      // it) leaves the whole reify to npm, before anything resolves: `buildIdealTree` keeps the
      // tree it resolved on `arb` even when it then throws (`EBADPLATFORM` for the root, say), and
      // reify would install that tree instead of failing.
      const hiddenText = await readHiddenLockfile(fs, path, arb.path);
      if (hiddenText === null || !hiddenLockfileLoadsCleanly(hiddenText, arb.path, path)) {
        return decline("Hidden Lockfile needs npm's loader");
      }
      // reify's `[_loadTrees]` would fail the same way: npm's `loadActual` reads this Hidden
      // Lockfile without throwing.
      const tree = await arb.buildIdealTree({ ...options, complete: false });
      // Everything before the run changes nothing, so anything unexpected declines.
      const why_ = (why) => ({ why });
      const prepare = async () => {
        const why = postResolveTreeDecline(arb, tree, { ignoreScripts: Boolean(opts.ignoreScripts) });
        if (why) {
          return why_(why);
        }
        // The tarballs Resolution Prefetch is still looking up in the Package Store (a moment
        // each) or downloading. Without a tree, reify extracts each download as soon as it
        // arrives, while the Fast-Path would wait for the last one before it materializes the
        // whole tree, so a fresh install with downloads left is npm's. Over an existing tree, the
        // Fast-Path waits for them and replaces only what changed. A cold `npm ci` hands over to
        // npm as soon as one download is under way, without waiting for the lookups.
        const downloading = (node) => {
          const sha512 = pickSha512(node.integrity);
          return Boolean(sha512 && resolveDownloading.has(sha512));
        };
        if (ci) {
          for (const node of tree.inventory.values()) {
            if (downloading(node)) {
              return why_(`no node_modules and still downloading ${node.location}`);
            }
          }
        }
        const lookups = [];
        for (const node of tree.inventory.values()) {
          const sha512 = pickSha512(node.integrity);
          const lookup = sha512 && resolveLookups.get(sha512);
          if (lookup) {
            lookups.push(lookup);
          }
        }
        await Promise.all(lookups);
        const downloads = [];
        for (const node of tree.inventory.values()) {
          const sha512 = pickSha512(node.integrity);
          if (sha512 && resolveDownloading.has(sha512)) {
            if (fresh) {
              return why_(`no node_modules and still downloading ${node.location}`);
            }
            downloads.push(resolveInflight.get(sha512));
          }
        }
        if (downloads.length > 0) {
          debugLog(`post-resolve fast-path: waiting for ${downloads.length} downloads`);
          await Promise.all(downloads);
        }

        // The lockfile as reify's `[_saveIdealTree]` saves it.
        let format = tree.package[Symbol.for('indent')];
        if (format === undefined) {
          format = '  ';
        }
        const saveFormat =
          arb.options.formatPackageLock && format ? format : arb.options.formatPackageLock;
        let lockJson;
        try {
          lockJson = tree.meta.toString({ format: saveFormat });
        } catch (err) {
          return why_(`lockfile: ${err && err.message}`);
        }
        const facts = postResolveTreeFacts(tree, { linked });
        const lockText = `${lockJson}\0${JSON.stringify(facts)}`;
        // What `bin-links` normalizes each `hoisted` package it links with
        // (`postResolveNormalizeBins`).
        let normalizeBin = null;
        if (!linked && opts.binLinks !== false) {
          try {
            const binLinksDir = path.dirname(require.resolve('bin-links', { paths: [npmDir] }));
            normalizeBin = require(
              require.resolve('npm-normalize-package-bin', { paths: [binLinksDir] }),
            );
          } catch (err) {
            return why_(`bin-links: ${err && err.message}`);
          }
        }
        // reify's `[_submitQuickAudit]` audits the resolved tree while it installs.
        let audit = null;
        if (arb.options.audit !== false) {
          try {
            const AuditReport = require(path.join(arboristLib, 'audit-report.js'));
            audit = AuditReport.load(tree, { ...arb.options });
            audit.catch(() => {});
          } catch (err) {
            return why_(`audit: ${err && err.message}`);
          }
        }
        return { lockText, lockJson, saveFormat, audit, normalizeBin };
      };
      let prepared;
      try {
        prepared = await prepare();
      } catch (err) {
        return decline(`unexpected error (${err && err.message})`);
      }
      if (prepared.why) {
        return decline(prepared.why);
      }
      const { lockText, lockJson, saveFormat, audit, normalizeBin } = prepared;
      // reify audits the same tree again (`[_submitQuickAudit]`) once the run declines: it gets
      // the audit already under way instead of sending the request twice.
      const declineAfterAudit = (why) => {
        if (audit) {
          handOffQuickAudit(require(path.join(arboristLib, 'audit-report.js')), tree, audit);
        }
        return decline(why);
      };
      const answer = await runPostResolve(lockText);
      if (answer.unsettled) {
        // The run began replacing packages and stopped without restoring them, so reify can't
        // start from the tree it loaded: the install fails instead.
        const err = new Error(
          `npm-reflink: the Fast-Path Install stopped while it updated node_modules (${answer.unsettled}). Run the install again.`,
        );
        err.code = 'ENPMREFLINK';
        throw err;
      }
      if (answer.error) {
        return declineAfterAudit(answer.error);
      }
      const result = answer.result;
      if (result.status !== 'done' && result.status !== 'noop') {
        return declineAfterAudit(`status=${result.status} reason=${result.reason || 'unknown'}`);
      }
      const count = (n) => (typeof n === 'number' && n >= 0 ? n : 0);
      debugLog(
        `post-resolve fast-path: status=${result.status} added=${count(result.added)} changed=${count(result.changed)} removed=${count(result.removed)}`,
      );
      postResolveInstalled = true;

      // What reify logs extracting deprecated packages.
      if (resultDeprecations(result).length > 0) {
        const { log } = require(require.resolve('proc-log', { paths: [npmDir] }));
        for (const { id, message } of resultDeprecations(result)) {
          log.warn('deprecated', `${id}: ${message}`);
        }
      }
      const binsChanged = normalizeBin ? postResolveNormalizeBins(result, tree, normalizeBin) : false;
      // reify's `[_saveIdealTree]`, with no package named, removed or updated: only the lockfile.
      const usePackageLock =
        typeof arb[Symbol.for('usePackageLock')] === 'boolean'
          ? arb[Symbol.for('usePackageLock')]
          : arb.options.usePackageLock;
      if (options.save !== false && usePackageLock) {
        await saveLockfileText(tree.meta, { format: saveFormat }, binsChanged ? null : lockJson);
      }
      arb.diff = postResolveDiff(result, tree);
      // As reify then does, so the install's funding count leaves the skipped nodes out.
      postResolveDetachSkipped(tree, {
        reifySource: readReifySource(),
        arboristLib,
        options: arb.options,
        path,
      });
      arb.actualTree = tree;
      arb.idealTree = null;
      arb.auditReport = audit ? await audit : null;
      return arb.actualTree;
    };

    // Runs `npm-reflink fast-path` on the resolved lockfile `input`: `{ result }` with its answer,
    // `{ error }` when reify must install (the run changed nothing in `node_modules`, or put back
    // what it changed), or `{ unsettled }` when the run may have left `node_modules` part updated.
    // The hook writes `input` as its byte length on a line of its own and then the bytes, and
    // keeps `stdin` open. Before the run first changes `node_modules`, it writes
    // `{"notice":"publishing"}` on a line of its own and waits for the hook's `{"publish":true}`
    // (`postResolveGrant`); after an error, `{"notice":"rolledBack"}` once it put everything back.
    // Once the hook grants, it never ends the run. A timeout before that closes `stdin`, so a run
    // waiting for the grant ends without changing anything, and sends `SIGTERM` to one still at
    // work a moment later. npm's event loop keeps running meanwhile, so the audit proceeds. The
    // run announces each staging tree before it creates it (`{"notice":"staging"}`, named with
    // `--staging-tag`), so once a run that never published has exited, the hook removes the ones
    // a signal or a crash left behind before reify installs.
    const runPostResolve = (input) =>
      new Promise((resolve) => {
        const debug = isDebugEnabled();
        const spawnedAt = Date.now();
        let settled = false;
        const finish = (answer) => {
          if (settled) {
            return;
          }
          settled = true;
          if (debug) {
            const status =
              answer.result && typeof answer.result.status === 'string'
                ? answer.result.status
                : answer.unsettled
                  ? 'unsettled'
                  : 'error';
            debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
          }
          resolve(answer);
        };
        let publishing = false;
        let rolledBack = false;
        // A run that ends without an answer declines, unless it began publishing and didn't put
        // everything back.
        const fail = (why) => {
          if (publishing && !rolledBack) {
            finish({ unsettled: why });
          } else {
            finish({ error: rolledBack ? `${why}, rolled back` : why });
          }
        };
        const stagingTag = require('node:crypto').randomBytes(16).toString('hex');
        const args = postResolve.args.slice();
        const sep = args.indexOf('--');
        args.splice(sep === -1 ? args.length : sep, 0, '--staging-tag', stagingTag);
        // The staging trees the run announced, as absolute paths.
        const announced = new Set();
        let child;
        try {
          child = spawn(bin, args, {
            stdio: ['pipe', 'pipe', debug ? 'inherit' : 'ignore'],
            windowsHide: true,
          });
        } catch (err) {
          finish({ error: `spawn error (${err && (err.code || err.message)})` });
          return;
        }
        let answerText = '';
        let partial = '';
        let size = 0;
        let overflow = false;
        let killer = null;
        // Ends a run the hook never granted: closing `stdin` refuses the grant it waits for or
        // will ask for, and `SIGTERM` stops one that never asks.
        const end = () => {
          child.stdin.end();
          if (!killer) {
            killer = setTimeout(() => child.kill('SIGTERM'), 1000);
          }
        };
        const gate = postResolveGrant({
          timeout: postResolve.timeout,
          grant: () => {
            publishing = true;
            child.stdin.end('{"publish":true}\n');
          },
          refuse: end,
        });
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk) => {
          size += chunk.length;
          if (size > 64 * 1024 * 1024) {
            if (!overflow && gate.withdraw()) {
              end();
            }
            overflow = true;
            return;
          }
          const lines = (partial + chunk).split('\n');
          partial = lines.pop();
          for (const line of lines) {
            const trimmed = line.trim();
            if (trimmed === '{"notice":"publishing"}') {
              gate.ask();
            } else if (trimmed === '{"notice":"rolledBack"}') {
              rolledBack = true;
            } else if (trimmed.startsWith('{"notice":"staging"')) {
              let notice = null;
              try {
                notice = JSON.parse(trimmed);
              } catch {
                // Not a notice: ignored like any other stray line.
              }
              const abs =
                notice && notice.notice === 'staging'
                  ? ownedStagingPath(path, postResolve.cwd, notice.path, child.pid, stagingTag)
                  : null;
              if (abs) {
                announced.add(abs);
              } else {
                debugLog(
                  `post-resolve fast-path: ignored a staging notice ${JSON.stringify(trimmed)}`,
                );
              }
            } else {
              answerText += `${line}\n`;
            }
          }
        });
        const stop = () => {
          gate.withdraw();
          clearTimeout(killer);
          child.stdin.destroy();
        };
        child.on('error', (err) => {
          stop();
          fail(`spawn error (${err && (err.code || err.message)})`);
        });
        child.on('close', (code, signal) => {
          stop();
          // The run has exited: what it announced and left is no longer being written to.
          if (!publishing && announced.size > 0) {
            reclaimStaging(fs, path, announced, bin, 'post-resolve fast-path');
          }
          if (overflow) {
            fail('fast-path answer too large');
          } else if (gate.timedOut && (signal || code !== 0)) {
            fail(`fast-path timed out after ${postResolve.timeout} ms`);
          } else if (signal) {
            fail(`terminated by signal ${signal}`);
          } else if (code !== 0) {
            fail(`fast-path exited with status ${code}`);
          } else {
            let parsed;
            try {
              parsed = JSON.parse((answerText + partial).trim());
            } catch (err) {
              fail(`invalid JSON (${err && err.message})`);
              return;
            }
            if (!parsed || typeof parsed !== 'object') {
              fail('non-object JSON response');
            } else if (
              publishing &&
              !rolledBack &&
              parsed.status !== 'done' &&
              parsed.status !== 'noop'
            ) {
              fail(`status=${parsed.status} after it began publishing`);
            } else {
              finish({ result: parsed });
            }
          }
        });
        // The run may answer before it reads everything.
        child.stdin.on('error', () => {});
        child.stdin.write(`${Buffer.byteLength(input)}\n`);
        child.stdin.write(input);
      });

    const wrappedReify = async function npmReflinkReify(options = {}) {
      try {
        const opts = { ...this.options, ...options };
        const prefix = path.resolve((typeof this.path === 'string' && this.path) || process.cwd());
        const isDry = Boolean(opts.dryRun || opts.packageLockOnly || opts.global);
        if (!isDry) {
          await isolateTreeOnce(prefix, opts);
        }
      } catch (err) {
        debugLog(`isolate-tree before reify failed: ${err && err.message}`);
      }
      extractedIntegrity.clear();
      const installed = await tryPostResolve(this, options);
      if (installed) {
        return installed;
      }
      let skippedLinkedActual = false;
      if (
        arboristLib &&
        typeof originalLoadActual === 'function' &&
        canSkipLinkedLoadActual(this, options)
      ) {
        if (linkedSkipSupport === null) {
          try {
            const reifySource = fs.readFileSync(
              path.join(arboristLib, 'arborist', 'reify.js'),
              'utf8',
            );
            linkedSkipSupport = reifyIgnoresLinkedActualChildren(reifySource);
            if (!linkedSkipSupport) {
              debugLog('linked loadActual skip unavailable: unsupported reify.js');
            }
          } catch (err) {
            linkedSkipSupport = false;
            debugLog(`linked loadActual skip unavailable: ${err && err.message}`);
          }
        }
        if (linkedSkipSupport) {
          linkedReifyPending.add(this);
          skippedLinkedActual = true;
        }
      }
      // npm doesn't wait for bridging: the worker finishes what is still queued after npm exits.
      try {
        return await originalReify.call(this, options);
      } finally {
        if (skippedLinkedActual) {
          linkedReifyPending.delete(this);
        }
      }
    };
    wrappedReify.npmReflinkReifyHook = true;
    proto.reify = wrappedReify;
  })();

  // Resolution Prefetch (see `startResolutionPrefetch`) around each `buildIdealTree`.
  (function patchArboristBuildIdealTree() {
    const off = resolutionPrefetchOff();
    if (off) {
      debugLog(`resolution prefetch off: ${off}`);
      return;
    }
    if (!arboristLib) {
      return;
    }
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalBuild = proto && proto.buildIdealTree;
    if (typeof originalBuild !== 'function' || originalBuild.npmReflinkResolvePrefetch) {
      return;
    }
    // A packument request Arborist's fetcher makes through a prefetch's cache joins the prefetch,
    // so the walk never requests it a second time.
    const fetcherProto = pacote.RegistryFetcher.prototype;
    const originalPackument = fetcherProto.packument;
    if (typeof originalPackument === 'function' && !originalPackument.npmReflinkShare) {
      fetcherProto.packument = function npmReflinkPackument(...args) {
        const cache = this.packumentCache;
        if (cache && typeof cache.npmReflinkShare === 'function') {
          return cache.npmReflinkShare(this, () => originalPackument.apply(this, args));
        }
        return originalPackument.apply(this, args);
      };
      fetcherProto.packument.npmReflinkShare = true;
    }
    let deps = null;
    const wrappedBuild = function npmReflinkBuildIdealTree(options = {}) {
      let session = null;
      if (!this.idealTree) {
        try {
          deps = deps || loadResolutionDeps(path, npmDir, arboristLib);
          session = startResolutionPrefetch(
            {
              fs,
              path,
              pacote,
              deps,
              stats,
              ensureClient,
              spawn,
              bin,
              inflight: resolveInflight,
              prefetched: resolvePrefetched,
              downloading: resolveDownloading,
              lookups: resolveLookups,
            },
            this,
            options,
          );
        } catch (err) {
          debugLog(`resolution prefetch off: ${err && err.message}`);
          session = null;
        }
      }
      if (!session) {
        return originalBuild.call(this, options);
      }
      return session.run(() => originalBuild.call(this, options));
    };
    wrappedBuild.npmReflinkResolvePrefetch = true;
    proto.buildIdealTree = wrappedBuild;
  })();

  // Ctrl-C on npm's path. Arborist rolls back on a signal only once the step running finishes,
  // which on a cold install means every tarball downloading. Until the build step, npm-reflink
  // undoes the reify itself at once (`undoInterruptedReify`) and ends npm by the same signal;
  // during the build step, no further script starts and Arborist's rollback runs as usual.
  // Signals reach `process.emit` only while something listens, as Arborist does during reify.
  (function interruptReifyAtOnce() {
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const steps = [
      // Renames only: Arborist finishes it and rolls it back itself, quickly.
      ['retireShallowNodes', false],
      ['createSparseTree', true],
      ['unpackNewModules', true],
      ['moveBackRetiredUnchanged', false],
      ['build', false],
      ['rollbackRetireShallowNodes', null],
      ['rollbackCreateSparseTree', null],
      ['rollbackMoveBackRetiredUnchanged', null],
      ['removeTrash', null],
    ].map(([name, undoable]) => [Symbol.for(name), undoable]);
    if (!proto || steps.some(([sym]) => typeof proto[sym] !== 'function')) {
      debugLog('interrupt: unsupported Arborist reify steps');
      return;
    }
    // The reify running and whether npm-reflink can still undo it; `null` outside the steps
    // and once Arborist rolls back or cleans up itself.
    let active = null;
    // The moves Arborist makes aside from the retire step until its build step, `from` -> `to`.
    const renamePath = Symbol.for('renamePath');
    let moves = new Map();
    let recording = false;
    if (typeof proto[renamePath] === 'function') {
      const originalRename = proto[renamePath];
      proto[renamePath] = function npmReflinkRenamePath(from, to, ...rest) {
        if (recording && typeof from === 'string' && typeof to === 'string' && !moves.has(from)) {
          moves.set(from, to);
        }
        return originalRename.call(this, from, to, ...rest);
      };
    } else {
      // Without the moves, only Arborist can undo its reify.
      for (const step of steps) {
        if (step[1]) {
          step[1] = false;
        }
      }
    }
    const retireStep = Symbol.for('retireShallowNodes');
    for (const [sym, undoable] of steps) {
      const original = proto[sym];
      proto[sym] = function npmReflinkReifyStep(...args) {
        active = undoable === null || this.options.global ? null : { arb: this, undoable };
        if (sym === retireStep) {
          moves = new Map();
        }
        // Moves until the build step are Arborist's own setup; later ones (moving retired nodes'
        // unchanged children back) belong to its rollback.
        recording = Boolean(active) && (sym === retireStep || undoable === true);
        return original.apply(this, args);
      };
    }
    const originalReify = proto.reify;
    proto.reify = function npmReflinkInterruptibleReify(...args) {
      return Promise.resolve(originalReify.apply(this, args)).finally(() => {
        active = null;
      });
    };
    Object.assign(proto.reify, { npmReflinkReifyHook: true });

    const originalEmit = process.emit;
    process.emit = function npmReflinkInterruptReify(event, ...args) {
      if (active && Object.hasOwn(INTERRUPT_SIGNALS, event)) {
        const { arb, undoable } = active;
        active = null;
        reifyInterrupted = Object.assign(new Error('process terminated'), { signal: event });
        let undone = null;
        if (undoable) {
          try {
            const worker = client ? client.abandon() : null;
            undone = undoInterruptedReify(fs, path, arb, moves, worker);
          } catch (err) {
            debugLog(`interrupt: undo failed: ${err && err.message}`);
          }
        }
        debugLog(
          `interrupted by ${event}: ${undone === null ? "Arborist's rollback runs" : `reify undone${undone ? '' : ' (incomplete)'}`}`,
        );
        // `npm ci` empties node_modules before Arborist runs, so undoing the reify (or Arborist's
        // rollback) leaves it empty, not as it was.
        const ci = process.env.npm_command === 'ci';
        writeInterrupted(
          startedAt,
          undone === false
            ? `node_modules may be incomplete; run npm ${ci ? 'ci' : 'install'} again`
            : ci
              ? 'npm ci had emptied node_modules; run npm ci again'
              : undone
                ? 'node_modules left as it was before this install'
                : 'npm is rolling node_modules back',
          {
            // npm's flat options: `logColor` follows `color` for stderr; npm exports a false
            // `color` to the environment as an empty string.
            color:
              typeof arb.options.logColor === 'boolean'
                ? arb.options.logColor
                : !['', 'false'].includes(process.env.npm_config_color),
            silent:
              typeof arb.options.silent === 'boolean'
                ? arb.options.silent
                : process.env.npm_config_loglevel === 'silent',
          },
        );
        if (undone !== null) {
          for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
            process.removeAllListeners(signal);
          }
          try {
            process.kill(process.pid, event);
          } catch {
            process.exit(INTERRUPT_SIGNALS[event]);
          }
          return true;
        }
      }
      return originalEmit.call(this, event, ...args);
    };
  })();

  // Build cache on npm's path: wrap `Arborist.prototype.rebuild`, which `reify.js` `[_build]`
  // calls with the nodes it added or changed, to serve built Store Entries before dependency
  // install scripts run and save what they built afterwards (see `planExtractHookBuild`).
  (function patchArboristRebuild() {
    if (process.env.NPM_REFLINK_BUILD_CACHE === '0') {
      return;
    }
    if (!runScriptHooked) {
      debugLog("build cache off on npm's path: Arborist's run-script can't be wrapped");
      return;
    }
    let Arborist;
    try {
      Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    } catch {
      return;
    }
    const proto = Arborist && Arborist.prototype;
    const originalRebuild = proto && proto.rebuild;
    if (typeof originalRebuild !== 'function' || originalRebuild.npmReflinkRebuildHook) {
      return;
    }
    let gate;
    let normalizeBin;
    const ctx = {
      fs,
      path,
      crypto: require('node:crypto'),
      config: () => buildCacheConfig(npmConfig && npmConfig.config),
      scriptGate: () => {
        if (gate === undefined) {
          gate = arboristScriptGate(fs, path, arboristLib);
        }
        return gate;
      },
      get normalizeBin() {
        if (normalizeBin === undefined) {
          try {
            normalizeBin = require(require.resolve('npm-normalize-package-bin', { paths: [npmDir] }));
          } catch {
            normalizeBin = null;
          }
        }
        return typeof normalizeBin === 'function' ? normalizeBin : null;
      },
      toolchain: () => keyToolchain(npmVersion),
      linkedIntegrity,
      extractedIntegrity,
    };
    const wrappedRebuild = async function npmReflinkRebuild(options = {}) {
      let session = null;
      let args = options;
      // Only the rebuild a reify runs (`[_build]`) builds what it just extracted; `npm rebuild`
      // passes no nodes.
      if (
        !activeBuild &&
        options &&
        options.handleOptionalFailure === true &&
        options.nodes &&
        typeof options.nodes[Symbol.iterator] === 'function'
      ) {
        try {
          // `[_build]` passes an array; any other iterable is read once, here.
          const nodes = Array.isArray(options.nodes) ? options.nodes : [...options.nodes];
          args = nodes === options.nodes ? options : { ...options, nodes };
          // A package extracted with only a SHA-1 gets its SHA-512 from the worker. Wait for those
          // only when some dependency has install scripts the plan may key on them.
          if (
            pendingResolutions.size > 0 &&
            !buildCacheOff(this) &&
            nodes.some(mayRunBuildScripts)
          ) {
            const started = Date.now();
            const waiting = pendingResolutions.size;
            await client.hold(() => settleAll(pendingResolutions));
            debugLog(`build cache waited ${Date.now() - started}ms for ${waiting} SHA-1 lookups`);
          }
          const candidates = planExtractHookBuild(this, nodes, ctx);
          if (candidates) {
            const opts = this.options || {};
            const trashList = this[Symbol.for('trashList')];
            const linkDirs = new Set();
            for (const node of nodes) {
              if (node && node.isLink && !node.isStoreLink && node.target) {
                linkDirs.add(path.resolve(node.target.path));
              } else if (node && (node.isWorkspace || node.isProjectRoot)) {
                linkDirs.add(path.resolve(node.path));
              }
            }
            session = extractHookBuildSession({
              fs,
              path,
              candidates,
              worker: ensureClient(opts),
              umask: typeof opts.umask === 'number' ? opts.umask : undefined,
              trash: trashList instanceof Set ? trashList : new Set(),
              linkDirs,
            });
          }
        } catch (err) {
          debugLog(`build cache off: planning failed (${err && err.message})`);
          session = null;
        }
      }
      if (!session) {
        return originalRebuild.call(this, args);
      }
      // Serving and saving never fail the install: `hitDirs` holds only completed restores.
      const quietly = async (what, task) => {
        try {
          await task();
        } catch (err) {
          debugLog(`build ${what} failed: ${err && err.message}`);
        }
      };
      activeBuild = session;
      try {
        await quietly('restore', () => session.serve());
        const result = await originalRebuild.call(this, args);
        await quietly('save', () => session.save());
        session.checkHits();
        return result;
      } finally {
        activeBuild = null;
        session.report();
      }
    };
    wrappedRebuild.npmReflinkRebuildHook = true;
    proto.rebuild = wrappedRebuild;
  })();

  // Root and workspace lifecycle scripts (for example `postinstall: "patch-package"`) can edit
  // any dependency in `node_modules` in place. When scripts are enabled and the project declares
  // such a script, request private inodes (`mutable: true`: `FICLONE` on Linux Btrfs/XFS, copy on
  // ext4) so in-place patches neither fail with `EACCES` nor modify a shared Store Entry during a
  // privileged install.
  function needsMutableForProjectScripts(opts) {
    if (projectMutablePromise) {
      return projectMutablePromise;
    }
    projectMutablePromise = (async () => {
      if (opts && opts.ignoreScripts === true) {
        return false;
      }
      const cfg = npmConfig && npmConfig.config;
      if (cfg && typeof cfg.get === 'function' && cfg.get('ignore-scripts')) {
        return false;
      }
      const prefix =
        (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) || process.cwd();
      const hasInstallScript = (dir, pkg, events) => {
        const scripts = pkg && typeof pkg.scripts === 'object' && pkg.scripts ? pkg.scripts : null;
        if (
          scripts &&
          events.some((ev) => typeof scripts[ev] === 'string' && scripts[ev].length > 0)
        ) {
          return true;
        }
        return Boolean(pkg && pkg.gypfile !== false && fs.existsSync(path.join(dir, 'binding.gyp')));
      };
      let rootPkg;
      try {
        rootPkg = JSON.parse(fs.readFileSync(path.join(prefix, 'package.json'), 'utf8'));
      } catch {
        return !cfg;
      }
      if (
        hasInstallScript(prefix, rootPkg, [
          ...ROOT_LIFECYCLE_EVENTS,
          'predependencies',
          'dependencies',
          'postdependencies',
        ])
      ) {
        return true;
      }
      if (rootPkg && rootPkg.workspaces) {
        try {
          const mapWorkspaces = require(
            require.resolve('@npmcli/map-workspaces', { paths: [npmDir] }),
          );
          const workspaces = await mapWorkspaces({ cwd: prefix, pkg: rootPkg });
          for (const wsDir of workspaces.values()) {
            try {
              const wsPkg = JSON.parse(fs.readFileSync(path.join(wsDir, 'package.json'), 'utf8'));
              if (
                hasInstallScript(wsDir, wsPkg, ['preinstall', 'install', 'postinstall', 'prepare'])
              ) {
                return true;
              }
            } catch {
              return true;
            }
          }
        } catch {
          return true;
        }
      }
      return false;
    })();
    return projectMutablePromise;
  }

  // The integrity memo key of a registry or remote tarball whose lockfile entry has no SHA-512,
  // given the fetcher pacote extracts it with. An entry with no integrity is keyed by the URL npm
  // fetches it from, or, without `resolved`, by the packument URL and version npm asks the registry
  // for. An entry whose only integrity is `sha1-` is keyed by that SHA-1. The worker writes a
  // tarball record only when npm's cache holds a response npm would reuse for any request for that
  // URL (no `Vary` on a header npm sends).
  function integrityMemoKey(fetcher, opts) {
    if (opts.integrity) {
      const sha1 = sha1OnlyIntegrity(String(opts.integrity));
      return sha1 ? { sha1 } : null;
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

  // The fetcher for a registry or remote tarball whose lockfile entry has no SHA-512 (none at
  // all, or only `sha1-`), which the worker can bridge into the Package Store once npm has
  // extracted it. `null` for anything else, which npm extracts with no Package Store involved.
  function bridgeableFetcher(spec, dest, opts) {
    if (
      typeof dest !== 'string' ||
      !path.isAbsolute(dest) ||
      !opts ||
      typeof opts !== 'object' ||
      (opts.integrity && !sha1OnlyIntegrity(String(opts.integrity))) ||
      (client && client.dead)
    ) {
      return null;
    }
    let fetcher;
    try {
      fetcher = getFetcher(spec, opts);
    } catch {
      // npm's own call throws the same error.
      return null;
    }
    return fetcher instanceof pacote.RegistryFetcher || fetcher instanceof pacote.RemoteFetcher
      ? fetcher
      : null;
  }

  // After npm extracted a tarball whose lockfile entry has no SHA-512, asks the worker to add it
  // to the Package Store from `_cacache` and record its SHA-512 in the integrity memo, without
  // making npm wait: the worker finishes what is still queued after npm exits. Never reads `dest`,
  // which lifecycle scripts may already be changing. The SHA-512 pacote verified (or, when
  // pacote reported only a SHA-1, the one the worker hashes from the cached tarball) goes into
  // `extractedIntegrity`, so the build cache can key the package.
  function bridgeExtracted(fetcher, dest, result, opts) {
    const reported = result && result.integrity ? String(result.integrity) : '';
    const sha512 = pickSha512(reported);
    if (!sha512 && !/(?:^|\s)sha1-/.test(reported)) {
      return;
    }
    const folder = path.resolve(dest);
    if (sha512) {
      extractedIntegrity.set(folder, sha512);
    }
    if (ensureClient(opts).dead) {
      return;
    }
    const key = integrityMemoKey(fetcher, opts);
    if (key) {
      stats.memo += 1;
    }
    stats.bridge += 1;
    const url = typeof fetcher.resolved === 'string' ? requestCacheUrl(fetcher.resolved) : null;
    const manifestFields =
      fetcher instanceof pacote.RegistryFetcher &&
      fetcher.package &&
      typeof fetcher.packumentUrl === 'string' &&
      typeof fetcher.package.version === 'string' &&
      fetcher.package.version.length > 0
        ? {
            manifestKey: {
              packument: requestCacheUrl(fetcher.packumentUrl),
              version: fetcher.package.version,
            },
            manifestBins: packageBinTargets(fetcher.package),
          }
        : {};
    const pending = client
      .request(
        { op: 'bridge', integrity: reported, key, url, ...manifestFields },
        { background: true },
      )
      .then((res) => {
        if (!res || !res.ok) {
          debugLog(`bridge failed: ${res ? res.error : 'worker unavailable'} ${dest}`);
          return;
        }
        const learned = pickSha512(res.integrity);
        if (learned && !sha512) {
          extractedIntegrity.set(folder, learned);
        }
        const memo = res.memo === true ? '' : res.memo ? ` (memo not written: ${res.memo})` : '';
        debugLog(`bridge ${res.ingested}${memo} ${dest}`);
      })
      .catch((err) => debugLog(`bridge failed: ${err && err.message} ${dest}`))
      .finally(() => pendingResolutions.delete(pending));
    if (!sha512) {
      pendingResolutions.add(pending);
    }
  }

  // Waits for every request in `pending`, including any started meanwhile.
  async function settleAll(pending) {
    while (pending.size > 0) {
      await Promise.allSettled([...pending]);
    }
  }

  function ensureClient(opts) {
    if (!client) {
      client = createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
      });
    }
    return client;
  }

  attachPackumentIndexRuntime(
    packumentIndex,
    (sha512, cachePath, force) => {
      const worker = ensureClient({ cache: cachePath });
      if (worker && !worker.dead) {
        worker
          .request(
            { op: 'packument-index', integrity: sha512, cachePath, force },
            { background: true },
          )
          .catch(() => {});
      }
    },
    (src, encoding, cachePath) => {
      const worker = ensureClient({ cache: cachePath });
      if (!worker || worker.dead) {
        return Promise.resolve(null);
      }
      return worker.request({
        op: 'ingest-packument',
        src,
        encoding,
        cachePath,
        deleteSrc: true,
      });
    },
  );

  // Serves a Git dependency from the Package Store when an earlier install recorded what npm
  // prepared for the same key. On a miss npm clones (or downloads), prepares, and packs as usual,
  // and the worker then ingests the packed tarball pacote cached in `_cacache` without delaying
  // npm. The key names the source the files came from, because a hosted repository's tarball and
  // its clone can differ (`export-ignore`, submodules): a hit serves only a record of the source
  // pacote would use now, and a miss records only the source pacote was seen to use.
  function gitExtract(spec, dest, opts) {
    // The same synchronous spec parsing, npm 12 `allow-git` gate, and integrity warning as
    // `pacote.extract`, which is `get(spec, opts).extract(dest)`. A miss reuses this fetcher, so
    // the warning prints once.
    const fetcher = getFetcher(spec, opts);
    // Without the clone wrapper or pacote's fallback rule the source of a hosted result is
    // unknown, so it is neither served nor recorded.
    const { cacheable, hosted, tarballUrl } = gitFetchFacts(
      pacote,
      fetcher,
      process.env,
      clonesTracked && Boolean(tarballFallsBack),
    );
    // The key holds the configuration the prepare step resolves. Without it nothing is cached.
    const config = cacheable ? gitChildConfig(npmConfig, fetcher, process.env) : null;
    if (!config) {
      if (cacheable) {
        debugLog(`git cache off: npm config unavailable ${dest}`);
      }
      stats.bypass += 1;
      return fetcher.extract(dest);
    }

    const key = {
      ...keyToolchain(npmVersion),
      resolved: opts.resolved,
      ignoreScripts: Boolean(opts.ignoreScripts),
      config,
    };
    const worker = ensureClient(opts);
    const umask = opts.umask;
    return (async () => {
      let source = 'clone';
      let reason = null;
      let answered = false;
      if (hosted) {
        const found = await worker.request({ op: 'git-lookup', key });
        answered = Boolean(found);
        const recorded = found && found.ok && Array.isArray(found.sources) ? found.sources : [];
        // The Fast-Path already asked the host in this process before it fell back: reuse the
        // answer rather than ask again.
        const probed = probedSources.get(fetcher.resolved);
        if (recorded.length && !probed) {
          stats.gitProbe += 1;
        }
        source = recorded.length
          ? probed ||
            (await probeHostedTarball(
              { fs, path, pacote, fallsBack: tarballFallsBack },
              fetcher,
              tarballUrl,
            ))
          : null;
        if (!found || !found.ok) {
          reason = found ? found.error : 'worker unavailable';
        } else if (!recorded.length) {
          reason = 'not-recorded';
        } else if (!source) {
          reason = 'probe failed';
        } else if (!recorded.includes(source)) {
          reason = `not-recorded for ${source}`;
          source = null;
        }
      }
      if (source) {
        const mutable = await needsMutableForProjectScripts(opts);
        const res = await worker.request({
          op: 'git-extract',
          key: { ...key, source },
          dest,
          mutable,
          umask,
        });
        answered = Boolean(res);
        if (res && res.ok && res.hit) {
          stats.gitHit += 1;
          recordStoreDest(dest);
          debugLog(`git hit (${res.source}${res.mutable ? ', mutable' : ''}, ${source}) ${dest}`);
          return {
            resolved: fetcher.resolved,
            integrity: res.integrity,
            from: fetcher.from,
          };
        }
        reason = res ? res.reason || res.error : 'worker unavailable';
      }
      stats.gitMiss += 1;
      debugLog(`git miss (${reason}) ${dest}`);
      clonedSpecs.delete(fetcher.spec);
      const result = await fetcher.extract(dest);
      // Without a hosted tarball pacote can only clone. With one, it cloned only if the wrapper
      // saw this spec.
      const produced = clonedSpecs.has(fetcher.spec) || !hosted ? 'clone' : 'tarball';
      // pacote computed this SHA-512 over the packed tarball it extracted and wrote to `_cacache`.
      const integrity = pickSha512(result && result.integrity);
      if (answered && integrity && !worker.dead) {
        worker
          .request(
            { op: 'git-ingest', key: { ...key, source: produced }, integrity },
            { background: true },
          )
          .then((ingested) => {
            debugLog(
              `git ingest ${produced} ${ingested ? (ingested.ok ? `${ingested.ingested} recorded=${ingested.recorded}` : `failed: ${ingested.error}`) : 'skipped (worker unavailable)'} ${dest}`,
            );
          });
      }
      return result;
    })();
  }

  const extract = function npmReflinkExtract(spec, dest, opts) {
    const failures =
      opts && typeof opts === 'object' && typeof opts.resolved === 'string'
        ? failedGitPreparations.get(opts.resolved)
        : null;
    if (failures && failures.length > 0) {
      const err = failures.shift();
      if (failures.length === 0) {
        failedGitPreparations.delete(opts.resolved);
      }
      debugLog(`git prepare already failed, not repeated: ${dest}`);
      return Promise.reject(err);
    }
    if (
      gitCacheEnabled &&
      opts &&
      typeof opts === 'object' &&
      typeof opts.resolved === 'string' &&
      /^git(?:\+[a-z]+)?:\/\//.test(opts.resolved) &&
      typeof dest === 'string' &&
      path.isAbsolute(dest) &&
      !(client && client.dead)
    ) {
      return gitExtract(spec, dest, opts);
    }
    const integrity =
      typeof dest === 'string' && path.isAbsolute(dest) && opts && typeof opts === 'object'
        ? pickSha512(opts.integrity) ||
          (typeof opts.resolved === 'string' && linkedIntegrity.get(opts.resolved)) ||
          null
        : null;
    if (!integrity || (client && client.dead)) {
      stats.bypass += 1;
      const fetcher = !integrity ? bridgeableFetcher(spec, dest, opts) : null;
      if (!fetcher) {
        return originalExtract.apply(this, arguments);
      }
      // `pacote.extract` is `get(spec, opts).extract(dest)`: extracting with this fetcher leaves
      // what pacote resolved and verified on it.
      return fetcher.extract(dest).then((result) => {
        try {
          bridgeExtracted(fetcher, dest, result, opts);
        } catch (err) {
          debugLog(`bridge skipped: ${err && err.message} ${dest}`);
        }
        return result;
      });
    }

    // Same synchronous spec parsing and npm 12 `allow-*` gates as `pacote.extract`, so a
    // rejected spec throws exactly as it would without the hook.
    const fetcher = getFetcher(spec, opts);
    // pacote marks the files the registry manifest names as bins executable only when it
    // extracts by manifest (`fetcher.js` `#entryMode`). A `RegistryFetcher` without `resolved`,
    // which Arborist uses for a lockfile entry without one, always loads the manifest first; a
    // `RemoteFetcher` never does. A `RegistryFetcher` with `resolved` loads it only when the
    // tarball is not cached, so only npm can tell which modes it gives.
    const byManifest = fetcher instanceof pacote.RegistryFetcher;
    if (
      (!byManifest && !(fetcher instanceof pacote.RemoteFetcher)) ||
      (byManifest && fetcher.resolved)
    ) {
      stats.bypass += 1;
      return originalExtract.apply(this, arguments);
    }

    ensureClient(opts);

    const self = this;
    const args = arguments;
    // npm's `umask` config, which pacote applies to every extracted entry on top of the process
    // umask (`fetcher.js` `#entryMode`). JSON drops it when unset, and the worker then uses 0.
    const umask = opts.umask;
    return (async () => {
      let manifestBins;
      let manifestKey;
      if (byManifest) {
        // Loads the manifest as pacote's `RegistryFetcher#resolve` does before it extracts. Only
        // the registry manifest's bins count, whatever the lockfile or the tarball declares.
        let manifest;
        try {
          manifest = await fetcher.manifest();
        } catch {
          // pacote loads it again and reports the error as npm would.
          stats.bypass += 1;
          return originalExtract.apply(self, args);
        }
        manifestBins = packageBinTargets(manifest);
        if (
          typeof fetcher.packumentUrl === 'string' &&
          manifest &&
          typeof manifest.version === 'string' &&
          manifest.version.length > 0
        ) {
          manifestKey = {
            packument: requestCacheUrl(fetcher.packumentUrl),
            version: manifest.version,
          };
        }
      }
      const mutable = await needsMutableForProjectScripts(opts);
      // Resolution Prefetch may still be downloading this tarball into the Package Store.
      const prefetching = resolveInflight.get(integrity);
      if (prefetching) {
        await prefetching;
      }
      const res = await client.request({
        op: 'extract',
        integrity,
        dest,
        mutable,
        umask,
        ...(byManifest ? { manifestBins, ...(manifestKey ? { manifestKey } : {}) } : {}),
      });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        recordStoreDest(dest);
        if (resolvePrefetched.has(integrity)) {
          stats.prefetched += 1;
        }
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
      // `dest` no longer shows the tarball's modes after pacote marked its bins executable, so
      // such a package is stored only from `_cacache`.
      if (res && res.ok && pickSha512(result && result.integrity) === integrity) {
        const ingested = await client.request(
          byManifest
            ? {
                op: 'ingest-cached',
                integrity,
                manifestBins,
                ...(manifestKey ? { manifestKey } : {}),
              }
            : { op: 'ingest', integrity, src: dest, umask },
        );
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
      `extract hook: hits=${stats.hit}${stats.prefetched ? ` (${stats.prefetched} prefetched)` : ''} misses=${stats.miss} bypassed=${stats.bypass}${stats.memo ? ` memos=${stats.memo}` : ''}${stats.bridge ? ` bridged=${stats.bridge}` : ''}${stats.gitHit || stats.gitMiss ? ` git-hits=${stats.gitHit} git-misses=${stats.gitMiss} git-probes=${stats.gitProbe}` : ''}`,
    );
    if (
      packumentIndex &&
      (packumentIndex.stats.hit ||
        packumentIndex.stats.miss ||
        packumentIndex.stats.fallback ||
        packumentIndex.stats.ingested)
    ) {
      debugLog(
        `packument index: hits=${packumentIndex.stats.hit} misses=${packumentIndex.stats.miss} fallbacks=${packumentIndex.stats.fallback}${packumentIndex.stats.ingested ? ` ingested=${packumentIndex.stats.ingested}` : ''}`,
      );
    }
  });
  debugLog('extract hook installed');
  return stats;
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
    if (isDebugEnabled()) {
      // When Node started and when the hook took over an install, then when npm exits: the ends
      // of the install for `scripts/bench.sh`'s cold timeline (see `prefetchTimeline`).
      debugLog(`timeline process=${Math.round(performance.timeOrigin)} hook=${startedAt}`);
      process.once('exit', () => debugLog(`timeline exit=${Date.now()}`));
    }
    const path = require('node:path');

    // 4. Read npm's own package.json to verify npm install dir and active major version.
    const npmDir = path.dirname(path.dirname(realEntry));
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
    // Tells `loader.cjs` that this process serves an install, so the code cache it writes at exit
    // holds the functions an install runs.
    module.npmReflinkServed = true;

    const bin = resolveBinary(fs, path);
    // The progress display (see `createInstallProgress`), when npm would show its spinner.
    const ui = progressWanted(npmDir, process.argv.slice(2))
      ? createInstallProgress(startedAt)
      : null;
    // npm installs from here, with the Extract Hook and npm-reflink's install UI. `postResolve`,
    // when set, arms the post-resolve Fast-Path Install (see `patchArboristReify`).
    const installWithNpm = (note, probedSources, postResolve = null) => {
      const stats = installExtractHook(
        fs,
        path,
        npmDir,
        bin,
        npmVersion,
        probedSources,
        startedAt,
        postResolve,
      );
      installNpmPathUi({ fs, path, npmDir, npmVersion, note, stats, startedAt });
      followNpmProgress(fs, path, npmDir, note);
    };
    if (parsed.extractOnly) {
      installWithNpm(null);
      return;
    }
    // `NPM_REFLINK_FAST_PATH=0`: npm installs, with the Extract Hook only.
    if (process.env.NPM_REFLINK_FAST_PATH === '0') {
      debugLog('fallback: NPM_REFLINK_FAST_PATH=0');
      installWithNpm('fast path off (NPM_REFLINK_FAST_PATH=0)');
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
    // `NPM_REFLINK_PREFETCH=0` keeps a missing package or Git dependency a fallback to npm: the
    // Fast-Path then never fetches or prepares anything.
    const prefetchArgs = process.env.NPM_REFLINK_PREFETCH === '0' ? [] : ['--prefetch'];

    const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_TIMEOUT_MS || '', 10);
    const timeout = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 120_000;

    const { spawn, spawnSync } = require('node:child_process');
    // Parses one `fast-path` answer: `{ result }`, or `{ error }` when npm must install.
    const parseAnswer = (text) => {
      let parsedResult;
      try {
        parsedResult = JSON.parse(text.trim());
      } catch (err) {
        return { error: `invalid JSON (${err && err.message})` };
      }
      if (!parsedResult || typeof parsedResult !== 'object') {
        return { error: 'non-object JSON response' };
      }
      return { result: parsedResult };
    };

    // Runs `npm-reflink fast-path` and parses its answer: `{ result }`, `{ error }` when npm must
    // install, or `{ spawnError }` when the binary didn't start.
    const runFastPath = (extraArgs, input) => {
      const args = fpArgs.slice();
      const sep = args.indexOf('--');
      // The run draws its progress on the hook's stderr, passed as its descriptor 3.
      const display = ui ? ui.handOff() : [];
      args.splice(sep === -1 ? args.length : sep, 0, ...extraArgs, ...display);
      const spawnedAt = Date.now();
      const res = spawnSync(bin, args, {
        encoding: 'utf8',
        input: input === undefined ? undefined : input,
        stdio: [
          input === undefined ? 'ignore' : 'pipe',
          'pipe',
          debug ? 'inherit' : 'pipe',
          ...(display.length > 0 ? [2] : []),
        ],
        timeout,
        // A prefetch answer lists every missing package, so a cold install of a large lockfile
        // can exceed a few MiB.
        maxBuffer: 64 * 1024 * 1024,
        windowsHide: true,
      });
      const answer = readAnswer(res);
      if (debug) {
        // `status` is the answer's (`done`, `prefetch`, `git`, ...), or `error`: the report times
        // the install's tail only from a run that answered `done` after the last prefetch round.
        const status = answer.result && typeof answer.result.status === 'string' ? answer.result.status : 'error';
        debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
      }
      return answer;
    };

    // The answer of one `fast-path` run that `spawnSync` returned as `res`.
    const readAnswer = (res) => {
      // The binary ran but its answer overflowed: npm installs, with the Extract Hook.
      if (res.error && res.error.code === 'ENOBUFS') {
        return { error: 'fast-path answer too large (ENOBUFS)' };
      }
      if (res.error) {
        return { spawnError: `spawn error (${res.error.code || res.error.message})` };
      }
      if (res.signal) {
        return { error: `terminated by signal ${res.signal}` };
      }
      if (res.status !== 0) {
        return { error: `fast-path exited with status ${res.status}` };
      }
      const answer = parseAnswer(res.stdout || '');
      showAnswerProgress(answer.result);
      return answer;
    };

    // Keeps the steps a `fast-path` answer reports, and follows npm's config in it: `progress`
    // off or `loglevel` silent closes the display.
    const showAnswerProgress = (answer) => {
      if (!ui || !answer || typeof answer !== 'object') {
        return;
      }
      ui.adopt(answer.progressReport);
      ui.configure({
        show: answer.progress !== false && !answer.silent,
        color: answer.color !== false,
      });
    };

    // Hosted Git sources the Fast-Path learned from the host, for the Extract Hook to reuse.
    const probedSources = new Map();
    // npm reifies normally from here on; the Extract Hook still serves its tarball extraction.
    const fallBackToNpm = (reason, postResolve = null) => {
      debugLog(`fallback: ${reason}`);
      if (debug) {
        debugLog(`timeline fallback=${Date.now()}`);
      }
      installWithNpm(fallbackNote(reason), probedSources, postResolve);
    };

    // The `fast-path` arguments of a post-resolve run, when the first run says resolving the tree
    // may let the Fast-Path install it. npm runs the root's lifecycle scripts itself then.
    const postResolveRun = (answer) => {
      if (!answer.postResolve || process.env.NPM_REFLINK_POST_RESOLVE === '0') {
        if (answer.postResolve) {
          debugLog('post-resolve fast-path: off (NPM_REFLINK_POST_RESOLVE=0)');
        }
        return null;
      }
      const args = fpArgs.filter((arg) => arg !== '--fallback-on-root-scripts');
      const sep = args.indexOf('--');
      args.splice(sep === -1 ? args.length : sep, 0, '--resolved-lockfile-stdin');
      return { args, timeout, cwd };
    };

    // Under NPM_REFLINK_DEBUG=1 the binary also lists every reason it found, grouped. A single
    // reason is already on the `fallback:` line.
    const reportReasons = (res) => {
      const count = typeof res.reasonCount === 'number' ? res.reasonCount : 0;
      if (count > 1 && Array.isArray(res.reasons)) {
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
        for (const line of res.reasons) {
          debugLog(`fallback:   - ${line}`);
        }
      }
    };

    // Starts `npm-reflink fast-path --git-session`: one run that keeps the lockfile, the plan, and
    // the Store Entries it checked while the hook builds Git keys and probes hosts, instead of a
    // new run that parses and checks everything again for each answer. It prints each answer as a
    // JSON line and reads `GitKeys` as a JSON line after a `git` or `git_probe` one. `next()`
    // resolves to the next answer as `{ result }`, or `{ error }` once the run exited, timed out
    // (`NPM_REFLINK_TIMEOUT_MS` per answer, as for any run), or wrote something that isn't a JSON
    // object. `send(keys)` writes the keys. `finish()` resolves to `{ error }` unless the run
    // exited with status 0. `close()` ends a run that is still waiting: it falls back and exits.
    const startGitSession = () => startSession(['--git-session', ...prefetchArgs]);

    // Starts a long-running `npm-reflink fast-path` with `flags` (see `startGitSession`). With
    // `detached`, the run gets its own process group, so a terminal's Ctrl-C reaches only the hook:
    // the run then sees `stdin` close when the hook exits, and cleans up before it exits.
    // `release()` ends `stdin` without a signal, `interrupt(signal)` sends one, and `stop(kill)`
    // ends the run and waits for it to exit.
    //
    // With `stagingTag` (passed as `--staging-tag`), the run announces each staging tree before it
    // creates it (`{"notice":"staging"}`), and asks before its first swap (`{"notice":"publishing"}`).
    // The hook lets it publish unless it already decided to end the run, and from then on never
    // ends it with a signal: a run cut short between its swaps would leave a mixed tree. Once a run
    // that never published has exited, `reclaim()` removes the staging trees it announced and left
    // behind (it was killed or crashed), so npm never sees them.
    const startSession = (flags, detached = false, stagingTag = null) => {
      const args = fpArgs.slice();
      const sep = args.indexOf('--');
      args.splice(sep === -1 ? args.length : sep, 0, ...flags);
      const answers = [];
      const waiting = [];
      const exitWaiting = [];
      let answered = 0;
      let buffered = '';
      let failure = null;
      let exit = null;
      let timer = null;
      // The staging trees the run announced, as absolute paths.
      const announced = new Set();
      // `granted`: the hook let the run publish. `publishing`: it did, and the run hasn't answered
      // since. `withdrawn`: the hook ends the run, which may then publish nothing.
      let granted = false;
      let publishing = false;
      let withdrawn = false;
      const settle = () => {
        while (waiting.length > 0 && (answers.length > 0 || failure)) {
          waiting.shift()(answers.length > 0 ? answers.shift() : { error: failure });
        }
        if (waiting.length === 0 && timer) {
          clearTimeout(timer);
          timer = null;
        }
      };
      const fail = (reason) => {
        if (!failure) {
          failure = reason;
        }
        settle();
      };
      let child = null;
      // Ends the run with `SIGTERM`, unless it publishes.
      const terminate = () => {
        if (publishing || !child || exit) {
          return;
        }
        withdrawn = true;
        child.kill('SIGTERM');
      };
      const onNotice = (notice) => {
        if (!stagingTag || !child) {
          return;
        }
        if (notice.notice === 'staging') {
          const abs = ownedStagingPath(path, cwd, notice.path, child.pid, stagingTag);
          if (abs) {
            announced.add(abs);
          } else {
            debugLog(`prefetch session: ignored a staging notice for ${JSON.stringify(notice.path)}`);
          }
        } else if (notice.notice === 'publishing' && !withdrawn && !exit) {
          granted = true;
          publishing = true;
          try {
            child.stdin.write('{"publish":true}\n');
          } catch (err) {
            fail(`write failed (${err && err.message})`);
          }
        }
      };
      try {
        child = spawn(bin, args, {
          stdio: ['pipe', 'pipe', debug ? 'inherit' : 'ignore'],
          windowsHide: true,
          detached,
        });
      } catch (err) {
        fail(`spawn error (${err && (err.code || err.message)})`);
      }
      if (child) {
        child.on('error', (err) => fail(`spawn error (${err && (err.code || err.message)})`));
        // `close` follows the exit once stdout has closed, so every answer has been read.
        child.on('close', (code, signal) => {
          exit = { code, signal };
          fail(
            signal
              ? `terminated by signal ${signal}`
              : code === 0
                ? 'fast-path exited without an answer'
                : `fast-path exited with status ${code}`,
          );
          for (const resolve of exitWaiting.splice(0)) {
            resolve();
          }
        });
        // The run may exit before reading what the hook writes last.
        child.stdin.on('error', () => {});
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk) => {
          buffered += chunk;
          let newline = buffered.indexOf('\n');
          while (newline !== -1) {
            const answer = parseAnswer(buffered.slice(0, newline));
            buffered = buffered.slice(newline + 1);
            newline = buffered.indexOf('\n');
            const result = answer.result;
            if (result && typeof result.notice === 'string' && !Object.hasOwn(result, 'status')) {
              onNotice(result);
              continue;
            }
            answered += 1;
            publishing = false;
            showAnswerProgress(result);
            answers.push(answer);
          }
          if (buffered.length > 64 * 1024 * 1024) {
            fail('fast-path answer too large (ENOBUFS)');
            child.kill();
          }
          settle();
        });
      }
      // Resolves once the run has exited. With `force`, a run still alive after `timeout` gets
      // `SIGTERM`, unless it publishes. Without it the hook waits for as long as the run takes: a
      // run whose `stdin` closed is cleaning up (parking or removing its staging trees).
      const exited = (force = true) => {
        if (exit || !child) {
          return Promise.resolve();
        }
        const killer = force ? setTimeout(terminate, timeout) : null;
        return new Promise((resolve) => exitWaiting.push(resolve)).finally(() => {
          if (killer) {
            clearTimeout(killer);
          }
        });
      };
      return {
        get answered() {
          return answered;
        },
        // Whether the run has exited, or failed to start.
        get ended() {
          return Boolean(exit) || failure !== null;
        },
        get failure() {
          return failure;
        },
        // Whether the run is publishing: the hook let it, and it hasn't answered since.
        get publishing() {
          return publishing;
        },
        next() {
          return new Promise((resolve) => {
            waiting.push(resolve);
            if (!timer && child && !exit) {
              timer = setTimeout(() => {
                timer = null;
                terminate();
              }, timeout);
            }
            settle();
          });
        },
        send(keys) {
          try {
            child.stdin.write(`${JSON.stringify(keys)}\n`);
          } catch (err) {
            fail(`write failed (${err && err.message})`);
          }
        },
        async finish() {
          await exited();
          if (!exit) {
            return { error: failure || 'fast-path did not start' };
          }
          if (exit.signal) {
            return { error: `terminated by signal ${exit.signal}` };
          }
          return exit.code === 0 ? {} : { error: `fast-path exited with status ${exit.code}` };
        },
        close() {
          if (timer) {
            clearTimeout(timer);
            timer = null;
          }
          if (child && !exit) {
            try {
              child.stdin.end();
              terminate();
            } catch {
              // It is exiting anyway.
            }
          }
        },
        release() {
          if (timer) {
            clearTimeout(timer);
            timer = null;
          }
          if (child && !exit) {
            withdrawn = true;
            try {
              child.stdin.end();
            } catch {
              // It is exiting anyway.
            }
          }
        },
        // Ends the run (`close()` with `kill`, `release()` otherwise) and resolves once it has
        // exited, so whatever it cleans up is gone before npm starts. A released run sees `stdin`
        // close and cleans up before it exits, so no timer cuts that cleanup short. Then removes
        // what a run that never published left behind (`reclaim()`).
        async stop(kill) {
          if (kill) {
            this.close();
          } else {
            this.release();
          }
          await exited(kill);
          this.reclaim();
        },
        // Resolves once the run has exited, however long it takes.
        whenExited() {
          return exited(false);
        },
        // Sends `signal`, unless the run publishes.
        interrupt(signal) {
          if (child && !exit && !publishing) {
            withdrawn = true;
            try {
              child.kill(signal);
            } catch {
              // It is exiting anyway.
            }
          }
        },
        // Once a run that never published has exited, removes each staging tree it announced
        // that is still there (a signal or a crash ended it before it cleaned up), parked for the
        // detached remover as the run parks its own. Only directories at the exact paths the run
        // announced are touched. Returns how many it removed.
        reclaim() {
          if (!child || !exit || granted || announced.size === 0) {
            return 0;
          }
          return reclaimStaging(fs, path, announced, bin, 'prefetch session');
        },
      };
    };

    // While a prefetch session's last run installs: a signal goes on to that run, which then ends
    // as a run the hook waits for always has, and ends npm once the run has exited and the hook
    // removed what it left behind. A run that publishes gets no signal: it finishes its swaps
    // first. Returns the function that stops listening.
    const forwardInterrupts = (session) => {
      const onSignal = new Map();
      const stopForwarding = () => {
        for (const [signal, listener] of onSignal) {
          process.removeListener(signal, listener);
        }
      };
      for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
        const listener = () => {
          stopForwarding();
          session.interrupt(signal);
          session.whenExited().then(() => {
            session.reclaim();
            if (process.listenerCount(signal) === 0) {
              try {
                process.kill(process.pid, signal);
              } catch {
                process.exit(INTERRUPT_SIGNALS[signal]);
              }
            }
          });
        };
        onSignal.set(signal, listener);
        process.on(signal, listener);
      }
      return stopForwarding;
    };

    // Clears the prefetch progress line and ends npm by the signal if one arrives while the
    // Fast-Path fetches or prepares: nothing is published yet. Returns the function that stops
    // listening.
    const listenForInterrupt = (answer) => {
      const onSignal = new Map();
      const stopListening = () => {
        for (const [signal, listener] of onSignal) {
          process.removeListener(signal, listener);
        }
      };
      for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
        const listener = () => {
          stopListening();
          writeInterrupted(startedAt, 'node_modules unchanged', {
            color: answer.color !== false,
            silent: Boolean(answer.silent),
          });
          if (process.listenerCount(signal) === 0) {
            try {
              process.kill(process.pid, signal);
            } catch {
              process.exit(INTERRUPT_SIGNALS[signal]);
            }
          }
        };
        onSignal.set(signal, listener);
        process.on(signal, listener);
      }
      return stopListening;
    };

    // The worker that ingests what a prefetch fetches, for `ctx`'s npm cache.
    const prefetchWorker = (ctx) =>
      createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof ctx.opts.cache === 'string' ? ctx.opts.cache : null,
      });

    // Fetches one registry package of a prefetch through npm's own pacote and config, as
    // Arborist's `#extractOrLink` would: the spec `<folder name>@<resolved>`, the lockfile's
    // `resolved` and `integrity`, and on npm 11 and 12 `allowRemote: 'all'` for a registry
    // tarball. pacote writes the tarball to `_cacache`, and the worker ingests it into the
    // Package Store at once while the other downloads continue, as pnpm overlaps fetching and
    // unpacking. Resolves to whether it was unpacked as it streamed in.
    // A `cacheOnly` request has no SHA-512 in the lockfile (only a `sha1-` integrity, or none),
    // which `ingest-stream` needs: pacote checks the integrity Arborist would pass, if any, and
    // writes `_cacache`, where the next Fast-Path run finds the SHA-512 and ingests the package.
    // Calls `onDownloaded` once pacote is done with the download, before waiting for ingestion.
    const fetchIntoStore = async (ctx, worker, req, onDownloaded) => {
      if (req.cacheOnly) {
        try {
          await fetchIntoCache(ctx.pacote, `${req.name}@${req.resolved}`, {
            ...ctx.opts,
            resolved: req.resolved,
            integrity: req.integrity || null,
            ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
            retry: { ...ctx.opts.retry, retries: 0 },
          });
        } catch (err) {
          if (err && err.code) {
            throw err;
          }
          throw new Error(`${req.location}: ${err && err.message}`);
        } finally {
          onDownloaded();
        }
        noteTimeline('lastStored');
        return false;
      }
      try {
        const how = await downloadIntoStore({
          spawn,
          bin,
          pacote: ctx.pacote,
          worker,
          spec: `${req.name}@${req.resolved}`,
          opts: {
            ...ctx.opts,
            resolved: req.resolved,
            ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
            ...(req.isRoot ? { _isRoot: true } : {}),
            // A failure sends the install to npm, which fetches with its own retries.
            retry: { ...ctx.opts.retry, retries: 0 },
          },
          integrity: req.integrity,
          onDownloaded,
        });
        noteTimeline('lastStored');
        return how === 'streamed';
      } catch (err) {
        fastPathFailed.add(req.integrity);
        // A download error keeps its code for the fallback reason; an Ingestion one names the
        // package.
        if (err && err.code) {
          throw err;
        }
        throw new Error(`${req.location}: ${err && err.message}`);
      }
    };

    // Asks the host of each hosted Git dependency in `probes` for its tarball the way pacote
    // does, and sets the source pacote would use in `keys`. Resolves to `{}`, or `{ fallback }`
    // when a probe fails or names a source without a record (`allowMissing` keeps that source,
    // so the Git session asks to prepare the dependency instead).
    const probeGitSources = async (ctx, probes, fetchers, keys, allowMissing) => {
      const probeStart = Date.now();
      const answers = await Promise.all(
        probes.map(async (probe) => {
          const known = fetchers.get(probe.location);
          const source = known
            ? await probeHostedTarball(
                { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack },
                known.fetcher,
                known.tarballUrl,
              )
            : null;
          if (known && source) {
            probedSources.set(known.fetcher.resolved, source);
          }
          return { probe, source };
        }),
      );
      debugLog(`git probes: ${probes.length} in ${Date.now() - probeStart}ms`);
      for (const { probe, source } of answers) {
        if (!source) {
          return { fallback: `git probe failed for ${probe.location}` };
        }
        const recorded = Array.isArray(probe.sources) && probe.sources.includes(source);
        if (!recorded && !allowMissing) {
          return { fallback: `git-miss: no record of the ${source} for ${probe.location}` };
        }
        keys.nodes[probe.location].source = source;
      }
      return {};
    };

    // A `prefetch` answer of the Git session: fetch the registry packages it lists, probe the
    // hosts it lists, and prepare the Git dependencies it lists, all at once (ADR 0005). Each
    // Git dependency is prepared by npm's own pacote (see `prepareGitDependency`) under the
    // environment npm would have exported, and the worker records the result in the Git Memo
    // under the key in `keys` and the source pacote used, which then goes into `keys` too.
    // Resolves to `{ downloaded, prepared }` once everything succeeded, or `{ fallback }` once
    // everything settled after a failure. Nothing in `node_modules` has changed either way.
    const prefetchInGitSession = async (ctx, answer, nodes, fetchers, keys, aside) => {
      const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
      const prepares = Array.isArray(answer.gitPrepare) ? answer.gitPrepare : [];
      const probes = Array.isArray(answer.gitProbe) ? answer.gitProbe : [];
      if (requests.length + prepares.length + probes.length === 0) {
        return { fallback: 'status=prefetch with nothing to fetch' };
      }
      const byLocation = new Map(nodes.map((node) => [node.location, node]));
      let preparation = null;
      if (prepares.length > 0) {
        try {
          preparation = ctx.gitPreparation();
        } catch (err) {
          return { fallback: `git-prepare: ${err && err.message}` };
        }
        for (const req of prepares) {
          if (!byLocation.has(req.location) || !keys.nodes[req.location]) {
            return { fallback: `git-prepare: ${req.location} is not a Git dependency of the plan` };
          }
        }
        // `npm ci` empties the root's and workspaces' `node_modules` before it prepares: move
        // those trees aside first, so the preparation sees what it sees under npm.
        if (ctx.command === 'ci') {
          // `npm.localPrefix`, where `npm ci` empties trees.
          const prefix = ctx.captured && ctx.captured.config && ctx.captured.config.localPrefix;
          const projectDir = typeof prefix === 'string' && prefix ? prefix : process.cwd();
          try {
            const moved = aside.move(await ciTreeDirs(path, ctx.npmDir, projectDir));
            if (moved > 0) {
              debugLog(`git prepare: moved ${moved} node_modules aside, as npm ci empties them`);
            }
          } catch (err) {
            return {
              fallback: `git-prepare: could not empty node_modules as npm ci does (${err && (err.code || err.message)})`,
            };
          }
        }
      }
      const prefetchStart = Date.now();
      const worker = prefetchWorker(ctx);
      if (ctx.opts.progress === false && ui) {
        ui.close();
      }
      const progress = prefetchProgress(requests.length, prepares.length);
      let streamed = 0;
      const prepareOne = async (req) => {
        const node = byLocation.get(req.location);
        const entry = keys.nodes[req.location];
        let prepared;
        try {
          prepared = await prepareGitDependency(
            preparation,
            `${node.name}@${node.resolved}`,
            {
              ...ctx.opts,
              resolved: node.resolved,
              integrity: null,
              _isRoot: Boolean(node.rootDependency),
            },
            Boolean(entry.hosted),
          );
        } catch (err) {
          const failures = failedGitPreparations.get(node.resolved) || [];
          failures.push(err);
          failedGitPreparations.set(node.resolved, failures);
          const message = String((err && (err.code || err.message)) || err).split('\n')[0];
          throw new Error(`git prepare failed for ${req.location} (${message})`);
        }
        if (!prepared.integrity) {
          throw new Error(`git prepare failed for ${req.location} (no SHA-512)`);
        }
        const ingested = await worker.request({
          op: 'git-ingest',
          key: { ...entry.key, source: prepared.source },
          integrity: prepared.integrity,
        });
        if (!ingested || !ingested.ok || !ingested.recorded) {
          const why = ingested ? ingested.error || ingested.ingested : 'worker unavailable';
          throw new Error(`git ingest failed for ${req.location} (${why})`);
        }
        debugLog(`git prepared ${prepared.source} ${req.location}`);
        if (entry.hosted) {
          entry.source = prepared.source;
          const known = fetchers.get(req.location);
          if (known) {
            probedSources.set(known.fetcher.resolved, prepared.source);
          }
        }
        progress.tickGit();
      };
      const stopListening = listenForInterrupt(answer);
      // Wait for every task, so none still runs beside npm after a fallback. The outcomes keep
      // the order of the tasks, so the first failure among them is the one reported.
      const run = async () => {
        const [fetched, others] = await Promise.all([
          settleBounded(
            requests,
            prefetchLimit(ctx.opts),
            (req) => requestOrigin(req.resolved),
            async (req, release) => {
              const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
              streamed += wasStreamed ? 1 : 0;
              progress.tick(req.name);
            },
          ),
          Promise.allSettled([
            ...(probes.length > 0
              ? [
                  probeGitSources(ctx, probes, fetchers, keys, true).then((res) => {
                    if (res.fallback) {
                      throw new Error(res.fallback);
                    }
                  }),
                ]
              : []),
            ...prepares.map(prepareOne),
          ]),
        ]);
        return [...fetched, ...others];
      };
      const outcomes = prepares.length > 0 ? await withProcessEnv(ctx.env, run) : await run();
      stopListening();
      progress.done();
      debugLog(
        `prefetch: ${requests.length} packages (${streamed} streamed), ${prepares.length} Git prepared, ${probes.length} probed in ${Date.now() - prefetchStart}ms`,
      );
      logPrefetchTimeline(prefetchStart, requests.length);
      const failed = outcomes.find((outcome) => outcome.status === 'rejected');
      if (failed) {
        const err = failed.reason;
        const message = (err && (err.code || err.message)) || String(err);
        return {
          fallback: /^git (?:prepare|ingest|probe) failed|^git-miss/.test(message)
            ? message
            : `prefetch failed (${message})`,
        };
      }
      return { downloaded: requests.length, prepared: prepares.length };
    };

    // The lockfile has Git dependencies: build their Git Memo keys from npm's resolved config, as
    // the Extract Hook would, and continue the install with them in one `fast-path --git-session`
    // run, which checks the install again while npm's config loads. For a hosted repository with
    // a record, ask the host for the tarball the way pacote does, to learn which source's record
    // applies. With `NPM_REFLINK_PREFETCH` on, the session then lists in one `prefetch` answer
    // what the Package Store still lacks: registry packages, Git dependencies with no usable
    // record, and probes; the hook fetches, prepares, and probes them all at once and continues
    // the session. Resolves to `{ result, warnings, npmConfig, downloaded, prepared }` (`done` or
    // `noop`, the warnings pacote would have logged, the npm config the keys came from, and the
    // counts for the summary) or `{ fallback }`.
    // The trees `moveTreesAside` moved for one Git session. Until the session settles, an interrupt
    // or an exit puts them back before the process ends.
    const treesAside = () => {
      const trees = [];
      const listeners = new Map();
      const stop = () => {
        for (const [event, listener] of listeners) {
          process.removeListener(event, listener);
        }
        listeners.clear();
      };
      const putBack = () => {
        stop();
        const moved = trees.splice(0);
        if (moved.length > 0) {
          putTreesBack(fs, moved);
          debugLog(`git prepare: put ${moved.length} node_modules back`);
        }
      };
      const arm = () => {
        for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
          const listener = () => {
            putBack();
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
        const onExit = () => putBack();
        listeners.set('exit', onExit);
        process.on('exit', onExit);
      };
      return {
        move(dirs) {
          const moved = moveTreesAside(fs, path, dirs);
          if (moved.length > 0 && trees.length === 0) {
            arm();
          }
          trees.push(...moved);
          return moved.length;
        },
        putBack,
        discard() {
          stop();
          discardTrees(fs, path, trees.splice(0), bin);
        },
      };
    };

    // A Git session, with the trees it moved aside settled by its outcome: deleted once it
    // published, put back otherwise, before npm runs.
    const gitFastPath = async (first) => {
      const aside = treesAside();
      let outcome;
      try {
        outcome = await gitSessionFastPath(first, aside);
        return outcome;
      } finally {
        // Settling never changes the outcome: a tree that couldn't be settled is reported, and a
        // later install retires it.
        try {
          if (outcome && outcome.result && outcome.result.status === 'done') {
            aside.discard();
          } else {
            aside.putBack();
          }
        } catch (err) {
          debugLog(`git prepare: could not settle node_modules moved aside (${err && err.message})`);
        }
      }
    };

    const gitSessionFastPath = async (first, aside) => {
      if (!Array.isArray(first.gitNodes) || first.gitNodes.length === 0) {
        return { fallback: 'status=git without Git dependencies' };
      }
      const keysStart = Date.now();
      if (ui) {
        ui.start('Checking store');
      }
      const session = startGitSession();
      try {
        const [loaded, opening] = await Promise.all([
          loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command }).then(
            (ctx) => ({ ctx }),
            (err) => ({ err }),
          ),
          session.next(),
        ]);
        if (loaded.err) {
          return { fallback: `git-key: npm config unavailable (${loaded.err && loaded.err.message})` };
        }
        const { ctx } = loaded;
        if (!opening.result) {
          return { fallback: opening.error };
        }
        // Something changed since the first run: take this run's answer as any other.
        if (opening.result.status !== 'git') {
          return await finishGitSession(session, opening, [], ctx);
        }
        const nodes = Array.isArray(opening.result.gitNodes) ? opening.result.gitNodes : [];
        if (nodes.length === 0) {
          return { fallback: 'status=git without Git dependencies' };
        }
        const keys = { nodes: {} };
        const fetchers = new Map();
        // `GitFetcher` drops a lockfile `integrity` (npm records one for a hosted repository) with
        // this warning, logged as npm extracts each such dependency.
        const warnings = [];
        for (const node of nodes) {
          let fetcher;
          try {
            // `reify.js` `#extractOrLink`: the spec, and the options with the npm 12 `allow-*`
            // root flag. `getFetcher` applies the same `allow-git` gate as `pacote.extract`.
            fetcher = ctx.getFetcher(`${node.name}@${node.resolved}`, {
              ...ctx.opts,
              resolved: node.resolved,
              integrity: null,
              _isRoot: Boolean(node.rootDependency),
            });
          } catch (err) {
            return { fallback: `git-key: ${node.location}: ${err && (err.code || err.message)}` };
          }
          const facts = gitFetchFacts(ctx.pacote, fetcher, ctx.env, ctx.canTellSource);
          const config = facts.cacheable ? gitChildConfig(ctx.captured, fetcher, ctx.env) : null;
          if (!config) {
            return { fallback: `git-key: ${node.location} has no Git Memo key` };
          }
          keys.nodes[node.location] = {
            key: {
              ...keyToolchain(npmVersion, ctx.env),
              resolved: node.resolved,
              ignoreScripts: Boolean(ctx.opts.ignoreScripts),
              config,
            },
            hosted: facts.hosted,
          };
          fetchers.set(node.location, { fetcher, tarballUrl: facts.tarballUrl });
          if (node.hasIntegrity) {
            warnings.push(`skipping integrity check for git dependency ${fetcher.spec.fetchSpec}`);
          }
        }
        debugLog(`git keys: ${nodes.length} in ${Date.now() - keysStart}ms`);
        session.send(keys);
        if (ui) {
          ui.start('Installing from store');
        }
        let res = await session.next();
        const counts = { downloaded: 0, prepared: 0 };
        // Each answer the session needs the hook for. The binary falls back on anything still
        // missing after the hook answered for it, so this ends after a few rounds.
        while (res.result && (res.result.status === 'git_probe' || res.result.status === 'prefetch')) {
          if (res.result.status === 'git_probe') {
            const probes = Array.isArray(res.result.gitProbe) ? res.result.gitProbe : [];
            // With the prefetch on, a source without a record is prepared in the next round.
            const probed = await probeGitSources(
              ctx,
              probes,
              fetchers,
              keys,
              prefetchArgs.length > 0,
            );
            if (probed.fallback) {
              return probed;
            }
          } else {
            const fetched = await prefetchInGitSession(ctx, res.result, nodes, fetchers, keys, aside);
            if (fetched.fallback) {
              return fetched;
            }
            counts.downloaded += fetched.downloaded;
            counts.prepared += fetched.prepared;
          }
          session.send(keys);
          if (ui) {
            ui.start('Installing from store');
          }
          res = await session.next();
        }
        // Awaited, so `close()` runs once the session has exited and never ends one that has
        // already published `node_modules`.
        return await finishGitSession(session, res, warnings, ctx, counts);
      } finally {
        session.close();
      }
    };

    // The session's last answer, once the run exited cleanly: `done` or `noop` as
    // `{ result, warnings, npmConfig, downloaded, prepared }`, anything else as `{ fallback }`.
    const finishGitSession = async (session, res, warnings, ctx, counts = {}) => {
      if (!res.result) {
        return { fallback: res.error };
      }
      const exited = await session.finish();
      if (exited.error) {
        return { fallback: exited.error };
      }
      debugLog(`git session: ${session.answered} answers from one fast-path run`);
      const { status } = res.result;
      if (status === 'done' || status === 'noop') {
        return {
          result: res.result,
          warnings,
          npmConfig: ctx,
          downloaded: counts.downloaded || 0,
          prepared: counts.prepared || 0,
        };
      }
      reportReasons(res.result);
      return { fallback: `status=${status} reason=${res.result.reason || 'unknown'}` };
    };

    // Partial Fast-Path Install of a lockfile without Git dependencies: some registry packages
    // are in neither the Package Store nor `_cacache`. Fetch only those (see `fetchIntoStore`),
    // starting with the requests of `first` as soon as npm's config loads. When `first` allows
    // `earlyStaging`, one `fast-path --prefetch-session` run, started at once, plans that round
    // beside the downloads and materializes each package into its staging trees as soon as the
    // hook reports it stored. Once a round is fetched, the run plans again and installs, adopting
    // what it staged. Without it (a workspace with install scripts, while scripts run), or once
    // that run has exited early, the hook runs the Fast-Path again after each round. A round that
    // fetched packages without a SHA-512 in the lockfile (`cacheOnly`) plans again with the
    // prefetch on: the plan holds those packages only now, and with them what only they depend
    // on (an `install-strategy=linked` plan leaves that out), which the next round fetches. A
    // request repeated in a later round falls back. Resolves to `{ result, warnings, downloaded }`
    // or `{ fallback }`, once the session has exited: npm never starts beside it. Nothing in
    // `node_modules` has changed until then.
    const prefetchFastPath = async (first) => {
      if (!Array.isArray(first.prefetch) || first.prefetch.length === 0) {
        return { fallback: 'status=prefetch without packages' };
      }
      const prefetchStart = Date.now();
      // The nonce in the session's staging names, so the hook can remove exactly its trees.
      const stagingTag = first.earlyStaging
        ? require('node:crypto').randomBytes(8).toString('hex')
        : null;
      const session = stagingTag
        ? startSession(
            ['--prefetch-session', '--staging-tag', stagingTag, ...prefetchArgs],
            true,
            stagingTag,
          )
        : null;
      // Whether the session follows the rounds: it stops when it exits before the hook reported
      // a round fetched.
      let following = Boolean(session);
      // Set while the session's run decides on its own, after a round: a fallback then stops it
      // before it can publish. Otherwise it only waits for the hook, and closing `stdin` lets it
      // clean up.
      let running = false;
      try {
        let ctx;
        try {
          ctx = await loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command });
        } catch (err) {
          return { fallback: `prefetch: npm config unavailable (${err && err.message})` };
        }
        const worker = prefetchWorker(ctx);
        const asked = new Set();
        let answer = first;
        let downloaded = 0;
        let rounds = 0;
        for (;;) {
          const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
          if (requests.length === 0) {
            return { fallback: 'status=prefetch without packages' };
          }
          for (const req of requests) {
            const key = `${req.location}\0${req.resolved}`;
            if (asked.has(key)) {
              return { fallback: `prefetch: ${req.location} is still missing after fetching it` };
            }
            asked.add(key);
          }
          const roundStart = Date.now();
          let streamed = 0;
          if (ctx.opts.progress === false && ui) {
            ui.close();
          }
          const progress = prefetchProgress(requests.length);
          const stopListening = listenForInterrupt(answer);
          // Wait for every fetch, so none still runs beside npm after a fallback. npm's agent opens
          // at most `maxsockets` connections to each origin anyway; building only the next few
          // requests puts the first one on the wire sooner.
          const outcomes = await settleBounded(
            requests,
            prefetchLimit(ctx.opts),
            (req) => requestOrigin(req.resolved),
            async (req, release) => {
              const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
              streamed += wasStreamed ? 1 : 0;
              if (following && !req.cacheOnly) {
                session.send({ stored: req.integrity });
              }
              progress.tick(req.name);
            },
          );
          stopListening();
          progress.done();
          debugLog(
            `prefetch: ${requests.length} packages in ${Date.now() - roundStart}ms (${streamed} streamed)`,
          );
          logPrefetchTimeline(roundStart, requests.length);
          const failed = outcomes.find((outcome) => outcome.status === 'rejected');
          if (failed) {
            const err = failed.reason;
            return { fallback: `prefetch failed (${err && (err.code || err.message)})` };
          }
          downloaded += requests.length;
          rounds += 1;
          const cacheOnly = requests.some((req) => req.cacheOnly);
          if (following && session.ended) {
            following = false;
            debugLog(`prefetch: session ended early (${session.failure}), running the Fast-Path again`);
            session.reclaim();
          }
          let res;
          if (following) {
            if (ui) {
              ui.start('Installing from store');
            }
            const runStart = Date.now();
            running = true;
            session.send(cacheOnly ? { fetched: true, cacheOnly: true } : { fetched: true });
            const stopForwarding = forwardInterrupts(session);
            res = await session.next();
            stopForwarding();
            running = false;
            if (debug) {
              const runStatus = res.result && typeof res.result.status === 'string' ? res.result.status : 'error';
              debugLog(`timeline fast-path start=${runStart} end=${Date.now()} status=${runStatus}`);
            }
          } else {
            res = runFastPath(cacheOnly ? prefetchArgs : []);
          }
          if (!res.result) {
            return { fallback: res.error || res.spawnError };
          }
          const { status } = res.result;
          if (status === 'done' || status === 'noop') {
            if (following) {
              const exited = await session.finish();
              if (exited.error) {
                return { fallback: exited.error };
              }
            }
            if (rounds > 1) {
              debugLog(`prefetch: ${downloaded} packages in ${Date.now() - prefetchStart}ms in all`);
            }
            return { result: res.result, warnings: [], downloaded };
          }
          if (cacheOnly && status === 'prefetch') {
            answer = res.result;
            continue;
          }
          reportReasons(res.result);
          return { fallback: `status=${status} reason=${res.result.reason || 'unknown'}` };
        }
      } finally {
        if (session) {
          await session.stop(running);
        }
      }
    };

    const Module = require('node:module');
    const origLoad = Module._load;

    // Loading npm's config is asynchronous, so a `git` or `prefetch` answer takes over npm's main
    // module and decides there. Until then nothing has changed: a fallback loads npm's main module
    // as Node would have.
    const deferToMain = (task) => {
      let deferred = false;
      Module._load = function npmReflinkDeferredMain(request, parent, isMain) {
        if (!isMain || deferred) {
          return origLoad.apply(this, arguments);
        }
        deferred = true;
        Module._load = origLoad;
        const self = this;
        const args = arguments;
        const runNpm = () => origLoad.apply(self, args);
        task()
          .catch((err) => ({ fallback: `fast-path failed (${err && err.message})` }))
          .then((outcome) => {
            if (outcome.result) {
              startFinish(
                outcome.result,
                runNpm,
                outcome.warnings,
                outcome.npmConfig,
                outcome.downloaded || 0,
                outcome.prepared || 0,
              );
              return;
            }
            fallBackToNpm(outcome.fallback);
            runNpm();
          });
        return {};
      };
    };

    // Trees a killed `npm ci` left aside while it prepared a Git dependency.
    let retired = 0;
    try {
      retired = retireTreesAside(fs, path, bin);
    } catch (err) {
      debugLog(`could not retire node_modules left aside (${err && err.message})`);
    }
    if (retired > 0) {
      debugLog(`retired ${retired} node_modules an interrupted install left aside`);
    }
    const first = runFastPath(prefetchArgs);
    if (first.spawnError) {
      debugLog(`fallback: ${first.spawnError}`);
      if (ui) {
        ui.close();
      }
      return;
    }
    if (first.error) {
      fallBackToNpm(first.error);
      return;
    }
    const result = first.result;
    if (result.status === 'git') {
      deferToMain(() => gitFastPath(result));
      return;
    }
    if (result.status === 'prefetch') {
      deferToMain(() => prefetchFastPath(result));
      return;
    }
    if (result.status !== 'done' && result.status !== 'noop') {
      fallBackToNpm(
        `status=${result.status} reason=${result.reason || 'unknown'}`,
        postResolveRun(result),
      );
      reportReasons(result);
      return;
    }

    // Steps 8 onward, once the Fast-Path is done: `runNpm` loads npm's main module, for when the
    // published tree still needs npm to run its scripts. `npmConfig` is the config `gitFastPath`
    // loaded (see `loadNpmConfig`), if it ran.
    function startFinish(
      result,
      runNpm,
      gitWarnings = [],
      npmConfig = null,
      downloaded = 0,
      prepared = 0,
    ) {
    const scriptPlan = Array.isArray(result.scriptPlan) ? result.scriptPlan : [];
    const binPhases = Array.isArray(result.binPhases) ? result.binPhases : [];
    const unreviewedScripts = Array.isArray(result.unreviewedScripts)
      ? result.unreviewedScripts
      : [];
    const ignoreScripts = Boolean(result.ignoreScripts);
    const silent = Boolean(result.silent);
    const added = typeof result.added === 'number' && result.added >= 0 ? result.added : 0;
    // What an in-place update of the existing tree removed and replaced.
    const removed = typeof result.removed === 'number' && result.removed >= 0 ? result.removed : 0;
    const changed = typeof result.changed === 'number' && result.changed >= 0 ? result.changed : 0;
    const publishedTrees =
      result.status === 'done' && Array.isArray(result.publishedTrees) ? result.publishedTrees : [];
    // Armed from here until the dependency and workspace scripts are done (see
    // `armInterruptRollback`). `rollbackWhere` becomes npm's prefix once npm loads.
    let rollbackWhere = cwd;

    // `npm install` saves `package-lock.json` (or `npm-shrinkwrap.json`) once the dependency and
    // workspace scripts succeed and before the root's lifecycle scripts run (`reify.js`
    // `#saveIdealTree` after `[_build]`, `Shrinkwrap#save` writing the file in place): extraneous
    // pruning and/or normalized `bin` entries. Absent when npm leaves the lockfile as it is.
    const lockfileSave =
      result.lockfileSave &&
      typeof result.lockfileSave.file === 'string' &&
      typeof result.lockfileSave.contents === 'string'
        ? result.lockfileSave
        : null;
    const hiddenLockfileSave =
      typeof result.hiddenLockfileSave === 'string' ? result.hiddenLockfileSave : null;
    const saveLockfile = (where) => {
      if (lockfileSave) {
        fs.writeFileSync(path.join(where, lockfileSave.file), lockfileSave.contents);
        debugLog(`saved ${lockfileSave.file}`);
      }
      if (hiddenLockfileSave) {
        fs.writeFileSync(
          path.join(where, 'node_modules', '.package-lock.json'),
          hiddenLockfileSave,
        );
        debugLog('synced node_modules/.package-lock.json on no-op install');
      }
    };

    // npm's summary line, or the install UI on a TTY (see `renderInstallUi`). `silentNow` and
    // `colorNow` are npm's own once it has loaded; `write` is npm's output channel then.
    // Deprecations print only when npm would show warnings. Off a TTY, `warnedByNpm` says npm's
    // log already printed them; otherwise they go to stderr ahead of the summary, as from reify.
    const deprecations = showsWarnings(result.loglevel || 'notice')
      ? resultDeprecations(result, () => npmTextCleaner(npmDir))
      : [];
    // npm logs these building the ideal tree, before anything it installs.
    const engineWarnings = resultEngineWarnings(result);
    // npm logs these loading its config, before the command starts.
    const configWarnings = resultConfigWarnings(result);
    const writeSummary = (where, count, options = {}) => {
      const { silentNow = silent, colorNow = result.color !== false, warnedByNpm = false } =
        options;
      // The summary takes the progress display's place.
      if (ui) {
        ui.close();
      }
      if (!warnedByNpm && showsWarnings(result.loglevel || 'notice')) {
        writeNpmWarnings(npmDir, configWarnings.map((w) => [w.message]), colorNow);
        writeEngineWarnings(npmDir, engineWarnings, colorNow);
      }
      const write = options.write || ((line) => process.stdout.write(`${line}\n`));
      const mode = installUiMode({ silent: silentNow, color: colorNow });
      if (!mode) {
        if (!warnedByNpm) {
          writeDeprecations(deprecations, colorNow);
        }
        if (!silentNow) {
          write(formatSummaryLine(count, startedAt, removed, changed));
        }
        return;
      }
      const { deps, total } = installUiData(fs, path, where);
      const lines = renderInstallUi(mode, {
        added: count,
        removed,
        changed,
        total,
        elapsedMs: Math.max(0, Date.now() - startedAt),
        npmVersion,
        deps,
        sources: (() => {
          const fetched = Math.min(downloaded, count);
          const built = Math.min(prepared, count - fetched);
          return [
            `${count - fetched - built} from store`,
            `${fetched} downloaded`,
            ...(built > 0 ? [`${built} prepared`] : []),
          ];
        })(),
        deprecations: mode.minimal ? [] : deprecations,
      });
      process.stdout.write(`${lines.join('\n')}\n`);
    };
    const disarmInterrupt =
      scriptPlan.length > 0 && publishedTrees.length > 0
        ? armInterruptRollback(
            () =>
              rollbackPublishedTrees(spawnSync, bin, rollbackWhere, publishedTrees, parsed.command),
            (rolledBack) =>
              writeInterrupted(
                startedAt,
                rolledBack
                  ? 'node_modules rolled back'
                  : 'node_modules may be incomplete; run npm install again',
                { color: result.color !== false, silent },
              ),
          )
        : () => {};

    debugLog(
      `dispatch version=${HOOK_VERSION} status=${result.status} added=${added} scripts=${scriptPlan.length} unreviewed=${unreviewedScripts.length} npmMajor=${npmMajor}`,
    );

    // 8. Short-circuit npm's main entrypoint. When dependency/workspace/root lifecycle scripts or
    //    npm 11.20+/12+ allowScripts warnings must run, or npm must write timers, load npm itself (`new Npm()`,
    //    `await npm.load()`, `ExitHandler`) so scripts receive npm's exact `set-envs` environment,
    //    `NODE_ENV`, display/log rendering across npm 10/11/12, and loglevel handling. Otherwise
    //    write the summary line directly without npm JS startup.
    const hasAllowScriptsReporter =
      npmMajor >= 12 ||
      (npmMajor === 11 && fs.existsSync(path.join(npmDir, 'lib/utils/check-allow-scripts.js')));
    const reportableUnreviewed = hasAllowScriptsReporter ? unreviewedScripts : [];
    const needsRootLifecycle =
      !ignoreScripts && hasRootLifecycleScripts(fs, path, cwd, lifecycleEvents);
    const needsNpmApi =
      result.timing ||
      scriptPlan.length > 0 ||
      needsRootLifecycle ||
      reportableUnreviewed.length > 0 ||
      gitWarnings.length > 0;
    const buildCandidates = Array.isArray(result.buildCandidates) ? result.buildCandidates : [];
    // When every script to run is a dependency's the build cache may serve, and npm has nothing
    // else to print, npm is needed only for what the build cache misses: serve first with npm's
    // config loaded on its own (or the one the Git keys came from), and load npm only on a miss.
    const candidateLocations = new Set(
      buildCandidates.filter((c) => c && typeof c.location === 'string').map((c) => c.location),
    );
    const serveBeforeNpm =
      scriptPlan.length > 0 &&
      !needsRootLifecycle &&
      reportableUnreviewed.length === 0 &&
      gitWarnings.length === 0 &&
      process.env.NPM_REFLINK_BUILD_CACHE !== '0' &&
      scriptPlan.every((item) => !item.isWorkspace && candidateLocations.has(item.location));

    // `timing` asks npm to write its timing file when it finishes, so npm still loads then.
    let npmWritesTiming = false;
    // Serves the build cache with npm's config loaded on its own. Resolves to the build cache, or
    // `null` when it can't be served this way (npm loads and serves it as usual).
    const serveWithoutNpm = async () => {
      let loaded = npmConfig;
      if (loaded) {
        debugLog('build cache: keyed on the npm config the Git keys came from');
      } else {
        try {
          loaded = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
        } catch (err) {
          debugLog(`build cache: npm config unavailable before npm loads (${err && err.message})`);
          return null;
        }
      }
      const { config } = loaded.captured;
      npmWritesTiming = Boolean(config.get('timing'));
      const buildCache = createBuildCache({
        spawn,
        fs,
        path,
        bin,
        loadConfig: () => buildCacheConfig(config, loaded.env),
        flat: loaded.flat,
        env: loaded.env,
        npmVersion,
        candidates: buildCandidates,
        // `npm.prefix`: global installs never take the Fast-Path.
        where: config.localPrefix || cwd,
      });
      if (buildCache) {
        await serveBuildCache(buildCache);
      }
      return buildCache;
    };

    // Serves the build cache, as a step of the progress display.
    const serveBuildCache = async (buildCache) => {
      if (ui) {
        ui.start('Restoring builds');
      }
      await buildCache.serve();
      if (ui) {
        if (buildCache.hits.size > 0) {
          ui.done(`Restored ${pluralCount(buildCache.hits.size, 'build')} from cache`);
        } else {
          ui.idle();
        }
      }
    };

    // Every script was a build hit: what npm would do after them, without npm.
    const finishServed = (buildCache) => {
      // No script ran, but a served `preinstall` still comes before its pass's bin phase.
      try {
        for (const phase of binPhases) {
          linkBinPhase(fs, path, spawnSync, bin, buildCache.where, phase.links, new Set());
        }
      } catch (binErr) {
        disarmInterrupt();
        rollbackPublishedTrees(spawnSync, bin, buildCache.where, publishedTrees, parsed.command);
        throw binErr;
      }
      disarmInterrupt();
      buildCache.report();
      saveLockfile(buildCache.where);
      // Keep the Hidden Lockfile's mtime >= every restored package directory's, as after scripts.
      const hiddenLockPath = path.join(buildCache.where, 'node_modules', '.package-lock.json');
      try {
        const now = new Date();
        fs.utimesSync(hiddenLockPath, now, now);
      } catch {
        // Best-effort refresh.
      }
      writeSummary(buildCache.where, added);
      process.exitCode = 0;
    };

    // `served`: the build cache `serveWithoutNpm` already served, if any.
    const finishFastPath = async (api, served = null) => {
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
          // npm 11.10+ holds the warnings from loading its config (unknown keys) until a command
          // without its own definitions starts, as `ci` and `install` are (`Npm#exec`); this npm
          // starts none. npm 11.2 to 11.9 logged them as it loaded.
          if (typeof npm.config.logWarnings === 'function') {
            npm.config.logWarnings();
          }
          // npm 12+ (`BaseCommand.validateCli`) reports file config unknowns after `npm.load()`,
          // rather than queuing them inside `Config#logWarnings()`.
          if (
            typeof npm.config.getUnknownConfigs === 'function' &&
            !npm.config.get('strict-npmrc')
          ) {
            for (const where of ['builtin', 'project', 'user', 'global']) {
              for (const u of npm.config.getUnknownConfigs(where)) {
                const display = u.baseKey ? `"${u.baseKey}" (${u.key})` : `"${u.key}"`;
                log.warn(
                  `Unknown ${u.where} config ${display}. This will stop working in the next ` +
                    'major version of npm. See `npm help npmrc` for supported config options.',
                );
              }
            }
          }
          // What Arborist would have logged building the ideal tree, through npm's log.
          for (const args of engineWarnings) {
            log.warn('EBADENGINE', ...args);
          }
          // What pacote would have logged extracting the Git dependencies, through npm's log.
          for (const message of gitWarnings) {
            log.warn(message);
          }
          // What reify would have logged extracting deprecated packages, through npm's log, unless
          // the install UI shows them.
          const npmColor = typeof npm.color === 'boolean' ? npm.color : result.color !== false;
          const uiShowsWarnings = Boolean(
            installUiMode({ silent: Boolean(npm.silent), color: npmColor }),
          );
          if (!uiShowsWarnings) {
            for (const { id, message } of resultDeprecations(result)) {
              log.warn('deprecated', `${id}: ${message}`);
            }
          }
          const where = npm.prefix || cwd;
          rollbackWhere = where;
          const effectiveScriptShell = npm.config.get('script-shell') || undefined;
          const foregroundScripts = Boolean(npm.config.get('foreground-scripts'));
          const depStdio = foregroundScripts ? 'inherit' : 'pipe';

          const trashedLocations = new Set();
          const trashedUncountedLocations = new Set();
          const trashedBins = new Set();

          // 8a. Serve dependencies whose built folder the Package Store has (see
          //     `createBuildCache`), then run the remaining dependency and workspace lifecycle
          //     scripts in rebuild.js order.
          let buildCache = served;
          if (buildCache) {
            if (buildCache.where !== where) {
              debugLog(`build cache: served under ${buildCache.where}, npm prefix is ${where}`);
            }
            buildCache.rekey(buildCacheConfig(npm.config), process.env);
          } else {
            buildCache = createBuildCache({
              spawn,
              fs,
              path,
              bin,
              loadConfig: () => buildCacheConfig(npm.config),
              flat: npm.flatOptions || {},
              env: process.env,
              npmVersion,
              candidates: buildCandidates,
              where,
            });
            if (buildCache) {
              await serveBuildCache(buildCache);
            }
          }
          let buildSaved = !buildCache;
          // Links the bin phases due before the script at index `upTo`. A failed script throws
          // before its pass's bin phase, so `rebuild` never links it, and neither does this.
          let nextBinPhase = 0;
          const linkBinPhasesBefore = (upTo) => {
            while (nextBinPhase < binPhases.length && binPhases[nextBinPhase].before <= upTo) {
              const phase = binPhases[nextBinPhase];
              nextBinPhase += 1;
              try {
                linkBinPhase(fs, path, spawnSync, bin, where, phase.links, trashedLocations);
              } catch (binErr) {
                disarmInterrupt();
                rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
                throw binErr;
              }
            }
          };
          // Scripts with `foreground-scripts` write to the terminal themselves.
          if (ui && foregroundScripts) {
            ui.close();
          }
          const scriptsToRun = scriptPlan.filter(
            (item) => !(buildCache && !item.isWorkspace && buildCache.hits.has(item.location)),
          ).length;
          let scriptsRan = 0;
          if (ui && scriptsToRun > 0) {
            ui.start('Running scripts', { total: scriptsToRun });
          }
          for (const [index, item] of scriptPlan.entries()) {
            linkBinPhasesBefore(index);
            // Dependencies run first. Save what their scripts built before a workspace script,
            // which may change a dependency's folder, runs.
            if (!buildSaved && item.isWorkspace) {
              buildSaved = true;
              await buildCache.save(trashedLocations);
            }
            if (trashedLocations.has(item.location)) {
              continue;
            }
            const built = Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);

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
              // `rebuild.js` passes `node.resolved` and `node.integrity` as they are, and a
              // `null` one (a Git dependency's integrity, a workspace's, or a linked `.store`
              // package's) reaches the script as the string "null". A linked workspace's
              // `IsolatedNode` has no `resolved` at all, and Node leaves an `undefined` one unset.
              npm_package_resolved: item.resolvedUnset ? undefined : (item.resolved ?? null),
              npm_package_integrity: item.integrity ?? null,
            };
            // Mirrors `rebuild.js#L336-L339`: expose a linked `.store` package's sibling
            // `node_modules` via `NODE_PATH` so external bins resolve its dependencies.
            if (typeof item.nodePath === 'string' && item.nodePath !== '') {
              env.NODE_PATH = [path.resolve(where, item.nodePath), process.env.NODE_PATH]
                .filter(Boolean)
                .join(path.delimiter);
            }

            try {
              if (!built) {
                log.info(
                  'run',
                  pkg._id,
                  item.event,
                  item.location,
                  (pkg.scripts && pkg.scripts[item.event]) || '',
                );
                if (ui) {
                  ui.update({ done: scriptsRan, detail: `${pkg.name || item.location} ${item.event}` });
                }
                scriptsRan += 1;
                await runScript({
                  event: item.event,
                  path: pkgDir,
                  pkg,
                  stdio: depStdio,
                  env,
                  scriptShell: effectiveScriptShell,
                });
                if (ui) {
                  ui.update({ done: scriptsRan });
                }
              }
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
                if (Array.isArray(item.optionalRemoveUncountedPaths)) {
                  for (const loc of item.optionalRemoveUncountedPaths) {
                    trashedUncountedLocations.add(loc);
                  }
                }
                if (Array.isArray(item.optionalRemoveBins)) {
                  for (const binRel of item.optionalRemoveBins) {
                    trashedBins.add(binRel);
                  }
                }
                continue;
              }
              disarmInterrupt();
              rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
              throw scriptErr;
            }
          }
          linkBinPhasesBefore(Infinity);
          if (ui && scriptsRan > 0) {
            ui.done(`Ran ${pluralCount(scriptsRan, 'script')}`);
          }

          if (!buildSaved) {
            await buildCache.save(trashedLocations);
          }
          // Every dependency and workspace script finished: the tree is complete. npm doesn't
          // roll back for root scripts either.
          disarmInterrupt();
          if (buildCache) {
            buildCache.report();
          }

          let effectiveAdded = added;
          if (trashedLocations.size > 0) {
            pruneTrashedOptionalDeps(
              fs,
              path,
              where,
              trashedLocations,
              trashedBins,
              result.hiddenLockfileFormat,
            );
            let trashedCounted = 0;
            for (const loc of trashedLocations) {
              if (!trashedUncountedLocations.has(loc)) {
                trashedCounted += 1;
              }
            }
            effectiveAdded = Math.max(0, effectiveAdded - trashedCounted);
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
          saveLockfile(where);

          // 8b. Run root lifecycle scripts, which write to the terminal themselves.
          if (needsRootLifecycle) {
            if (ui) {
              ui.close();
            }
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

          // 8c. Emit the summary (or the install UI) and npm 11.20+/12+ unreviewed/blocked
          //     scripts warning.
          writeSummary(where, effectiveAdded, {
            silentNow: Boolean(npm.silent),
            colorNow: npmColor,
            warnedByNpm: true,
            write: (line) => output.standard(line),
          });
          if (!npm.silent) {
            const remainingUnreviewed = reportableUnreviewed.filter(
              (entry) => !trashedLocations.has(entry.location),
            );
            emitUnreviewedScriptsWarning(log, npmMajor, remainingUnreviewed);
          }
        } catch (e) {
          disarmInterrupt();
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

      saveLockfile(cwd);
      writeSummary(cwd, added);

      process.exitCode = 0;
    };

      const onFinishError = (err) => {
        disarmInterrupt();
        debugLog(`lifecycle script failed: ${err && err.message}`);
        const code = err && typeof err.code === 'number' && err.code > 0 ? err.code : 1;
        process.exitCode = code;
      };
      // Loads npm's lifecycle API and finishes with it, or lets npm run normally without it.
      const finishWithNpm = (served) => {
        // npm's display draws through the progress display, or that closes before npm loads.
        if (ui && !preloadNpmDisplay(fs, path, npmDir)) {
          ui.close();
        }
        let api;
        try {
          api = loadNpmLifecycleApi(path, npmDir);
        } catch (err) {
          // The tree is already published; let npm run normally so scripts still run. npm's
          // reify handles interrupts from here.
          debugLog(`fallback: npm lifecycle API failed to load (${err && err.message})`);
          disarmInterrupt();
          runNpm();
          return;
        }
        finishFastPath(api, served).catch(onFinishError);
      };
      if (serveBeforeNpm) {
        serveWithoutNpm()
          .catch((err) => {
            debugLog(`build cache: serving before npm loads failed (${err && err.message})`);
            return null;
          })
          .then((served) => {
            const misses = served
              ? scriptPlan.filter((item) => !served.hits.has(item.location)).length
              : scriptPlan.length;
            if (served && misses === 0 && !npmWritesTiming) {
              debugLog('npm load skipped: the build cache served every script');
              finishServed(served);
              return;
            }
            debugLog(
              `npm load: ${misses} of ${scriptPlan.length} scripts still run${npmWritesTiming ? ' (timing)' : ''}`,
            );
            finishWithNpm(served);
          })
          .catch(onFinishError);
        return;
      }
      if (needsNpmApi) {
        finishWithNpm(null);
        return;
      }
      finishFastPath(null).catch(onFinishError);
    }

    let intercepted = false;
    Module._load = function npmReflinkInterceptMain(request, parent, isMain) {
      if (isMain && !intercepted) {
        intercepted = true;
        Module._load = origLoad;
        const self = this;
        const args = arguments;
        let main = {};
        startFinish(result, () => {
          main = origLoad.apply(self, args);
        });
        return main;
      }
      return origLoad.apply(this, arguments);
    };
  } catch (err) {
    debugLog(`caught unexpected error: ${err && err.message}`);
    const ui = installProgress();
    if (ui) {
      ui.close();
    }
  }
})();

// For tests: requiring the hook outside npm installs nothing and exposes the config encoder and
// loader, the build cache key inputs, the build cache planner of npm's path, Resolution Prefetch's
// `allow-remote` exemption, the `getKey` cache patch, and the progress display's `display.js`
// patch and line formatting.
module.exports = {
  registryExemption,
  encodeConfigValue,
  encodeConfigLayer,
  subtreeDigest,
  planExtractHookBuild,
  loadNpmConfig,
  gitChildConfig,
  buildCacheConfig,
  keyToolchain,
  canonicalJson,
  createWorkerClient,
  resultDeprecations,
  patchIsolatedReifierSource,
  GETKEY_TEXTS,
  reifyIgnoresLinkedActualChildren,
  reifyDetachesInert,
  reifyTrashesSkippedOptional,
  canSkipLinkedLoadActual,
  postResolveOptionsDecline,
  postResolveTreeDecline,
  postResolveDiff,
  postResolveGrant,
  postResolveTreeFacts,
  postResolveNormalizeBins,
  saveLockfileText,
  wrapHostedGitFromUrl,
  wrapSemverSatisfies,
  pickCacheKey,
  cachePicks,
  handOffQuickAudit,
  hiddenLockfileLoadsCleanly,
  readHiddenLockfile,
  patchNpmDisplaySource,
  PROGRESS_METHOD_TEXTS,
  createInstallProgress,
  fitLine,
  stepDuration,
  formatCount,
  prefetchLimit,
  requestOrigin,
  settleBounded,
  downloadIntoStore,
};
