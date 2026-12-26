function attachSavedAnswer(h) {
  const { fs, path, cwd } = h;
  const forgetAnswer = (isCi) => fs.rmSync(npmAnswerFile(path, cwd, isCi), { force: true });

  const savedAnswer = (isCi) => {
    if (process.env.NPM_REFLINK_POST_RESOLVE === '0') {
      return null;
    }
    const answer = readNpmAnswer(fs, path, cwd, isCi);
    if (!answer) {
      return null;
    }
    const { files } = answer;
    try {
      if (sameDigests(files, digestFiles(fs, path, cwd, Object.keys(files)))) {
        return answer;
      }
      debugLog('npm resolves again: the project changed');
      forgetAnswer(isCi);
    } catch (err) {
      debugLog(`npm resolves again: ${err && (err.code || err.message)}`);
    }
    return null;
  };
  Object.assign(h, { savedAnswer, forgetAnswer });
}

function attachConfirmation(h) {
  const { fs, path, cwd, npmDir, npmVersion, parsed, postResolveRun } = h;
  const { fpArgs, prefetchArgs, runFastPath, gitFastPath, prefetchFastPath } = h;
  const { prefetchWorker, forgetAnswer } = h;

  const installLockfile = async (npmConfig, leaveToNpm) => {
    const { result, error, spawnError } = runFastPath(prefetchArgs);
    if (!result) {
      return { fallback: error || spawnError };
    }
    if (result.status === 'git') {
      return gitFastPath(result);
    }
    if (result.status === 'prefetch') {
      return prefetchFastPath(result);
    }
    return result.status === 'done' || result.status === 'noop'
      ? { result, npmConfig }
      : leaveToNpm(`status=${result.status} reason=${result.reason || 'unknown'}`, result);
  };

  const installConfirmed = (npmConfig, leaveToNpm) => {
    const separator = fpArgs.indexOf('--');
    fpArgs.splice(separator === -1 ? fpArgs.length : separator, 0, CONFIRMED_BY_NPM);
    return installLockfile(npmConfig, (why) => leaveToNpm(why));
  };

  const areCopied = async (commits) => {
    const ctx = await loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command });
    const probesHosted = { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack };
    const worker = prefetchWorker(ctx);
    return hasPreparedCopies({ ...ctx, probesHosted }, npmVersion, worker, commits);
  };

  const confirmedByNpm = async (first, answer) => {
    const isCi = first.installsIfConfirmed === true;
    const leaveToNpm = (why, run = first) => ({
      fallback: `npm resolves again: ${why}`,
      postResolve: postResolveRun(run),
      rulesOutLinked: run.rulesOutLinked === true,
    });
    const startedAt = Date.now();
    try {
      findNpmModulesFaster(npmDir);
      loadRareModulesWhenUsed(npmDir);
      const npmConfig = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
      const { config } = npmConfig.captured;
      if (npmAnswerInputs({ config, npmDir, npmVersion }) !== answer.inputs) {
        if (!isCi) {
          return leaveToNpm('its config changed');
        }
        debugLog('npm resolves again: its config changed');
        forgetAnswer(isCi);
        return await installLockfile(npmConfig, leaveToNpm);
      }
      const configuredAt = Date.now();
      installPackumentIndexHook(fs, path, npmDir);
      installResolutionWrappers(path, npmDir);
      const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
      const npm = { pacote: load('pacote'), npa: load('npm-package-arg') };
      const loadedAt = Date.now();
      if (!(await npmStillAnswersTheSame(npm, npmConfig.flat, answer.questions))) {
        forgetAnswer(isCi);
        return leaveToNpm('its answer changed or came with a message');
      }
      const commits = answer.questions.filter(({ kind }) => kind === 'commit');
      if (commits.length > 0 && !(await areCopied(commits))) {
        return leaveToNpm('this machine has no copy of a Git commit');
      }
      debugLog(
        `npm answer: confirmed in ${Date.now() - startedAt}ms` +
          ` (config ${configuredAt - startedAt}, pacote ${loadedAt - configuredAt},` +
          ` ${answer.questions.length} questions ${Date.now() - loadedAt})`,
      );
      touchNpmAnswer(fs, path, cwd, isCi);
      if (isCi) {
        return await installConfirmed(npmConfig, leaveToNpm);
      }
      if (!isAsFirstRunSaw(fs, path, cwd, first.ifUnchanged)) {
        return leaveToNpm('node_modules changed');
      }
      printForetoldStatus(first.ifUnchanged.result);
      return { result: first.ifUnchanged.result, npmConfig };
    } catch (err) {
      return leaveToNpm(err && (err.code || err.message));
    }
  };
  Object.assign(h, { confirmedByNpm });
}
