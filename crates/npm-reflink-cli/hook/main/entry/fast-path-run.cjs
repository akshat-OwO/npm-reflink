function attachFastPathRun(h) {
  const {
    fpArgs,
    ui,
    spawn,
    spawnSync,
    bin,
    debug,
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

  const fastPathRun = (extraArgs) => {
    const args = fpArgs.slice();
    const sep = args.indexOf('--');
    const display = ui ? ui.handOff() : [];
    args.splice(sep === -1 ? args.length : sep, 0, ...extraArgs, ...display);
    return { args, displayFds: display.length > 0 ? [2] : [], spawnedAt: Date.now() };
  };

  const logRun = (spawnedAt, answer) => {
    if (debug) {
      const status =
        answer.result && typeof answer.result.status === 'string'
          ? answer.result.status
          : 'error';
      debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
    }
    return answer;
  };

  const runFastPath = (extraArgs, input) => {
    const { args, displayFds, spawnedAt } = fastPathRun(extraArgs);
    const res = spawnSync(bin, args, {
      encoding: 'utf8',
      input: input === undefined ? undefined : input,
      stdio: [
        input === undefined ? 'ignore' : 'pipe',
        'pipe',
        debug ? 'inherit' : 'pipe',
        ...displayFds,
      ],
      timeout,
      maxBuffer: 64 * 1024 * 1024,
      windowsHide: true,
    });
    return logRun(spawnedAt, readAnswer(res));
  };

  const startFastPath = (extraArgs) => {
    const { args, displayFds, spawnedAt } = fastPathRun(extraArgs);
    return new Promise((resolve) => {
      const settle = (res) => resolve(logRun(spawnedAt, readAnswer(res)));
      const child = spawn(bin, args, {
        stdio: ['ignore', 'pipe', debug ? 'inherit' : 'ignore', ...displayFds],
        timeout,
        windowsHide: true,
      });
      let stdout = '';
      child.stdout.setEncoding('utf8');
      child.stdout.on('data', (chunk) => {
        stdout += chunk;
      });
      child.on('error', (error) => settle({ error }));
      child.on('close', (status, signal) => settle({ status, signal, stdout }));
    });
  };

  const readAnswer = (res) => {
    if (res.error && res.error.code === 'ENOBUFS') {
      return { error: 'fast-path answer too large (ENOBUFS)' };
    }
    if (res.error) {
      return { spawnError: `spawn error (${res.error.code || res.error.message})` };
    }
    if (res.signal) {
      return { error: `terminated by signal ${res.signal}` };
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
    const args = fpArgs.filter((arg) => arg !== '--fallback-on-root-scripts');
    const sep = args.indexOf('--');
    args.splice(sep === -1 ? args.length : sep, 0, '--resolved-lockfile-stdin');
    return { args, timeout, cwd, ifUnchanged: answer.ifUnchanged };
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
    startFastPath,
    fallBackToNpm,
    postResolveRun,
  });
}
