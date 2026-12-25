let laterPart = null;

function loadLaterPart() {
  if (laterPart === null) {
    const define = module.npmReflinkLater
      ? compileLaterPart(module.npmReflinkLater)
      : npmReflinkLaterPart;
    laterPart = define(require, module, sharedWithLaterPart());
  }
  return laterPart;
}

function compileLaterPart({ file, source, at, cacheFile }) {
  const fs = require('node:fs');
  const vm = require('node:vm');
  let cachedData;
  if (cacheFile !== null) {
    try {
      cachedData = fs.readFileSync(cacheFile);
    } catch {
    }
  }
  const script = new vm.Script(`(${source.slice(at)})`, {
    filename: file,
    lineOffset: source.slice(0, at).split('\n').length - 1,
    columnOffset: -1,
    cachedData,
  });
  if (cacheFile !== null && (cachedData === undefined || script.cachedDataRejected)) {
    process.once('exit', () => module.npmReflinkSaveCode(script, cacheFile));
  }
  return script.runInThisContext();
}
