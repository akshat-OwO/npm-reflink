function attachConfirmation(h) {
  const { fs, path, cwd, npmDir, npmVersion, parsed, postResolveRun } = h;
  const confirmedByNpm = async (first, answer) => {
    const leaveToNpm = (why) => ({
      fallback: `npm resolves again: ${why}`,
      postResolve: postResolveRun(first),
      rulesOutLinked: first.rulesOutLinked === true,
    });
    const startedAt = Date.now();
    findNpmModulesFaster(npmDir);
    loadRareModulesWhenUsed(npmDir);
    try {
      const npmConfig = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
      const { config } = npmConfig.captured;
      if (npmAnswerInputs({ config, npmDir, npmVersion }) !== answer.inputs) {
        return leaveToNpm('its config changed');
      }
      if (!sameDigests(answer.files, digestFiles(fs, path, cwd, Object.keys(answer.files)))) {
        return leaveToNpm('the project changed');
      }
      const configuredAt = Date.now();
      installPackumentIndexHook(fs, path, npmDir);
      installResolutionWrappers(path, npmDir);
      const pacote = require(require.resolve('pacote', { paths: [npmDir] }));
      const loadedAt = Date.now();
      if (!(await npmStillAnswersTheSame(pacote, npmConfig.flat, answer.questions))) {
        return leaveToNpm('a package it asked for changed');
      }
      debugLog(
        `npm answer: confirmed in ${Date.now() - startedAt}ms (config ${configuredAt - startedAt},` +
          ` pacote ${loadedAt - configuredAt}, ${answer.questions.length} questions` +
          ` ${Date.now() - loadedAt})`,
      );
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
