function finishWithNpmIfNeeded(h, f) {
  const {
    disarmInterrupt,
    runNpm,
    serveBeforeNpm,
    serveWithoutNpm,
    scriptPlan,
    finishServed,
    needsNpmApi,
    needsRootLifecycle,
    runsDependenciesScripts,
  } = f;
  const { ui, fs, path, npmDir } = h;
  const onFinishError = (err) => {
    disarmInterrupt();
    debugLog(`lifecycle script failed: ${err && err.message}`);
    const code = err && typeof err.code === 'number' && err.code > 0 ? err.code : 1;
    process.exitCode = code;
  };
  const finishWithNpm = (served) => {
    readNpmCompileCache(npmDir);
    if (ui && !preloadNpmDisplay(fs, path, npmDir)) {
      ui.close();
    }
    let api;
    try {
      api = loadNpmLifecycleApi(path, npmDir);
    } catch (err) {
      debugLog(`fallback: npm lifecycle API failed to load (${err && err.message})`);
      disarmInterrupt();
      runNpm();
      return;
    }
    finishFastPath(h, f, api, served).catch(onFinishError);
  };
  const runsScripts = scriptPlan.length > 0 || needsRootLifecycle || runsDependenciesScripts;
  const npmReason = needsNpmApi ? whyNpmRunsScripts(h, f) : null;
  if (needsNpmApi && npmReason === null) {
    if (runsScripts) {
      finishNatively(h, f, finishWithNpm).catch(onFinishError);
    } else {
      finishFastPath(h, f, null).catch(onFinishError);
    }
    return;
  }
  if (npmReason !== null) {
    debugLog(`scripts: npm runs them (${npmReason})`);
  }
  if (serveBeforeNpm) {
    serveWithoutNpm()
      .catch((err) => {
        debugLog(`build cache: serving before npm loads failed (${err && err.message})`);
        return null;
      })
      .then((served) => {
        const misses = served
          ? scriptPlan.filter((item) => !served.hits.has(item.location)).length
          : scriptPlan.length;
        if (served && misses === 0 && !f.npmWritesTiming) {
          debugLog('npm load skipped: the build cache served every script');
          finishServed(served);
          return;
        }
        debugLog(
          `npm load: ${misses} of ${scriptPlan.length} scripts still` +
            ` run${f.npmWritesTiming ? ' (timing)' : ''}`,
        );
        finishWithNpm(served);
      })
      .catch(onFinishError);
    return;
  }
  if (needsNpmApi) {
    finishWithNpm(null);
    return;
  }
  finishFastPath(h, f, null).catch(onFinishError);
}
