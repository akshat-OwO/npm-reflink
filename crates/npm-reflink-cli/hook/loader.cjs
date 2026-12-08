// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

// The file `NODE_OPTIONS` preloads. It runs the hook's main module (`hook/hook.cjs` in the source
// tree), which `npm-reflink hook path` writes next to this file under a name that carries a digest
// of its contents, from a V8 code cache. Compiling the main module costs more on every npm start
// than a no-op install spends in it; a code cache skips that.
//
// V8 accepts a code cache whose source has the same length, so each cache belongs to one main
// module file, whose name changes with its contents, and to one Node version and architecture.
// An install that the hook served writes the cache at exit when it was missing or V8 rejected it,
// so it holds every function that install compiled. Anything that goes wrong here loads the main
// module the ordinary way.
const MAIN_MODULE = '__NPM_REFLINK_MAIN__';

(function npmReflinkLoader() {
  const fs = require('node:fs');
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

  const cacheFile = `${file}.${process.version}-${process.arch}.v8cache`;
  let cachedData;
  try {
    cachedData = fs.readFileSync(cacheFile);
  } catch {
    // No cache yet.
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
  if (cachedData === undefined || script.cachedDataRejected) {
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
