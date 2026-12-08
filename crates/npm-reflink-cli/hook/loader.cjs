// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

// The file `NODE_OPTIONS` preloads. It runs the hook's main module (`hook/hook.cjs` in the source
// tree), which `npm-reflink hook path` writes next to this file under a name that carries a digest
// of its contents, from a V8 code cache. Compiling the main module costs more on every npm start
// than a no-op install spends in it; a code cache skips that.
//
// V8 accepts a code cache whose source has the same length, so each cache belongs to one main
// module file, whose name changes with its contents, and to one Node version, platform,
// architecture and `v8.cachedDataVersionTag()`, which changes with the V8 flags that shape the
// code (`--jitless` rejects a cache written without it, and the other way round).
// An install that the hook served writes the cache at exit when it was missing or V8 rejected it,
// so it holds every function that install compiled. Anything that goes wrong here loads the main
// module the ordinary way.
const MAIN_MODULE = '__NPM_REFLINK_MAIN__';

(function npmReflinkLoader() {
  // The main module's first two checks, repeated here so that a process it would skip reads
  // nothing and loads neither `vm` nor `v8`: `NODE_OPTIONS` preloads this file into every Node
  // process. Keep them in step with `npmReflinkHook` in the main module: a process these checks
  // let through, the main module checks again.
  if (process.env.NPM_REFLINK === '0') {
    return;
  }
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
  const normEntry =
    process.platform === 'win32' ? realEntry.replace(/\\/g, '/').toLowerCase() : realEntry;
  if (!normEntry.endsWith('/npm/bin/npm-cli.js') && !normEntry.endsWith('/npm/lib/cli.js')) {
    return;
  }

  const path = require('node:path');
  const file = path.join(__dirname, MAIN_MODULE);

  let source;
  try {
    source = fs.readFileSync(file, 'utf8');
  } catch {
    // `npm-reflink hook path` replaced the main module since this file was read: npm runs
    // without the hook.
    return;
  }

  // `npm-reflink hook path` removes the caches of other main modules, and of this one, whose names
  // don't end in `-<platform>-<arch>-<8 hex digits>.v8cache`.
  let cacheFile = null;
  try {
    const tag = require('node:v8').cachedDataVersionTag();
    if (Number.isInteger(tag)) {
      const hex = (tag >>> 0).toString(16).padStart(8, '0');
      cacheFile = `${file}.${process.version}-${process.platform}-${process.arch}-${hex}.v8cache`;
    }
  } catch {
    // Without the tag, a cache could belong to other V8 flags: compile without one.
  }
  let cachedData;
  if (cacheFile !== null) {
    try {
      cachedData = fs.readFileSync(cacheFile);
    } catch {
      // No cache yet.
    }
  }

  let script = null;
  let compiled = null;
  try {
    const vm = require('node:vm');
    // The wrapper Node's CommonJS loader puts around a module, on the module's first line, so
    // line numbers match.
    script = new vm.Script(
      `(function (exports, require, module, __filename, __dirname) { ${source}\n})`,
      { filename: file, cachedData },
    );
    compiled = script.runInThisContext();
  } catch {
    compiled = null;
  }
  if (typeof compiled !== 'function') {
    module.exports = require(file);
    return;
  }

  const Module = require('node:module');
  const main = new Module(file, module);
  main.filename = file;
  main.paths = Module._nodeModulePaths(__dirname);
  require.cache[file] = main;
  if (cacheFile !== null && (cachedData === undefined || script.cachedDataRejected)) {
    process.once('exit', () => {
      // Set by the main module when it serves an npm install, so the cache holds its functions.
      if (main.npmReflinkServed !== true) {
        return;
      }
      const tmp = `${cacheFile}.tmp-${process.pid}-${Math.random().toString(36).slice(2)}`;
      try {
        fs.writeFileSync(tmp, script.createCachedData());
        fs.renameSync(tmp, cacheFile);
      } catch {
        try {
          fs.unlinkSync(tmp);
        } catch {
          // Nothing was written.
        }
      }
    });
  }
  compiled.call(main.exports, main.exports, Module.createRequire(file), main, file, __dirname);
  main.loaded = true;
  module.exports = main.exports;
})();
