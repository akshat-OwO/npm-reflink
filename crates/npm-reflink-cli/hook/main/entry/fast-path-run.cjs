const CONFIRMED_BY_NPM = '--confirmed-by-npm';

function printStatusWithoutRun(status) {
  if (isDebugEnabled()) {
    process.stderr.write(`[npm-reflink] fast-path status=${status} without a run\n`);
  }
}

function attachFastPathRun(h) {
  const {
    fpArgs,
    ui,
    spawnSync,
    bin,
    debug,
    counters,
    timeout,
    installWithNpm,
    cwd,
    npmDir,
    parsed,
  } = h;
  const parseAnswer = (text) => {
    let parsedResult;
    try {
      parsedResult = JSON.parse(text.trim());
    } catch (err) {
      return { error: `invalid JSON (${err && err.message})` };
    }
    if (!parsedResult || typeof parsedResult !== 'object') {
      return { error: 'non-object JSON response' };
    }
    noteStoreRepairs(parsedResult);
    return { result: parsedResult };
  };

  const runFastPath = (extraArgs, input, extraMs = 0) => {
    const args = fpArgs.slice();
    const sep = args.indexOf('--');
    const display = ui ? ui.handOff() : [];
    args.splice(sep === -1 ? args.length : sep, 0, ...extraArgs, ...display);
    const spawnedAt = Date.now();
    incHookCounter('spawn_fast_path');
    const res = spawnSync(bin, args, {
      encoding: 'utf8',
      input: input === undefined ? undefined : input,
      stdio: [
        input === undefined ? 'ignore' : 'pipe',
        'pipe',
        debug || counters ? 'inherit' : 'pipe',
        ...(display.length > 0 ? [2] : []),
      ],
      timeout: timeout + extraMs,
      maxBuffer: 64 * 1024 * 1024,
      windowsHide: true,
    });
    const answer = readAnswer(res);
    if (debug) {
      const status =
        answer.result && typeof answer.result.status === 'string'
          ? answer.result.status
          : 'error';
      debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
    }
    return answer;
  };

  const readAnswer = (res) => {
    if (res.error && res.error.code === 'ENOBUFS') {
      return { error: 'fast-path answer too large (ENOBUFS)' };
    }
    if (res.error) {
      return { spawnError: `spawn error (${res.error.code || res.error.message})` };
    }
    if (res.signal) {
      return { error: `terminated by signal ${res.signal}`, signal: res.signal };
    }
    if (res.status !== 0) {
      return { error: `fast-path exited with status ${res.status}` };
    }
    const answer = parseAnswer(res.stdout || '');
    showAnswerProgress(answer.result);
    return answer;
  };

  const showAnswerProgress = (answer) => {
    if (!ui || !answer || typeof answer !== 'object') {
      return;
    }
    ui.adopt(answer.progressReport);
    ui.configure({
      show: answer.progress !== false && !answer.silent,
      color: answer.color !== false,
    });
  };

  const probedSources = new Map();
  const fallBackToNpm = (reason, postResolve = null, rulesOutLinked = false) => {
    debugLog(`fallback: ${reason}`);
    if (debug) {
      debugLog(`timeline fallback=${Date.now()}`);
    }
    installWithNpm(fallbackNote(reason), probedSources, postResolve, rulesOutLinked);
  };

  const postResolveRun = (answer) => {
    if (!answer.postResolve || process.env.NPM_REFLINK_POST_RESOLVE === '0') {
      if (answer.postResolve) {
        debugLog('post-resolve fast-path: off (NPM_REFLINK_POST_RESOLVE=0)');
      }
      return null;
    }
    const notAfterResolving = ['--fallback-on-root-scripts', CONFIRMED_BY_NPM];
    const args = fpArgs.filter((arg) => !notAfterResolving.includes(arg));
    const sep = args.indexOf('--');
    args.splice(sep === -1 ? args.length : sep, 0, '--resolved-lockfile-stdin');
    const { ifUnchanged, installsIfConfirmed = false, rulesOutLinked = false } = answer;
    return { args, timeout, cwd, ifUnchanged, installsIfConfirmed, rulesOutLinked };
  };

  const reportReasons = (res) => {
    const count = typeof res.reasonCount === 'number' ? res.reasonCount : 0;
    if (count > 1 && Array.isArray(res.reasons)) {
      const planCmd = [
        'npm-reflink',
        'plan',
        '--all-reasons',
        '--json',
        '--node',
        process.execPath,
        '--npm-dir',
        npmDir,
        '--',
        parsed.command,
      ]
        .concat(parsed.rest)
        .map(shellQuote)
        .join(' ');
      debugLog(`fallback: ${count} reasons in all (\`${planCmd}\` lists every lockfile path):`);
      for (const line of res.reasons) {
        debugLog(`fallback:   - ${line}`);
      }
    }
  };
  Object.assign(h, {
    parseAnswer,
    showAnswerProgress,
    probedSources,
    reportReasons,
    runFastPath,
    fallBackToNpm,
    postResolveRun,
  });
}
