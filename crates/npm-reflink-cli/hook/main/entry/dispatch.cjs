const INTERRUPTED_BESIDE_TREE = 'node_modules.npm-reflink-';
const INTERRUPTED_IN_TREE = '.npm-reflink-';
const MTIME_JITTER_MS = 10;
const LOCKFILES = ['package-lock.json', 'npm-shrinkwrap.json'];

function hasInterruptedInside(fs, path, dir, changedAfter) {
  let entries;
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return true;
  }
  for (const entry of entries) {
    if (entry.name.startsWith(INTERRUPTED_IN_TREE)) {
      return true;
    }
    if (!entry.isDirectory()) {
      continue;
    }
    if (entry.name === '.bin' || entry.name === '.store' || entry.name.startsWith('@')) {
      const child = path.join(dir, entry.name);
      if (changedAfter === null) {
        if (hasInterruptedInside(fs, path, child, null)) {
          return true;
        }
      } else {
        try {
          if (
            fs.lstatSync(child).mtimeMs > changedAfter &&
            hasInterruptedInside(fs, path, child, changedAfter)
          ) {
            return true;
          }
        } catch {
        }
      }
    } else if (changedAfter === null && !entry.name.startsWith('.')) {
      const nested = path.join(dir, entry.name, 'node_modules');
      try {
        if (fs.lstatSync(nested).isDirectory() && hasInterruptedInside(fs, path, nested, null)) {
          return true;
        }
      } catch {
      }
    }
  }
  return false;
}

function hasInterruptedInstall(fs, path, cwd) {
  try {
    if (fs.readdirSync(cwd).some((name) => name.startsWith(INTERRUPTED_BESIDE_TREE))) {
      return true;
    }
  } catch {
    return true;
  }
  const tree = path.join(cwd, 'node_modules');
  let treeStat;
  try {
    treeStat = fs.lstatSync(tree);
  } catch (err) {
    return Boolean(err && err.code !== 'ENOENT');
  }
  if (!treeStat.isDirectory()) {
    return false;
  }
  let lockStat = null;
  try {
    lockStat = fs.lstatSync(path.join(tree, '.package-lock.json'));
  } catch (err) {
    if (err && err.code !== 'ENOENT') {
      return true;
    }
  }
  if (lockStat && treeStat.mtimeMs <= lockStat.mtimeMs + MTIME_JITTER_MS) {
    return false;
  }
  return hasInterruptedInside(fs, path, tree, lockStat ? lockStat.mtimeMs + MTIME_JITTER_MS : null);
}

function hasLockfile(fs, path, cwd) {
  return LOCKFILES.some((name) => fs.existsSync(path.join(cwd, name)));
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
    ui,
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
      new Promise((resolve) => resolve(task()))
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
  if (packages.length > 0 && !hasInterruptedInstall(fs, path, cwd)) {
    const reason = `positional package arguments are not eligible: ${JSON.stringify(packages)}`;
    printStatusWithoutRun(`fallback reason=${JSON.stringify(reason)}`);
    fallBackToNpm(`status=fallback reason=${reason}`);
    return;
  }
  const answerForCi = isOwnBinary && parsed.command === 'ci' ? savedNpmAnswer(h, true) : null;
  if (answerForCi && !hasInterruptedInstall(fs, path, cwd)) {
    const { rulesOutLinked } = answerForCi;
    const first = { postResolve: true, installsIfConfirmed: true, rulesOutLinked };
    deferToMain(() => laterPart().withDownloads(h).confirmedByNpm(first, answerForCi));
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
      return { task: () => laterPart().withDownloads(h).gitFastPath(result) };
    }
    if (result.status === 'prefetch') {
      return { task: () => fetchTheRest(result) };
    }
    if (result.status === 'fallback' && Array.isArray(result.prefetch)) {
      for (const req of result.prefetch) {
        fastPathFailed.add(req.integrity);
      }
    }
    const answer = mayUseNpmAnswer(result) ? savedNpmAnswer(h, result.installsIfConfirmed) : null;
    if (answer) {
      return { task: () => laterPart().withDownloads(h).confirmedByNpm(result, answer) };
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
    const { untrusted } = result;
    const rejection = untrusted ? await laterPart().rejectedByNode(h, untrusted) : null;
    if (!rejection) {
      return laterPart().withDownloads(h).prefetchFastPath(result);
    }
    for (const req of result.prefetch) {
      fastPathFailed.add(req.integrity);
    }
    return { fallback: `prefetch failed (${rejection})` };
  };

  const offer = nativeFetchMs > 0 ? ['--offer-native-fetch'] : [];
  const usesWait = nativeFetchMs > 0 && isFirstStartOfHook() && hasLockfile(fs, path, cwd);
  const first = usesWait ? null : runFastPath([...prefetchArgs, ...offer]);
  if (usesWait || (first.result && first.result.fetchesNatively)) {
    const running = runNatively();
    running.catch(() => {});
    prepareLaterPartWhileWaiting();
    deferToMain(async () => {
      const answer = await running;
      if (answer.result && answer.result.status === 'fallback' && answer.result.untrusted) {
        await laterPart().rejectedByNode(h, answer.result.untrusted);
      }
      const { task, outcome } = afterRun(answer);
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
