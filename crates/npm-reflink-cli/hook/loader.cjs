// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

const MAIN_MODULE = '__NPM_REFLINK_MAIN__';
const LATER_PART = '\n\nfunction npmReflinkLaterPart(';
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

  let source;
  try {
    source = fs.readFileSync(file, 'utf8');
  } catch {
    return;
  }

  const laterAt = source.indexOf(LATER_PART);
  const first = laterAt === -1 ? source : source.slice(0, laterAt);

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
      `(function (exports, require, module, __filename, __dirname) { ${first}\n})`,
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
  const saveCode = (code, to) => {
    if (main.npmReflinkServed !== true) {
      return;
    }
    const tmp = `${to}.tmp-${process.pid}-${Math.random().toString(36).slice(2)}`;
    try {
      fs.writeFileSync(tmp, code.createCachedData());
      fs.renameSync(tmp, to);
    } catch {
      try {
        fs.unlinkSync(tmp);
      } catch {
      }
    }
  };
  if (cacheFile !== null && (cachedData === undefined || script.cachedDataRejected)) {
    process.once('exit', () => saveCode(script, cacheFile));
  }
  if (laterAt !== -1) {
    main.npmReflinkSaveCode = saveCode;
    main.npmReflinkLater = {
      file,
      source,
      at: laterAt + 2,
      cacheFile: cacheFile && cacheFile.replace(`${file}.`, `${file}.later-`),
    };
  }
  compiled.call(main.exports, main.exports, Module.createRequire(file), main, file, __dirname);
  main.loaded = true;
  module.exports = main.exports;
})();
