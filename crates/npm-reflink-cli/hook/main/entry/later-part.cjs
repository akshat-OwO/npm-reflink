let compiledLaterPart = null;
let loadedLaterPart;
let isLaterPartSaved = false;

function compileLaterPart() {
  if (compiledLaterPart === null) {
    compiledLaterPart = module.npmReflinkLater.compile(laterPartInputs().line);
  }
  return compiledLaterPart;
}

function laterPart() {
  if (loadedLaterPart === undefined) {
    loadedLaterPart = null;
    const define = module.npmReflinkLater ? compileLaterPart().value : npmReflinkLaterPart;
    loadedLaterPart = define(require, module, laterPartInputs().shared);
  }
  return loadedLaterPart;
}

function saveLaterPart() {
  const { used, unused } = module.npmReflinkLater.caches;
  compileLaterPart().save(loadedLaterPart ? used : unused);
  isLaterPartSaved = true;
}

function canLoadLaterPart() {
  try {
    return laterPart() !== null;
  } catch (err) {
    debugLog(`npm runs unchanged: the rest of the hook can't be loaded (${err && err.message})`);
    return false;
  }
}

function isFirstStartOfHook() {
  return Boolean(module.npmReflinkLater && module.npmReflinkLater.isFirstStart);
}

function markCleanFastPathCache() {
  if (!loadedLaterPart) {
    module.npmReflinkWarmCache = true;
  }
}

function prepareLaterPartWhileWaiting() {
  if (!isFirstStartOfHook()) {
    return;
  }
  const whileWaiting = (step) =>
    setImmediate(() => {
      try {
        step();
      } catch (err) {
        debugLog(`the rest of the hook can't be prepared (${err && err.message})`);
      }
    });
  whileWaiting(() => {
    compileLaterPart();
    whileWaiting(() => {
      if (loadedLaterPart === undefined) {
        saveLaterPart();
      }
    });
  });
}

function keepLaterPartCompiled() {
  const later = module.npmReflinkLater;
  if (!later) {
    return;
  }
  process.once('exit', () => {
    try {
      const isMissing = later.isFirstStart && !isLaterPartSaved;
      if (module.npmReflinkServed === true && (loadedLaterPart || isMissing)) {
        saveLaterPart();
      }
    } catch {
    }
  });
}
