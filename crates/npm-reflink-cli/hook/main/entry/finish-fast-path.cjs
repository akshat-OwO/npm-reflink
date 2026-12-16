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
    result,
    buildCandidates,
    serveBuildCache,
    binPhases,
    disarmInterrupt,
    publishedTrees,
    scriptPlan,
    added,
    saveLockfile,
    needsRootLifecycle,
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
      const npmColor = typeof npm.color === 'boolean' ? npm.color : result.color !== false;
      const uiShowsWarnings = Boolean(
        installUiMode({ silent: Boolean(npm.silent), color: npmColor }),
      );
      if (!uiShowsWarnings) {
        for (const { id, message } of resultDeprecations(result)) {
          log.warn('deprecated', `${id}: ${message}`);
        }
      }
      const where = npm.prefix || cwd;
      f.rollbackWhere = where;
      const effectiveScriptShell = npm.config.get('script-shell') || undefined;
      const foregroundScripts = Boolean(npm.config.get('foreground-scripts'));
      const depStdio = foregroundScripts ? 'inherit' : 'pipe';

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
      let buildSaved = !buildCache;
      let nextBinPhase = 0;
      const linkBinPhasesBefore = (upTo) => {
        while (nextBinPhase < binPhases.length && binPhases[nextBinPhase].before <= upTo) {
          const phase = binPhases[nextBinPhase];
          nextBinPhase += 1;
          try {
            linkBinPhase(fs, path, spawnSync, bin, where, phase.links, trashedLocations);
          } catch (binErr) {
            disarmInterrupt();
            rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
            throw binErr;
          }
        }
      };
      if (ui && foregroundScripts) {
        ui.close();
      }
      const scriptsToRun = scriptPlan.filter(
        (item) => !(buildCache && !item.isWorkspace && buildCache.hits.has(item.location)),
      ).length;
      let scriptsRan = 0;
      if (ui && scriptsToRun > 0) {
        ui.start('Running scripts', { total: scriptsToRun });
      }
      for (const [index, item] of scriptPlan.entries()) {
        linkBinPhasesBefore(index);
        if (!buildSaved && item.isWorkspace) {
          buildSaved = true;
          await buildCache.save(trashedLocations);
        }
        if (trashedLocations.has(item.location)) {
          continue;
        }
        const built =
          Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);

        const pkgDir = path.resolve(where, item.cwdRel);
        let pkg;
        try {
          pkg = JSON.parse(fs.readFileSync(path.join(pkgDir, 'package.json'), 'utf8'));
        } catch {
          pkg = {};
        }
        if (!pkg._id && pkg.name && pkg.version) {
          pkg._id = `${pkg.name}@${pkg.version}`;
        }

        const env = {
          npm_package_json: path.join(pkgDir, 'package.json'),
          npm_package_optional: boolEnv(item.optional),
          npm_package_dev: boolEnv(item.dev),
          npm_package_peer: boolEnv(item.peer),
          npm_package_dev_optional: boolEnv(item.devOptional && !item.dev && !item.optional),
          npm_package_resolved: item.resolvedUnset ? undefined : (item.resolved ?? null),
          npm_package_integrity: item.integrity ?? null,
        };
        if (typeof item.nodePath === 'string' && item.nodePath !== '') {
          env.NODE_PATH = [path.resolve(where, item.nodePath), process.env.NODE_PATH]
            .filter(Boolean)
            .join(path.delimiter);
        }

        try {
          if (!built) {
            log.info(
              'run',
              pkg._id,
              item.event,
              item.location,
              (pkg.scripts && pkg.scripts[item.event]) || '',
            );
            if (ui) {
              ui.update({ done: scriptsRan, detail: `${pkg.name || item.location} ${item.event}` });
            }
            scriptsRan += 1;
            await runScript({
              event: item.event,
              path: pkgDir,
              pkg,
              stdio: depStdio,
              env,
              scriptShell: effectiveScriptShell,
            });
            if (ui) {
              ui.update({ done: scriptsRan });
            }
          }
        } catch (scriptErr) {
          if (item.optional) {
            debugLog(
              `optional script failed (${item.location} ${item.event}):` +
                ` ${scriptErr && scriptErr.message}`,
            );
            const toTrash =
              Array.isArray(item.optionalRemovePaths) && item.optionalRemovePaths.length > 0
                ? item.optionalRemovePaths
                : [item.location];
            for (const loc of toTrash) {
              log.verbose('reify', 'failed optional dependency', path.resolve(where, loc));
              trashedLocations.add(loc);
            }
            if (Array.isArray(item.optionalRemoveUncountedPaths)) {
              for (const loc of item.optionalRemoveUncountedPaths) {
                trashedUncountedLocations.add(loc);
              }
            }
            if (Array.isArray(item.optionalRemoveBins)) {
              for (const binRel of item.optionalRemoveBins) {
                trashedBins.add(binRel);
              }
            }
            continue;
          }
          disarmInterrupt();
          rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
          throw scriptErr;
        }
      }
      linkBinPhasesBefore(Infinity);
      if (ui && scriptsRan > 0) {
        ui.done(`Ran ${pluralCount(scriptsRan, 'script')}`);
      }

      if (!buildSaved) {
        await buildCache.save(trashedLocations);
      }
      disarmInterrupt();
      if (buildCache) {
        buildCache.report();
      }

      let effectiveAdded = added;
      if (trashedLocations.size > 0) {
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
      } else if (scriptPlan.length > 0) {
        const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
        try {
          const now = new Date();
          fs.utimesSync(hiddenLockPath, now, now);
        } catch {
        }
      }
      saveLockfile(where);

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
    exitHandler.exit(err);
    return;
  }

  saveLockfile(cwd);
  writeSummary(cwd, added);

  process.exitCode = 0;
}
