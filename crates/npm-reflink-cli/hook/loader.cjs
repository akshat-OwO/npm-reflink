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
  'r',
  'rm',
];

function handlesCommand(arg) {
  return (
    HANDLED_COMMANDS.includes(arg) ||
    (arg.length >= 2 && ('uninstall'.startsWith(arg) || 'unlink'.startsWith(arg))) ||
    (arg.length >= 3 && 'remove'.startsWith(arg))
  );
}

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

  if (!process.argv.slice(2).some(handlesCommand)) {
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

  const compile = (code, caches, options) => {
    let cachedData;
    let readFrom = null;
    for (const cache of caches) {
      try {
        cachedData = fs.readFileSync(cache);
        readFrom = cache;
        break;
      } catch {
      }
    }
    const vm = require('node:vm');
    const script = new vm.Script(`(${code}\n)`, { filename: file, cachedData, ...options });
    const isNew = cachedData === undefined || script.cachedDataRejected;
    const isFinal = !isNew && readFrom === caches[0];
    const rejectedData = isNew && readFrom === caches[0] ? cachedData : null;
    const save = (cache) => {
      if (!cache || (!isNew && cache === readFrom)) {
        return false;
      }
      const tmp = `${cache}.tmp-${process.pid}-${Math.random().toString(36).slice(2)}`;
      try {
        fs.writeFileSync(tmp, script.createCachedData());
        fs.renameSync(tmp, cache);
        return true;
      } catch {
        try {
          fs.unlinkSync(tmp);
        } catch {
        }
        return false;
      }
    };
    const cachedBytes = cachedData ? cachedData.length : 0;
    return {
      value: script.runInThisContext(),
      save,
      isNew,
      isFinal,
      readFrom,
      rejectedData,
      cachedBytes,
    };
  };

  const partialCache = cacheFile && cacheFile.replace(`${file}.`, `${file}.partial-`);
  const laterAt = source.indexOf(LATER_PART);
  const first = laterAt === -1 ? source : source.slice(0, laterAt);
  let part = null;
  try {
    part = compile(
      `function (exports, require, module, __filename, __dirname) { ${first}\n}`,
      cacheFile ? [cacheFile, partialCache] : [],
    );
  } catch {
  }
  if (part === null || typeof part.value !== 'function') {
    module.exports = require(file);
    return;
  }

  const Module = require('node:module');
  const main = new Module(file, module);
  main.filename = file;
  main.paths = Module._nodeModulePaths(__dirname);
  if (process.env.NPM_REFLINK_COUNTERS === '1') {
    main.npmReflinkLoad = [
      Buffer.byteLength(source, 'utf8'),
      part.cachedBytes,
      part.isNew ? 0 : 1,
    ];
  }
  require.cache[file] = main;
  if (!part.isFinal) {
    process.once('exit', () => {
      if (main.npmReflinkWarmCache === true) {
        if (part.save(cacheFile) && part.readFrom === partialCache) {
          try {
            fs.unlinkSync(partialCache);
          } catch {
          }
        }
      } else if (main.npmReflinkServed === true) {
        if (part.save(partialCache) && part.rejectedData !== null) {
          try {
            if (fs.readFileSync(cacheFile).equals(part.rejectedData)) {
              fs.unlinkSync(cacheFile);
            }
          } catch {
          }
        }
      }
    });
  }
  if (laterAt !== -1) {
    const [used, unused] = ['later-used', 'later'].map(
      (name) => cacheFile && cacheFile.replace(`${file}.`, `${file}.${name}-`),
    );
    main.npmReflinkLater = {
      isFirstStart: part.isNew,
      caches: { used, unused },
      compile: (line) =>
        compile(source.slice(laterAt + 1), cacheFile ? [used, unused] : [], {
          lineOffset: line - 1,
        }),
    };
  }
  part.value.call(main.exports, main.exports, Module.createRequire(file), main, file, __dirname);
  main.loaded = true;
  module.exports = main.exports;
})();
