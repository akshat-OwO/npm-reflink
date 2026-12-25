let loadedLaterPart;

function laterPart() {
  if (loadedLaterPart === undefined) {
    loadedLaterPart = null;
    const { line, shared } = laterPartInputs();
    const compile = module.npmReflinkCompileLater;
    const define = compile ? compile(line) : npmReflinkLaterPart;
    loadedLaterPart = define(require, module, shared);
  }
  return loadedLaterPart;
}

function canLoadLaterPart() {
  try {
    return laterPart() !== null;
  } catch (err) {
    debugLog(`npm runs unchanged: the rest of the hook can't be loaded (${err && err.message})`);
    return false;
  }
}
