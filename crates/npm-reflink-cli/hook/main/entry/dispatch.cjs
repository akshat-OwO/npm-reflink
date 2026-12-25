const INTERRUPTED_BESIDE_TREE = 'node_modules.npm-reflink-';

function hasInterruptedInstall(fs, cwd) {
  try {
    return fs.readdirSync(cwd).some((name) => name.startsWith(INTERRUPTED_BESIDE_TREE));
  } catch {
    return true;
  }
}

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
    confirmedByNpm,
    savedAnswer,
    cwd,
    postResolveRun,
    reportReasons,
    parsed,
    npmDir,
  } = h;
  const Module = require('node:module');
  const origLoad = Module._load;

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
          fallBackToNpm(outcome.fallback, outcome.postResolve, outcome.rulesOutLinked);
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
  const isOwnBinary = isBinaryOfThisHook(fs, bin);
  const packages = isOwnBinary ? packagesToAdd(parsed, npmDir) : [];
  if (packages.length > 0) {
    const reason = `positional package arguments are not eligible: ${JSON.stringify(packages)}`;
    printStatusWithoutRun(`fallback reason=${JSON.stringify(reason)}`);
    fallBackToNpm(`status=fallback reason=${reason}`);
    return;
  }
  const mayAskFirst = isOwnBinary && parsed.command === 'ci' && !hasInterruptedInstall(fs, cwd);
  const answerForCi = mayAskFirst ? savedAnswer(true) : null;
  if (answerForCi) {
    const { rulesOutLinked } = answerForCi;
    const first = { postResolve: true, installsIfConfirmed: true, rulesOutLinked };
    deferToMain(() => confirmedByNpm(first, answerForCi));
    return;
  }
  const first = runFastPath(prefetchArgs);
  if (first.spawnError) {
    debugLog(`fallback: ${first.spawnError}`);
    if (ui) {
      ui.close();
    }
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
  const answer = mayUseNpmAnswer(result) ? savedAnswer(result.installsIfConfirmed) : null;
  if (answer) {
    deferToMain(() => confirmedByNpm(result, answer));
    return;
  }
  if (result.status !== 'done' && result.status !== 'noop') {
    fallBackToNpm(
      `status=${result.status} reason=${result.reason || 'unknown'}`,
      postResolveRun(result),
      result.rulesOutLinked === true,
    );
    reportReasons(result);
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
