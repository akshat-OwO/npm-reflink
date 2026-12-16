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

function patchNpmDisplaySource(source) {
  if (typeof source !== 'string') {
    return null;
  }
  const classStart = source.indexOf('\nclass Progress {\n');
  const classEnd = classStart === -1 ? -1 : source.indexOf('\n}\n', classStart);
  if (
    classStart === -1 ||
    classEnd === -1 ||
    source.indexOf('\nclass Progress {\n', classStart + 1) !== -1
  ) {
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
      patched: `${header} const npmReflinkProgress =` +
        ` globalThis[Symbol.for('npm-reflink.progress')]; if` +
        ` (npmReflinkProgress) { return npmReflinkProgress.${name}` +
        `(...arguments) }`,
    });
  }
  edits.sort((a, b) => b.at - a.at);
  let out = source;
  for (const edit of edits) {
    out = out.slice(0, edit.at) + edit.patched + out.slice(edit.at + edit.header.length);
  }
  return out;
}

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
  const packageName = (location) => {
    const at = location.lastIndexOf('node_modules/');
    return at === -1 ? location : location.slice(at + 'node_modules/'.length);
  };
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
          detail: `${pluralCount(resolved, 'package')} · ` +
            `${packageName(name.slice('idealTree:'.length))}`,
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
        const [, , event, ...rest] = name.split(':');
        if (process.env.npm_config_foreground_scripts === 'true') {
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
      ui.done(
        resolved > 0 ? `Resolved ${pluralCount(resolved, 'package')}` : 'Resolved dependencies',
      );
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

function prefetchProgress(total, gitTotal = 0) {
  const ui = installProgress();
  if (!ui) {
    return { tick() {}, tickGit() {}, done() {} };
  }
  let fetched = 0;
  let prepared = 0;
  const gitDetail = () =>
    gitTotal > 0
      ? `${prepared}/${gitTotal} Git ${gitTotal === 1 ? 'dependency' : 'dependencies'}`
      : '';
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
        parts.push(`${total > 0 ? 'prepared' : 'Prepared'} ${prepared} Git` +
          ` ${prepared === 1 ? 'dependency' : 'dependencies'}`);
      }
      if (parts.length === 0) {
        ui.idle();
        return;
      }
      ui.done(parts.join(', '));
    },
  };
}
