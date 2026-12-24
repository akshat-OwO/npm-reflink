function dispatchFastPath(h) {
  const {
    fallBackToNpm,
    fs,
    path,
    bin,
    runFastPath,
    prefetchArgs,
    ui,
    gitFastPath,
    prefetchFastPath,
    postResolveRun,
    reportReasons,
    startFastPath,
    npmDir,
  } = h;
  const Module = require('node:module');
  const origLoad = Module._load;

  const handOver = (result) => {
    rememberHandOver(h, result.decidedByProject === true);
    fallBackToNpm(
      `status=${result.status} reason=${result.reason || 'unknown'}`,
      postResolveRun(result),
      result.rulesOutLinked === true,
    );
    reportReasons(result);
  };

  const runWithoutHook = (why) => {
    debugLog(`fallback: ${why}`);
    if (ui) {
      ui.close();
    }
  };

  const deferToMain = (task) => {
    let deferred = false;
    Module._load = function npmReflinkDeferredMain(request, parent, isMain) {
      if (!isMain || deferred) {
        return origLoad.apply(this, arguments);
      }
      deferred = true;
      Module._load = origLoad;
      const self = this;
      const args = arguments;
      const runNpm = () => origLoad.apply(self, args);
      task()
        .catch((err) => ({ fallback: `fast-path failed (${err && err.message})` }))
        .then((outcome) => {
          if (outcome.result) {
            startFinish(
              h,
              outcome.result,
              runNpm,
              outcome.warnings,
              outcome.npmConfig,
              outcome.downloaded || 0,
              outcome.prepared || 0,
            );
            return;
          }
          if (outcome.handOver) {
            handOver(outcome.handOver);
          } else if (outcome.withoutHook) {
            runWithoutHook(outcome.withoutHook);
          } else {
            fallBackToNpm(outcome.fallback);
          }
          runNpm();
        });
      return {};
    };
  };

  let retired = 0;
  try {
    retired = retireTreesAside(fs, path, bin);
  } catch (err) {
    debugLog(`could not retire node_modules left aside (${err && err.message})`);
  }
  if (retired > 0) {
    debugLog(`retired ${retired} node_modules an interrupted install left aside`);
  }
  if (expectsHandOver(h)) {
    debugLog("npm took over last time; loading npm's pacote while the binary answers");
    deferToMain(async () => {
      const answering = startFastPath(prefetchArgs);
      preloadPacote(fs, path, npmDir);
      const { result, error, spawnError } = await answering;
      if (spawnError) {
        return { withoutHook: spawnError };
      }
      if (error) {
        return { fallback: error };
      }
      const goOn = {
        done: () => ({ result }),
        noop: () => ({ result }),
        git: () => gitFastPath(result),
        prefetch: () => prefetchFastPath(result),
      }[result.status];
      if (!goOn) {
        return { handOver: result };
      }
      rememberHandOver(h, false);
      return goOn();
    });
    return;
  }
  const first = runFastPath(prefetchArgs);
  if (first.spawnError) {
    runWithoutHook(first.spawnError);
    return;
  }
  if (first.error) {
    fallBackToNpm(first.error);
    return;
  }
  const result = first.result;
  if (result.status === 'git') {
    deferToMain(() => gitFastPath(result));
    return;
  }
  if (result.status === 'prefetch') {
    deferToMain(() => prefetchFastPath(result));
    return;
  }
  if (result.status !== 'done' && result.status !== 'noop') {
    handOver(result);
    return;
  }

  let intercepted = false;
  Module._load = function npmReflinkInterceptMain(request, parent, isMain) {
    if (isMain && !intercepted) {
      intercepted = true;
      Module._load = origLoad;
      const self = this;
      const args = arguments;
      let main = {};
      startFinish(h, result, () => {
        main = origLoad.apply(self, args);
      });
      return main;
    }
    return origLoad.apply(this, arguments);
  };
}
