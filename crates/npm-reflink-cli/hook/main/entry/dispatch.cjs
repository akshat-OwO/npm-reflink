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
    runNatively,
    rejectedByNode,
    ui,
    savedAnswer,
    cwd,
    postResolveRun,
    reportReasons,
    parsed,
    npmDir,
    nativeFetchMs,
  } = h;
  const Module = require('node:module');
  const origLoad = Module._load;

  const leaveToNpm = ({ fallback, postResolve, rulesOutLinked, reasonsOf }) => {
    fallBackToNpm(fallback, postResolve, rulesOutLinked);
    if (reasonsOf) {
      reportReasons(reasonsOf);
    }
  };

  const finishWith = (outcome, runNpm) => {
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
    if (outcome.fallback) {
      leaveToNpm(outcome);
    }
    runNpm();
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
        .then((outcome) => finishWith(outcome, runNpm));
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
  const answerForCi = isOwnBinary && parsed.command === 'ci' ? savedAnswer(true) : null;
  if (answerForCi && !hasInterruptedInstall(fs, cwd)) {
    const { rulesOutLinked } = answerForCi;
    const first = { postResolve: true, installsIfConfirmed: true, rulesOutLinked };
    deferToMain(() => withDownloads(h).confirmedByNpm(first, answerForCi));
    return;
  }
  const afterRun = (first) => {
    if (first.spawnError) {
      debugLog(`fallback: ${first.spawnError}`);
      if (ui) {
        ui.close();
      }
      return { outcome: {} };
    }
    if (first.error) {
      return { outcome: { fallback: first.error } };
    }
    const result = first.result;
    if (result.status === 'git') {
      return { task: () => withDownloads(h).gitFastPath(result) };
    }
    if (result.status === 'prefetch') {
      return { task: () => fetchTheRest(result) };
    }
    if (result.status === 'fallback' && Array.isArray(result.prefetch)) {
      for (const req of result.prefetch) {
        fastPathFailed.add(req.integrity);
      }
    }
    const answer = mayUseNpmAnswer(result) ? savedAnswer(result.installsIfConfirmed) : null;
    if (answer) {
      return { task: () => withDownloads(h).confirmedByNpm(result, answer) };
    }
    if (result.status !== 'done' && result.status !== 'noop') {
      const outcome = {
        fallback: `status=${result.status} reason=${result.reason || 'unknown'}`,
        postResolve: postResolveRun(result),
        rulesOutLinked: result.rulesOutLinked === true,
        reasonsOf: result,
      };
      return { outcome };
    }
    return { outcome: { result, warnings: [], downloaded: result.downloaded || 0 } };
  };

  const fetchTheRest = async (result) => {
    const rejection = result.untrusted ? await rejectedByNode(result.untrusted) : null;
    if (!rejection) {
      return withDownloads(h).prefetchFastPath(result);
    }
    for (const req of result.prefetch) {
      fastPathFailed.add(req.integrity);
    }
    return { fallback: `prefetch failed (${rejection})` };
  };

  const offer = nativeFetchMs > 0 ? ['--offer-native-fetch'] : [];
  const first = runFastPath([...prefetchArgs, ...offer]);
  if (first.result && first.result.fetchesNatively) {
    const running = runNatively();
    running.catch(() => {});
    deferToMain(async () => {
      const { task, outcome } = afterRun(await running);
      return task ? task() : outcome;
    });
    return;
  }
  const { task, outcome } = afterRun(first);
  if (task) {
    deferToMain(task);
    return;
  }
  if (!outcome.result) {
    if (outcome.fallback) {
      leaveToNpm(outcome);
    }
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
      const runNpm = () => {
        main = origLoad.apply(self, args);
      };
      finishWith(outcome, runNpm);
      return main;
    }
    return origLoad.apply(this, arguments);
  };
}
