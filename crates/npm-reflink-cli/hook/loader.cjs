// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__
'use strict';

const MAIN_MODULE = '__NPM_REFLINK_MAIN__';
const LATER_PART = '\nfunction npmReflinkLaterPart(';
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

  let main = null;
  const compile = (code, cache, options) => {
    let cachedData;
    if (cache !== null) {
      try {
        cachedData = fs.readFileSync(cache);
      } catch {
      }
    }
    const vm = require('node:vm');
    const script = new vm.Script(`(${code}\n)`, { filename: file, cachedData, ...options });
    if (cache !== null && (cachedData === undefined || script.cachedDataRejected)) {
      process.once('exit', () => {
        if (main === null || main.npmReflinkServed !== true) {
          return;
        }
        const tmp = `${cache}.tmp-${process.pid}-${Math.random().toString(36).slice(2)}`;
        try {
          fs.writeFileSync(tmp, script.createCachedData());
          fs.renameSync(tmp, cache);
        } catch {
          try {
            fs.unlinkSync(tmp);
          } catch {
          }
        }
      });
    }
    return script.runInThisContext();
  };

  const laterAt = source.indexOf(LATER_PART);
  const first = laterAt === -1 ? source : source.slice(0, laterAt);
  let compiled = null;
  try {
    compiled = compile(
      `function (exports, require, module, __filename, __dirname) { ${first}\n}`,
      cacheFile,
    );
  } catch {
  }
  if (typeof compiled !== 'function') {
    module.exports = require(file);
    return;
  }

  const Module = require('node:module');
  main = new Module(file, module);
  main.filename = file;
  main.paths = Module._nodeModulePaths(__dirname);
  require.cache[file] = main;
  if (laterAt !== -1) {
    const cache = cacheFile && cacheFile.replace(`${file}.`, `${file}.later-`);
    main.npmReflinkCompileLater = (line) =>
      compile(source.slice(laterAt + 1), cache, { lineOffset: line - 1 });
  }
  compiled.call(main.exports, main.exports, Module.createRequire(file), main, file, __dirname);
  main.loaded = true;
  module.exports = main.exports;
})();
