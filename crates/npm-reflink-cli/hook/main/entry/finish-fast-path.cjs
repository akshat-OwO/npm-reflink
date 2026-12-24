async function finishFastPath(h, f, api, served = null) {
  const {
    parsed,
    cwd,
    spawn,
    fs,
    path,
    bin,
    npmVersion,
    spawnSync,
    ui,
    lifecycleEvents,
    npmMajor,
  } = h;
  const {
    engineWarnings,
    gitWarnings,
    packWarnings,
    result,
    buildCandidates,
    serveBuildCache,
    binPhases,
    disarmInterrupt,
    publishedTrees,
    scriptPlan,
    added,
    plannedFunding,
    saveLockfile,
    conversionWarnings,
    needsRootLifecycle,
    runsDependenciesScripts,
    writeSummary,
    reportableUnreviewed,
  } = f;
  if (api) {
    const { ExitHandler, Npm, log, output, runScript, getError, outputError } = api;

    const exitHandler = new ExitHandler({ process });
    const npm = new Npm();
    exitHandler.setNpm(npm);
    exitHandler.registerUncaughtHandlers();

    let err;
    let handledByNpmLoad = false;
    let buildsRead = null;
    let buildsPublished = null;
    try {
      try {
        await npm.load();
      } catch (loadErr) {
        handledByNpmLoad = true;
        throw loadErr;
      }

      process.env.npm_command = parsed.command;
      if (typeof npm.config.logWarnings === 'function') {
        npm.config.logWarnings();
      }
      if (
        typeof npm.config.getUnknownConfigs === 'function' &&
        !npm.config.get('strict-npmrc')
      ) {
        for (const where of ['builtin', 'project', 'user', 'global']) {
          for (const u of npm.config.getUnknownConfigs(where)) {
            const display = u.baseKey ? `"${u.baseKey}" (${u.key})` : `"${u.key}"`;
            log.warn(
              `Unknown ${u.where} config ${display}. This will stop working in the next ` +
                'major version of npm. See `npm help npmrc` for supported config options.',
            );
          }
        }
      }
      for (const args of engineWarnings) {
        log.warn('EBADENGINE', ...args);
      }
      for (const message of gitWarnings) {
        log.warn(message);
      }
      flushStoreRepairs((message) => log.warn('npm-reflink', message));
      const npmColor = typeof npm.color === 'boolean' ? npm.color : result.color !== false;
      const uiShowsWarnings = Boolean(
        installUiMode({ silent: Boolean(npm.silent), color: npmColor }),
      );
      if (!uiShowsWarnings) {
        for (const { id, message } of resultDeprecations(result)) {
          log.warn('deprecated', `${id}: ${message}`);
        }
      }
      for (const args of packWarnings) {
        log.warn(...args);
      }
      const where = npm.prefix || cwd;
      f.rollbackWhere = where;
      const effectiveScriptShell = npm.config.get('script-shell') || undefined;
      const foregroundScripts = Boolean(npm.config.get('foreground-scripts'));
      const depStdio = foregroundScripts ? 'inherit' : 'pipe';
      const rootPackage = runsDependenciesScripts ? await readRootPackage(h.npmDir, where) : null;

      const trashedLocations = new Set();
      const trashedUncountedLocations = new Set();
      const trashedBins = new Set();

      let buildCache = served;
      if (buildCache) {
        if (buildCache.where !== where) {
          debugLog(`build cache: served under ${buildCache.where}, npm prefix is ${where}`);
        }
        buildCache.rekey(buildCacheConfig(npm.config), process.env);
      } else {
        buildCache = createBuildCache({
          spawn,
          fs,
          path,
          bin,
          loadConfig: () => buildCacheConfig(npm.config),
          flat: npm.flatOptions || {},
          env: process.env,
          npmVersion,
          candidates: buildCandidates,
          where,
        });
        if (buildCache) {
          await serveBuildCache(buildCache);
        }
      }
      if (ui && foregroundScripts) {
        ui.close();
      }
      const saveBuilds = (skip) => {
        buildsRead = buildCache
          .save(skip)
          .catch((saveErr) => debugLog(`build save failed: ${saveErr && saveErr.message}`));
        buildsPublished = buildsRead
          .then(() => buildCache.published())
          .then(() => buildCache.report());
        return buildsRead;
      };
      const isBuilt = (item) =>
        Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);
      let scriptsToRun = scriptPlan.filter((item) => !isBuilt(item)).length;
      let scriptsRan = 0;
      let scriptsDone = 0;
      if (ui && scriptsToRun > 0) {
        ui.start('Running scripts', { total: scriptsToRun });
      }
      const runDependencyScript = async (item) => {
        const pkgDir = path.resolve(where, item.cwdRel);
        const pkg = readScriptPackage(fs, path, pkgDir);
        log.info(
          'run',
          pkg._id,
          item.event,
          item.location,
          (pkg.scripts && pkg.scripts[item.event]) || '',
        );
        if (ui) {
          ui.update({ done: scriptsDone, detail: `${pkg.name || item.location} ${item.event}` });
        }
        scriptsRan += 1;
        let ran;
        try {
          ran = await runScript({
            event: item.event,
            path: pkgDir,
            pkg,
            stdio: depStdio,
            env: dependencyScriptEnv(item, pkgDir, where, path),
            scriptShell: effectiveScriptShell,
          });
        } catch (scriptErr) {
          const { code, signal } = scriptErr || {};
          log.info('run', pkg._id, item.event, { code, signal });
          throw scriptErr;
        } finally {
          scriptsDone += 1;
          if (ui) {
            ui.update({ done: scriptsDone });
          }
        }
        log.info('run', pkg._id, item.event, { code: ran && ran.code, signal: ran && ran.signal });
      };
      try {
        await runPlannedScripts(scriptPlan, binPhases, {
          limit: npmScriptConcurrency(path, h.npmDir, foregroundScripts),
          trashedLocations,
          isBuilt,
          linkBins: (phase) =>
            linkBinPhase(h, where, phase.links, trashedLocations, result.status === 'done'),
          saveBuilds: buildCache ? saveBuilds : null,
          run: runDependencyScript,
          onSkipped: () => {
            scriptsToRun -= 1;
            if (ui) {
              ui.update({ total: scriptsToRun });
            }
          },
          onOptionalFailure: (item, scriptErr) => {
            debugLog(
              `optional script failed (${item.location} ${item.event}):` +
                ` ${scriptErr && scriptErr.message}`,
            );
            trashFailedOptional(item, where, path, log, {
              locations: trashedLocations,
              uncounted: trashedUncountedLocations,
              bins: trashedBins,
            });
          },
        });
      } catch (buildErr) {
        disarmInterrupt();
        rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
        throw buildErr;
      }
      if (ui && scriptsRan > 0) {
        ui.done(`Ran ${pluralCount(scriptsRan, 'script')}`);
      }

      disarmInterrupt();

      let effectiveAdded = added;
      let funding = plannedFunding;
      if (trashedLocations.size > 0) {
        await buildsRead;
        pruneTrashedOptionalDeps(
          fs,
          path,
          where,
          trashedLocations,
          trashedBins,
          result.hiddenLockfileFormat,
        );
        let trashedCounted = 0;
        for (const loc of trashedLocations) {
          if (!trashedUncountedLocations.has(loc)) {
            trashedCounted += 1;
          }
        }
        effectiveAdded = Math.max(0, effectiveAdded - trashedCounted);
        if (funding > 0) {
          funding = await countInstalledFunding(
            path,
            h.npmDir,
            where,
            npm.flatOptions,
            funding,
          );
        }
      } else if (scriptPlan.length > 0) {
        const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
        try {
          const now = new Date();
          fs.utimesSync(hiddenLockPath, now, now);
        } catch {
        }
      }
      saveLockfile(where);
      for (const args of conversionWarnings(where)) {
        log.warn(...args);
      }

      if (rootPackage || needsRootLifecycle) {
        await buildsRead;
      }
      if (rootPackage) {
        await runDependenciesScripts({ log, runScript, ui }, rootPackage, {
          path: where,
          stdio: depStdio,
          scriptShell: effectiveScriptShell,
        });
      }
      if (needsRootLifecycle) {
        if (ui) {
          ui.close();
        }
        for (const event of lifecycleEvents) {
          await runScript({
            path: where,
            args: [],
            scriptShell: effectiveScriptShell,
            stdio: 'inherit',
            event,
          });
        }
      }

      writeSummary(where, effectiveAdded, {
        silentNow: Boolean(npm.silent),
        colorNow: npmColor,
        warnedByNpm: true,
        funding,
        write: (line) => output.standard(line),
      });
      if (!npm.silent) {
        const remainingUnreviewed = reportableUnreviewed.filter(
          (entry) => !trashedLocations.has(entry.location),
        );
        emitUnreviewedScriptsWarning(log, npmMajor, remainingUnreviewed);
      }
    } catch (e) {
      disarmInterrupt();
      err = e;
      debugLog(`lifecycle script failed: ${err && err.message}`);
      if (!handledByNpmLoad && npm.loaded) {
        const errorInfo = getError(err, { npm });
        Object.assign(err, errorInfo);
        outputError(errorInfo);
      }
    }

    if (!handledByNpmLoad && npm.loaded) {
      npm.finish(err);
    }
    await buildsPublished;
    exitHandler.exit(err);
    return;
  }

  saveLockfile(cwd);
  writeSummary(cwd, added);

  process.exitCode = 0;
}
