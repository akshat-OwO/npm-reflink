function peerWarningsOf(result) {
  return Array.isArray(result.overriddenPeers) && canLoadLaterPart()
    ? laterPart().overriddenPeers(result)
    : [];
}

function writeDevEnginesWarnings(h, f, color, log = null) {
  const warnings = f.devEnginesWarnings.map((arg) => ['EBADDEVENGINES', arg]);
  if (log) {
    for (const args of warnings) {
      log.warn(...args);
    }
  } else {
    writeNpmWarnings(h.npmDir, warnings, color);
  }
}

function writeDependencyWarnings(h, f, color, log = null) {
  const { npmDir, parsed } = h;
  const { reifyWarning, peerWarnings, engineWarnings } = f;
  const warnReify = () => {
    if (log) {
      log.warn(...reifyWarning);
    } else {
      writeNpmWarnings(npmDir, [reifyWarning], color);
    }
  };
  if (reifyWarning && parsed.command !== 'ci') {
    warnReify();
  }
  if (log) {
    for (const args of peerWarnings) {
      log.warn(...args);
    }
    for (const args of engineWarnings) {
      log.warn('EBADENGINE', ...args);
    }
  } else {
    if (peerWarnings.length > 0) {
      laterPart().writeOverriddenPeers(npmDir, peerWarnings, color);
    }
    writeEngineWarnings(npmDir, engineWarnings, color);
  }
  if (reifyWarning && parsed.command === 'ci') {
    warnReify();
  }
}

function startFinish(
  h,
  result,
  runNpm,
  gitWarnings = [],
  npmConfig = null,
  downloaded = 0,
  prepared = 0,
) {
  const {
    cwd,
    fs,
    path,
    npmDir,
    ui,
    startedAt,
    npmVersion,
    spawnSync,
    bin,
    parsed,
    npmMajor,
    lifecycleEvents,
    spawn,
  } = h;
  const f = {};
  const scriptPlan = Array.isArray(result.scriptPlan) ? result.scriptPlan : [];
  const binPhases = Array.isArray(result.binPhases) ? result.binPhases : [];
  const unreviewedScripts = Array.isArray(result.unreviewedScripts)
    ? result.unreviewedScripts
    : [];
  const ignoreScripts = Boolean(result.ignoreScripts);
  const silent = Boolean(result.silent);
  const added = typeof result.added === 'number' && result.added >= 0 ? result.added : 0;
  const removed = typeof result.removed === 'number' && result.removed >= 0 ? result.removed : 0;
  const changed = typeof result.changed === 'number' && result.changed >= 0 ? result.changed : 0;
  const publishedTrees =
    result.status === 'done' && Array.isArray(result.publishedTrees) ? result.publishedTrees : [];
  if (publishedTrees.some((tree) => tree.wasNonDirectory && tree.path === 'node_modules')) {
    f.reifyWarning = ['reify', 'Removing non-directory', path.join(cwd, 'node_modules')];
  }
  f.rollbackWhere = cwd;
  f.linkedBins = 'nothing';
  const rollBack = () =>
    rollbackPublishedTrees(
      spawnSync,
      bin,
      f.rollbackWhere,
      publishedTrees,
      parsed.command,
      f.linkedBins,
    );

  const lockfileSave =
    result.lockfileSave &&
    typeof result.lockfileSave.file === 'string' &&
    typeof result.lockfileSave.contents === 'string'
      ? result.lockfileSave
      : null;
  const conversionWarnings = (where) => {
    const versions = lockfileSave && lockfileSave.converted;
    if (!Array.isArray(versions)) {
      return [];
    }
    const file = path.relative(process.cwd(), path.join(where, lockfileSave.file));
    const [from, to] = versions;
    return [['shrinkwrap', `Converting lock file (${file}) from v${from} -> v${to}`]];
  };
  const hiddenLockfileSave =
    typeof result.hiddenLockfileSave === 'string' ? result.hiddenLockfileSave : null;
  const lockfileWarnings = (where) => [
    ...conversionWarnings(where),
    ...yarnLockWarnings(fs, path, where),
  ];
  const saveLockfile = (where) => {
    if (lockfileSave) {
      fs.writeFileSync(path.join(where, lockfileSave.file), lockfileSave.contents);
      debugLog(`saved ${lockfileSave.file}`);
    }
    if (hiddenLockfileSave) {
      fs.writeFileSync(
        path.join(where, 'node_modules', '.package-lock.json'),
        hiddenLockfileSave,
      );
      debugLog('synced node_modules/.package-lock.json on no-op install');
    }
  };

  const plannedFunding = plannedFundingCount(result.funding);
  const deprecations = showsWarnings(result.loglevel || 'notice')
    ? resultDeprecations(result)
    : [];
  const engineWarnings = resultEngineWarnings(result);
  const devEnginesWarnings =
    result.warnsDevEngines && showsWarnings(result.loglevel || 'notice')
      ? devEngineWarnings(npmDir, npmVersion, cwd)
      : [];
  const peerWarnings = peerWarningsOf(result);
  const packWarnings = packWarningsOf(result);
  const configWarnings = resultConfigWarnings(result);
  const writeSummary = (where, count, options = {}) => {
    const {
      silentNow = silent,
      colorNow = result.color ?? true,
      warnedByNpm = false,
      funding = plannedFunding,
    } = options;
    if (ui) {
      ui.close();
    }
    if (!warnedByNpm && showsWarnings(result.loglevel || 'notice')) {
      const followsDevEngines = (w) =>
        npmMajor >= 12 && w.source !== 'env' && !isDeprecatedSetting(w);
      const beforeDevEngines = configWarnings.filter((w) => !followsDevEngines(w));
      writeConfigWarnings(npmDir, beforeDevEngines, colorNow);
      writeDevEnginesWarnings(h, f, colorNow);
      writeConfigWarnings(npmDir, configWarnings.filter(followsDevEngines), colorNow);
      writeDependencyWarnings(h, f, colorNow);
      flushStoreRepairs((message) => {
        writeNpmWarnings(npmDir, [['npm-reflink', message]], colorNow);
      });
    }
    const writeLateWarnings = () => {
      if (!warnedByNpm && showsWarnings(result.loglevel || 'notice')) {
        writeNpmWarnings(npmDir, [...packWarnings, ...lockfileWarnings(where)], colorNow);
      }
    };
    const write = options.write || ((line) => process.stdout.write(`${line}\n`));
    const mode = installUiMode({ silent: silentNow, color: colorNow });
    if (!mode) {
      if (!warnedByNpm) {
        writeDeprecations(npmDir, deprecations, colorNow);
      }
      writeLateWarnings();
      if (!silentNow) {
        write(formatSummaryLine(count, startedAt, removed, changed));
        if (funding > 0) {
          write(formatFunding(funding));
        }
      }
      return;
    }
    writeLateWarnings();
    const { deps, total } = installUiData(fs, path, where);
    const lines = renderInstallUi(mode, {
      added: count,
      removed,
      changed,
      total,
      elapsedMs: Math.max(0, Date.now() - startedAt),
      npmVersion,
      deps,
      sources: (() => {
        const fetched = Math.min(downloaded, count);
        const built = Math.min(prepared, count - fetched);
        return [
          `${count - fetched - built} from store`,
          `${fetched} downloaded`,
          ...(built > 0 ? [`${built} prepared`] : []),
        ];
      })(),
      deprecations: mode.minimal ? [] : cleanDeprecations(npmDir, deprecations),
    });
    if (funding > 0 && !silentNow) {
      lines.push(formatFunding(funding));
    }
    process.stdout.write(`${lines.join('\n')}\n`);
  };
  const reportInterrupt = (rolledBack) =>
    writeInterrupted(
      startedAt,
      rolledBack
        ? 'node_modules rolled back'
        : 'node_modules may be incomplete; run npm install again',
      { color: result.color ?? true, silent },
    );
  const disarmInterrupt =
    scriptPlan.length > 0 && publishedTrees.length > 0
      ? armInterruptRollback(
          (signal) => {
            if (f.stopScripts) {
              f.stopScripts(signal);
            }
            return rollBack();
          },
          reportInterrupt,
          (signal) => Boolean(f.deferInterrupt && f.deferInterrupt(signal)),
        )
      : () => {};

  debugLog(
    `dispatch version=${HOOK_VERSION} status=${result.status}` +
      ` added=${added} scripts=${scriptPlan.length}` +
      ` unreviewed=${unreviewedScripts.length} npmMajor=${npmMajor}`,
  );

  const hasAllowScriptsReporter =
    npmMajor >= 12 ||
    (npmMajor === 11 && fs.existsSync(path.join(npmDir, 'lib/utils/check-allow-scripts.js')));
  const reportableUnreviewed = hasAllowScriptsReporter ? unreviewedScripts : [];
  const needsRootLifecycle =
    !ignoreScripts && hasRootLifecycleScripts(fs, path, cwd, lifecycleEvents);
  const runsDependenciesScripts = Boolean(result.runsDependenciesScripts);
  const needsNpmApi =
    result.timing ||
    scriptPlan.length > 0 ||
    needsRootLifecycle ||
    runsDependenciesScripts ||
    reportableUnreviewed.length > 0 ||
    gitWarnings.length > 0;
  const buildCandidates = Array.isArray(result.buildCandidates) ? result.buildCandidates : [];
  const candidateLocations = new Set(
    buildCandidates.filter((c) => c && typeof c.location === 'string').map((c) => c.location),
  );
  const serveBeforeNpm =
    scriptPlan.length > 0 &&
    !needsRootLifecycle &&
    !runsDependenciesScripts &&
    reportableUnreviewed.length === 0 &&
    gitWarnings.length === 0 &&
    process.env.NPM_REFLINK_BUILD_CACHE !== '0' &&
    scriptPlan.every((item) => !item.isWorkspace && candidateLocations.has(item.location));

  f.npmWritesTiming = false;
  const serveWithoutNpm = async () => {
    let loaded = npmConfig;
    if (loaded) {
      debugLog('build cache: keyed on the npm config the Git keys came from');
    } else {
      try {
        loaded = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
      } catch (err) {
        debugLog(`build cache: npm config unavailable before npm loads (${err && err.message})`);
        return null;
      }
    }
    f.loadedConfig = loaded;
    const { config } = loaded.captured;
    f.npmWritesTiming = Boolean(config.get('timing'));
    const buildCache = createBuildCache({
      spawn,
      fs,
      path,
      bin,
      loadConfig: () => buildCacheConfig(config, loaded.env),
      flat: loaded.flat,
      env: loaded.env,
      npmVersion,
      candidates: buildCandidates,
      where: config.localPrefix || cwd,
    });
    if (buildCache) {
      await serveBuildCache(buildCache);
    }
    return buildCache;
  };

  const serveBuildCache = async (buildCache) => {
    if (ui) {
      ui.start('Restoring builds');
    }
    await buildCache.serve();
    if (ui) {
      if (buildCache.hits.size > 0) {
        ui.done(`Restored ${pluralCount(buildCache.hits.size, 'build')} from cache`);
      } else {
        ui.idle();
      }
    }
  };

  const output = {
    silent,
    color: result.color ?? true,
    loglevel: result.loglevel || 'notice',
  };
  const warnUnreviewed = (trashed = new Set()) => {
    if (showsWarnings(output.loglevel)) {
      const remaining = reportableUnreviewed.filter((entry) => !trashed.has(entry.location));
      const warn = (...args) => writeNpmWarnings(npmDir, [args], output.color);
      emitUnreviewedScriptsWarning({ warn }, npmMajor, remaining);
    }
  };

  const finishServed = (buildCache) => {
    try {
      for (const phase of binPhases) {
        linkBinPhase(h, buildCache.where, phase.links, new Set(), true);
      }
    } catch (binErr) {
      disarmInterrupt();
      f.rollbackWhere = buildCache.where;
      rollBack();
      throw binErr;
    }
    disarmInterrupt();
    buildCache.report();
    saveLockfile(buildCache.where);
    const hiddenLockPath = path.join(buildCache.where, 'node_modules', '.package-lock.json');
    try {
      const now = new Date();
      fs.utimesSync(hiddenLockPath, now, now);
    } catch {
    }
    writeSummary(buildCache.where, added);
    warnUnreviewed();
    markCleanFastPathCache();
    process.exitCode = 0;
  };
  Object.assign(f, {
    output,
    warnUnreviewed,
    configWarnings,
    engineWarnings,
    devEnginesWarnings,
    peerWarnings,
    gitWarnings,
    packWarnings,
    result,
    buildCandidates,
    serveBuildCache,
    binPhases,
    disarmInterrupt,
    reportInterrupt,
    rollBack,
    scriptPlan,
    added,
    plannedFunding,
    saveLockfile,
    lockfileWarnings,
    needsRootLifecycle,
    runsDependenciesScripts,
    writeSummary,
    reportableUnreviewed,
    runNpm,
    serveBeforeNpm,
    serveWithoutNpm,
    finishServed,
    needsNpmApi,
  });
  finishWithNpmIfNeeded(h, f);
}
