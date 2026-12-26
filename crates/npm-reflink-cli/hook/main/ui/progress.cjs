const PROGRESS_KEY = Symbol.for('npm-reflink.progress');
const PROGRESS_SHOW_AFTER_MS = 200;
const PROGRESS_FRAME_MS = 80;
const PROGRESS_FRAMES = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const PROGRESS_BAR_WIDTH = 24;
const PROGRESS_LABEL_WIDTH = 17;

function formatCount(n) {
  return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ',');
}

function pluralCount(n, noun) {
  return n === 1 ? `1 ${noun}` : `${formatCount(n)} ${noun}s`;
}

function stepDuration(ms) {
  const t = Math.max(0, Math.floor(ms));
  if (t < 1_000) return `${t}ms`;
  if (t < 10_000) return `${Math.floor(t / 1_000)}.${Math.floor((t % 1_000) / 100)}s`;
  if (t < 60_000) return `${Math.floor(t / 1_000)}s`;
  return `${Math.floor(t / 60_000)}m ${Math.floor((t % 60_000) / 1_000)}s`;
}

function fitLine(line, columns) {
  const max = Math.max(0, columns - 1);
  let out = '';
  let visible = 0;
  let styled = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === '\x1b') {
      const m = /^\x1b\[[0-9;]*[A-Za-z]/.exec(line.slice(i));
      if (m) {
        styled = true;
        out += m[0];
        i += m[0].length - 1;
        continue;
      }
    }
    if (visible === max) {
      return styled ? `${out}\x1b[0m` : out;
    }
    out += ch;
    visible += 1;
  }
  return out;
}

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

function createInstallProgress(startedAt) {
  const stream = process.stderr;
  const columns = () => (stream.columns >= 20 ? stream.columns : 80);
  let show = false;
  let color = false;
  let visible = false;
  let paused = false;
  let closed = false;
  const steps = [];
  let shown = 0;
  let live = null;
  let liveDrawn = false;
  let frame = 0;
  let mark = startedAt;
  let timer = null;
  let handedOff = false;
  let waitingForNpm = false;

  const write = (text) => {
    try {
      stream.write(text);
    } catch {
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
      return `${spin} ${live.label.padEnd(PROGRESS_LABEL_WIDTH)}${bar(done, live.total)}` +
        `  ${bold(`${formatCount(done)}/${formatCount(live.total)}`)}` +
        `${detail}`;
    }
    const elapsed = Date.now() - live.since;
    const time = elapsed >= 1_000 ? ` ${dim(`· ${stepDuration(elapsed)}`)}` : '';
    return `${spin} ${live.label}${detail}${time}`;
  };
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
    waitForNpm() {
      if (closed) {
        return;
      }
      waitingForNpm = true;
      show = true;
      startTimer();
    },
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
    note(text) {
      if (closed) {
        return;
      }
      steps.push({ text, note: true });
      draw();
    },
    idle() {
      live = null;
      draw();
    },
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
      if (handedOff) {
        args.push('--progress-resumed');
      }
      handedOff = true;
      return args;
    },
    adopt(report) {
      if (closed || !report || !Array.isArray(report.steps)) {
        return;
      }
      const valid = report.steps.filter((step) => step && typeof step.text === 'string');
      const printed = Math.min(Number(report.printed) || 0, valid.length);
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

let npmStderrColor = true;
let postResolveInstalled = false;

function notePostResolveInstall() {
  postResolveInstalled = true;
}

function installProgress() {
  return globalThis[PROGRESS_KEY] || null;
}
