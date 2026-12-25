function attachConfirmation(h) {
  const { fs, path, cwd, npmDir, npmVersion, parsed, postResolveRun } = h;
  const { fpArgs, prefetchArgs, runFastPath, gitFastPath, prefetchFastPath } = h;
  const { prefetchWorker } = h;

  const installConfirmed = async (npmConfig, leaveToNpm) => {
    const separator = fpArgs.indexOf('--');
    fpArgs.splice(separator === -1 ? fpArgs.length : separator, 0, CONFIRMED_BY_NPM);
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
      : leaveToNpm(`status=${result.status} reason=${result.reason || 'unknown'}`);
  };

  const areCopied = async (commits) => {
    const ctx = await loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command });
    const probesHosted = { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack };
    const worker = prefetchWorker(ctx);
    return hasPreparedCopies({ ...ctx, probesHosted }, npmVersion, worker, commits);
  };

  const forgetAnswer = (first) =>
    fs.rmSync(npmAnswerFile(path, cwd, first.installsIfConfirmed), { force: true });

  const confirmedByNpm = async (first, answer) => {
    const leaveToNpm = (why) => ({
      fallback: `npm resolves again: ${why}`,
      postResolve: postResolveRun(first),
      rulesOutLinked: first.rulesOutLinked === true,
    });
    const startedAt = Date.now();
    try {
      if (!sameDigests(answer.files, digestFiles(fs, path, cwd, Object.keys(answer.files)))) {
        forgetAnswer(first);
        return leaveToNpm('the project changed');
      }
      findNpmModulesFaster(npmDir);
      loadRareModulesWhenUsed(npmDir);
      const npmConfig = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
      const { config } = npmConfig.captured;
      if (npmAnswerInputs({ config, npmDir, npmVersion }) !== answer.inputs) {
        return leaveToNpm('its config changed');
      }
      const configuredAt = Date.now();
      installPackumentIndexHook(fs, path, npmDir);
      installResolutionWrappers(path, npmDir);
      const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
      const npm = { pacote: load('pacote'), npa: load('npm-package-arg') };
      const loadedAt = Date.now();
      if (!(await npmStillAnswersTheSame(npm, npmConfig.flat, answer.questions))) {
        forgetAnswer(first);
        return leaveToNpm('a package it asked for changed');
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
      touchNpmAnswer(fs, path, cwd, first.installsIfConfirmed);
      if (first.installsIfConfirmed) {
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
