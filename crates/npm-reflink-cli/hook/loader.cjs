// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

const MAIN_MODULE = '__NPM_REFLINK_MAIN__';
const HANDLED_COMMANDS = [
  'install',
  'i',
  'add',
  'ci',
  'clean-install',
  'update',
  'up',
  'upgrade',
  'udpate',
  'rebuild',
  'rb',
];

(function npmReflinkLoader() {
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

  if (!process.argv.slice(2).some((arg) => HANDLED_COMMANDS.includes(arg))) {
    return;
  }

  const path = require('node:path');
  const file = path.join(__dirname, MAIN_MODULE);

  const countersOn = process.env.NPM_REFLINK_COUNTERS === '1';
  const hookCounters = countersOn
    ? {
        source: 'hook',
        hook_bundle_bytes: 0,
        hook_v8_cache_bytes: 0,
        hook_v8_cache_hit: 0,
        hook_v8_cache_miss: 0,
        hook_compiled: 0,
        spawn_fast_path: 0,
        spawn_worker: 0,
        spawn_ingest_stream: 0,
        spawn_reap_trash: 0,
        spawn_relink_bins: 0,
        spawn_rollback_publication: 0,
      }
    : null;

  let source;
  try {
    source = fs.readFileSync(file, 'utf8');
  } catch {
    return;
  }
  if (hookCounters) {
    hookCounters.hook_bundle_bytes = Buffer.byteLength(source, 'utf8');
    process.once('exit', () => {
      try {
        process.stderr.write(`[npm-reflink] counters ${JSON.stringify(hookCounters)}\n`);
      } catch {
      }
    });
  }

  let cacheFile = null;
  try {
    const hasOnlyThisHook =
      process.execArgv.length === 0 &&
      /^\s*--require[\s=]("[^"]*"|[^\s"]+)\s*$/.test(process.env.NODE_OPTIONS || '');
    let tag = 0;
    if (hasOnlyThisHook) {
      for (let i = 0; i < process.execPath.length; i++) {
        tag = (Math.imul(tag, 31) + process.execPath.charCodeAt(i)) | 0;
      }
    } else {
      tag = require('node:v8').cachedDataVersionTag();
    }
    if (Number.isInteger(tag)) {
      const hex = (tag >>> 0).toString(16).padStart(8, '0');
      cacheFile = `${file}.${process.version}-${process.platform}-${process.arch}-${hex}.v8cache`;
    }
  } catch {
  }
  let cachedData;
  if (cacheFile !== null) {
    try {
      cachedData = fs.readFileSync(cacheFile);
    } catch {
    }
  }

  let script = null;
  let compiled = null;
  try {
    const vm = require('node:vm');
    script = new vm.Script(
      `(function (exports, require, module, __filename, __dirname) { ${source}\n})`,
      { filename: file, cachedData },
    );
    compiled = script.runInThisContext();
  } catch {
    compiled = null;
  }
  if (typeof compiled !== 'function') {
    if (hookCounters) {
      hookCounters.hook_compiled = 1;
      hookCounters.hook_v8_cache_miss = 1;
    }
    module.exports = require(file);
    return;
  }

  if (hookCounters) {
    hookCounters.hook_compiled = 1;
    if (cachedData !== undefined) {
      hookCounters.hook_v8_cache_bytes = cachedData.length;
    }
    if (cachedData !== undefined && script && !script.cachedDataRejected) {
      hookCounters.hook_v8_cache_hit = 1;
    } else {
      hookCounters.hook_v8_cache_miss = 1;
    }
  }

  const Module = require('node:module');
  const main = new Module(file, module);
  main.filename = file;
  main.paths = Module._nodeModulePaths(__dirname);
  if (hookCounters) {
    main.npmReflinkCounters = hookCounters;
  }
  require.cache[file] = main;
  if (cacheFile !== null && (cachedData === undefined || script.cachedDataRejected)) {
    process.once('exit', () => {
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
        }
      }
    });
  }
  compiled.call(main.exports, main.exports, Module.createRequire(file), main, file, __dirname);
  main.loaded = true;
  module.exports = main.exports;
})();
