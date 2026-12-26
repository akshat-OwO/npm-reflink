const NOTICE_COLORS = { heading: ['1', '22'], level: ['96', '39'], title: ['94', '39'] };

function runBannerStyle(fs, path, runScriptLib, npmDir) {
  const read = (file) => {
    try {
      return fs.readFileSync(file, 'utf8');
    } catch {
      return '';
    }
  };
  const source = read(path.join(runScriptLib, 'run-script-pkg.js'));
  if (source.includes("log.notice('run'")) {
    const display = read(path.join(npmDir, 'lib', 'utils', 'display.js'));
    return { notices: true, shownOnce: display.includes('#seenNotices') };
  }
  return source.includes('output.standard(banner)') ? { notices: false } : null;
}

function runBannerNotices({ id, scriptEvent, command }) {
  return [id ? `${id} ${scriptEvent}` : scriptEvent, command.trim()];
}

function runBannerText({ id, scriptEvent, command }) {
  const title = id ? `${id} ${scriptEvent}` : scriptEvent;
  return `\n> ${title}\n> ${command.trim().replace(/\n/g, '\n> ')}\n`;
}

function createRunBanner({ fs, path, npmDir, runScriptLib, loglevel, color }) {
  const style = runBannerStyle(fs, path, runScriptLib, npmDir);
  let format;
  try {
    format = require(path.join(npmDir, 'lib', 'utils', 'format.js')).formatWithOptions;
  } catch {
    format = null;
  }
  if (!style || typeof format !== 'function') {
    return null;
  }
  if (!style.notices) {
    return (banner, done) => {
      if (loglevel === 'silent') {
        done();
        return;
      }
      process.stdout.write(format({ colors: false }, runBannerText(banner)), done);
    };
  }
  const paint = paintsStderr(color);
  const styled = (text, [on, off]) => (paint ? `\x1b[${on}m${text}\x1b[${off}m` : text);
  const prefix = [
    styled('npm', NOTICE_COLORS.heading),
    styled('notice', NOTICE_COLORS.level),
    styled('run', NOTICE_COLORS.title),
  ];
  const seen = new Set();
  return (banner, done) => {
    if (loglevel !== 'notice') {
      done();
      return;
    }
    const shown = runBannerNotices(banner).filter((text) => {
      const repeated = style.shownOnce && seen.has(text);
      seen.add(text);
      return !repeated;
    });
    const lines = shown.map((text) => format({ colors: paint, prefix, redact: false }, text));
    process.stderr.write(lines.join(''), done);
  };
}
