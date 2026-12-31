function openNpmSession({ ExitHandler, Npm }) {
  const exitHandler = new ExitHandler({ process });
  const npm = new Npm();
  exitHandler.setNpm(npm);
  exitHandler.registerUncaughtHandlers();
  return { exitHandler, npm };
}

function listOtherFailures(log, failures) {
  const lines = failures.map(({ pkgid, path, event, code, signal, message, stdout, stderr }) => {
    const exited = typeof code === 'number' ? `exit code ${code}` : message;
    const output = [stdout, stderr].map((text) => (text || '').trim()).filter(Boolean).join('\n');
    const separator = output.includes('\n') ? '\n' : ' ';
    const shown = output && `:${separator}${output}`.replaceAll('\n', '\n    ');
    return `  ${pkgid || path} (${event}, ${signal ? `signal ${signal}` : exited})${shown}`;
  });
  const count = pluralCount(failures.length, 'more install script');
  log.error('npm-reflink', [`${count} failed:`, ...lines].join('\n'));
}

async function exitThroughNpm(api, session, err, publishedBuilds, alsoFailed) {
  const { getError, outputError, log } = api;
  const { npm, exitHandler } = session;
  if (npm.loaded) {
    if (err) {
      const errorInfo = getError(err, { npm });
      outputError(errorInfo);
      if (alsoFailed.length > 0) {
        listOtherFailures(log, alsoFailed);
      }
      Object.assign(err, errorInfo);
    }
    npm.finish(err);
  }
  await publishedBuilds;
  exitHandler.exit(err);
}

async function settleInstalledTree(h, f, { where, flat, trashed, buildsRead }) {
  const { fs, path, npmDir } = h;
  const { result, added, plannedFunding, scriptPlan } = f;
  if (trashed.locations.size === 0) {
    if (scriptPlan.length > 0) {
      const now = new Date();
      try {
        fs.utimesSync(path.join(where, 'node_modules', '.package-lock.json'), now, now);
      } catch {
      }
    }
    return { added, funding: plannedFunding };
  }
  await buildsRead;
  const { locations, uncounted, bins } = trashed;
  pruneTrashedOptionalDeps(fs, path, where, locations, bins, result.hiddenLockfileFormat);
  const counted = [...locations].filter((location) => !uncounted.has(location)).length;
  return {
    added: Math.max(0, added - counted),
    funding:
      plannedFunding > 0
        ? await countInstalledFunding(path, npmDir, where, flat, plannedFunding)
        : plannedFunding,
  };
}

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
    saveLockfile,
    lockfileWarnings,
    needsRootLifecycle,
    runsDependenciesScripts,
    writeSummary,
    reportableUnreviewed,
    warnUnreviewed,
  } = f;
  if (api) {
    const { log, output, runScript } = api;
    const session = openNpmSession(api);
    const { npm } = session;

    let err;
    let handledByNpmLoad = false;
    let buildsRead = null;
    let publishedBuilds = null;
    let alsoFailed = [];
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
      writeDevEnginesWarnings(h, f, npm.color, log);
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
      writeDependencyWarnings(h, f, npm.color, log);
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
        publishedBuilds = buildsRead
          .then(() => buildCache.published())
          .then(() => buildCache.report());
        return buildsRead;
      };
      const isBuilt = (item) =>
        Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);
      const pendingDirs = pendingDepScriptDirs(path, where, scriptPlan, isBuilt);
      let isolatedTrees = null;
      let isolationWorker = null;
      let scriptsToRun = scriptPlan.filter((item) => !isBuilt(item)).length;
      let scriptsRan = 0;
      let scriptsDone = 0;
      if (ui && scriptsToRun > 0) {
        ui.start('Running scripts', { total: scriptsToRun });
      }
      const projectBeforeScripts = scriptPlan.some((item) => item.cwdRel === '')
        ? await readRootPackage(h.npmDir, where)
        : null;
      const runDependencyScript = async (item) => {
        const pkgDir = path.resolve(where, item.cwdRel);
        let pkg = item.cwdRel === '' ? projectBeforeScripts : null;
        pkg ??= item.bundledManifestDir
          ? await readRootPackage(h.npmDir, item.bundledManifestDir)
          : readScriptPackage(fs, path, pkgDir);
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
        if (pendingDirs.length > 0 && !result.allMutable && !f.scriptsIsolated) {
          let iso;
          if (buildCache && !buildCache.dead) {
            iso = await buildCache.isolateForScripts(pendingDirs);
          } else {
            const flat = npm.flatOptions || {};
            const umask = typeof flat.umask === 'number' ? flat.umask : undefined;
            isolationWorker = createWorkerClient({
              spawn,
              fs,
              path,
              bin,
              cacheDir: typeof flat.cache === 'string' ? flat.cache : null,
            });
            iso = await isolationWorker.request(
              { op: 'isolate-for-scripts', cwd: where, dirs: pendingDirs, umask },
              { timeoutMs: ISOLATE_SCRIPTS_TIMEOUT_MS },
            );
            if (!iso || !iso.ok) {
              throw new Error((iso && iso.error) || 'the npm-reflink worker stopped');
            }
          }
          f.scriptsIsolated = true;
          if (iso.scope === 'whole-tree' && Array.isArray(iso.trees)) {
            isolatedTrees = iso.trees;
          }
          if (iso.isolatedDirs > 0 || iso.isolatedFiles > 0) {
            debugLog(
              `isolated hardlinked package before its scripts: ${iso.isolatedDirs} dirs` +
                ` (${iso.scope})`,
            );
          }
        }
        await runPlannedScripts(scriptPlan, binPhases, {
          limit: npmScriptConcurrency(path, h.npmDir, foregroundScripts),
          trashedLocations,
          isBuilt,
          linkBins: (phase) =>
            linkBinPhase(h, where, phase.links, trashedLocations, result.status === 'done'),
          saveBuilds: buildCache ? saveBuilds : null,
          run: runDependencyScript,
          onOtherFailures: (failures) => {
            alsoFailed = failures;
          },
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

      const { added: effectiveAdded, funding } = await settleInstalledTree(h, f, {
        where,
        flat: npm.flatOptions,
        trashed: {
          locations: trashedLocations,
          uncounted: trashedUncountedLocations,
          bins: trashedBins,
        },
        buildsRead,
      });
      if (isolatedTrees) {
        if (buildCache) {
          await buildCache.renewOwnFiles(isolatedTrees);
        } else if (isolationWorker && !isolationWorker.dead) {
          const flat = npm.flatOptions || {};
          const umask = typeof flat.umask === 'number' ? flat.umask : undefined;
          await isolationWorker
            .request({ op: 'own-files', step: 'renew', cwd: where, trees: isolatedTrees, umask })
            .catch((renewErr) =>
              debugLog(`own files: not recorded: ${renewErr && renewErr.message}`),
            );
        }
      }
      saveLockfile(where);
      for (const args of lockfileWarnings(where)) {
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
      if (handledByNpmLoad) {
        session.exitHandler.exit(err);
        return;
      }
    }

    await exitThroughNpm(api, session, err, publishedBuilds, alsoFailed);
    return;
  }

  saveLockfile(cwd);
  writeSummary(cwd, added);
  warnUnreviewed();
  markCleanFastPathCache();

  process.exitCode = 0;
}
