(function npmReflinkHook() {
  initHookCounters();
  keepLaterPartCompiled();
  try {
    const h = hookContext();
    if (!h) {
      return;
    }
    attachFastPathRun(h);
    attachNativeRun(h);
    dispatchFastPath(h);
  } catch (err) {
    debugLog(`caught unexpected error: ${err && err.message}`);
    const ui = installProgress();
    if (ui) {
      ui.close();
    }
  }
})();
