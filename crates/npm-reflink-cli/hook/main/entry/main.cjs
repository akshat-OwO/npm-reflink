function withDownloads(h) {
  if (!h.prefetchFastPath) {
    attachFastPathSession(h);
    attachInterrupts(h);
    attachPrefetch(h);
    attachGitFastPath(h);
    attachPrefetchFastPath(h);
    attachConfirmation(h);
  }
  return h;
}

(function npmReflinkHook() {
  initHookCounters();
  try {
    const h = hookContext();
    if (!h) {
      return;
    }
    attachFastPathRun(h);
    attachNativeRun(h);
    attachSavedAnswer(h);
    dispatchFastPath(h);
  } catch (err) {
    debugLog(`caught unexpected error: ${err && err.message}`);
    const ui = installProgress();
    if (ui) {
      ui.close();
    }
  }
})();
