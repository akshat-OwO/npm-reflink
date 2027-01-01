const NATIVE_LOGLEVELS = new Set(['silent', 'error', 'warn', 'notice']);

function whyNpmRunsScripts(h, f) {
  const { result, gitWarnings, configWarnings } = f;
  if (process.platform === 'win32') {
    return 'on Windows';
  }
  if (process.env.NPM_REFLINK_NATIVE_SCRIPTS === '0') {
    return 'NPM_REFLINK_NATIVE_SCRIPTS=0';
  }
  if (result.timing) {
    return 'timing';
  }
  if (!NATIVE_LOGLEVELS.has(result.loglevel || 'notice')) {
    return `loglevel ${result.loglevel}`;
  }
  if (gitWarnings.length > 0) {
    return 'Git warnings';
  }
  if (!configWarnings.every(isDeprecatedSetting)) {
    return 'config warnings';
  }
  return hasNpmLifecycleApi(h.fs, h.path, h.npmDir) ? null : 'unknown npm';
}

function rootNeedsNpm(h, f, where) {
  if (!f.needsRootLifecycle && !f.runsDependenciesScripts) {
    return false;
  }
  try {
    const text = h.fs.readFileSync(h.path.join(where, 'package.json'), 'utf8');
    const { bin, directories } = JSON.parse(text.replace(/^\uFEFF/, ''));
    return !bin && Boolean(directories && directories.bin);
  } catch {
    return true;
  }
}

function nativeScriptJob(
  h,
  f,
  { config, where, built, savesBuilds, isolateDirs = [], isolateUmask },
) {
  const { path, npmDir, npmMajor, npmVersion, lifecycleEvents } = h;
  const { result, scriptPlan, binPhases, runsDependenciesScripts, needsRootLifecycle } = f;
  const foreground = Boolean(config.get('foreground-scripts'));
  const scriptShell = config.get('script-shell') || null;
  if (scriptShell !== null && /(?:^|\\)cmd(?:\.exe)?$/i.test(scriptShell)) {
    throw new Error(`script-shell ${scriptShell}`);
  }
  if (!path.isAbsolute(where) || rootNeedsNpm(h, f, where)) {
    throw new Error("the project's package.json");
  }
  const tools = npmScriptTools(path, npmDir);
  const inherits = foreground || needsRootLifecycle;
  const banner = inherits ? createRunBanner({ ...h, ...tools, ...f.output }) : () => {};
  if (!banner) {
    throw new Error("npm's script banner is not known");
  }
  const job = {
    project: where,
    concurrency: npmScriptConcurrency(path, npmDir, foreground),
    npmMajor,
    npmVersion,
    foreground,
    scriptShell,
    nodeGyp: tools.nodeGyp,
    nodeGypBin: tools.nodeGypBin,
    scripts: scriptPlan,
    binPhases,
    built: [...built],
    published: result.status === 'done',
    savesBuilds,
    runsDependenciesScripts,
    rootEvents: needsRootLifecycle ? lifecycleEvents : [],
    ...(isolateDirs.length > 0 ? { isolateDirs, isolateUmask } : {}),
  };
  return { job, banner };
}

function writeWarningsBeforeScripts(h, f) {
  const { npmDir, ui } = h;
  const { color, loglevel, silent } = f.output;
  if (!showsWarnings(loglevel)) {
    return;
  }
  const write = () => {
    writeConfigWarnings(npmDir, f.configWarnings, color);
    writeDevEnginesWarnings(h, f, color);
    writeDependencyWarnings(h, f, color);
    flushStoreRepairs((message) => {
      writeNpmWarnings(npmDir, [['npm-reflink', message]], color);
    });
    if (!installUiMode({ silent, color })) {
      writeDeprecations(npmDir, resultDeprecations(f.result), color);
    }
    writeNpmWarnings(npmDir, f.packWarnings, color);
  };
  if (ui) {
    ui.write(write);
  } else {
    write();
  }
  f.writtenConfigWarnings = f.configWarnings;
  f.configWarnings = [];
  f.reifyWarning = null;
  f.peerWarnings = [];
  f.engineWarnings = [];
  f.devEnginesWarnings = [];
  f.packWarnings = [];
  f.result = { ...f.result, deprecations: [] };
}

async function withoutRepeating(written, run) {
  const { emit } = process;
  process.emit = function npmReflinkWithholdWritten(event, level, title, key, message) {
    const isWritten =
      event === 'log' &&
      level === 'warn' &&
      title === 'config' &&
      written.some((w) => w.key === key && w.message === message);
    return isWritten || emit.apply(this, arguments);
  };
  try {
    return await run();
  } finally {
    process.emit = emit;
  }
}

async function failWithNpm(h, f, error, { alsoFailed = [], log = [] } = {}) {
  const { npmDir, path, ui, parsed } = h;
  if (ui) {
    ui.close();
  }
  readNpmCompileCache(npmDir);
  const api = loadNpmLifecycleApi(path, npmDir);
  const session = openNpmSession(api);
  try {
    await withoutRepeating(f.writtenConfigWarnings || [], () => session.npm.load());
    process.env.npm_command = parsed.command;
    logScriptRuns(api.log, log, f.scriptPlan);
  } catch (loadError) {
    session.exitHandler.exit(loadError);
    return;
  }
  await exitThroughNpm(api, session, error, f.buildsPublished, alsoFailed.map(scriptError));
}

async function finishNatively(h, f, finishWithNpm) {
  const { spawn, bin, path, fs, ui, npmDir, spawnSync, parsed } = h;
  const { scriptPlan, publishedTrees } = f;
  const buildCache = await f.serveWithoutNpm().catch((err) => {
    debugLog(`build cache: serving before npm loads failed (${err && err.message})`);
    return null;
  });
  const isBuilt = (item) =>
    Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);
  const pending = scriptPlan.filter((item) => !isBuilt(item)).length;
  const runsRoot = f.needsRootLifecycle || f.runsDependenciesScripts;
  if (buildCache && pending === 0 && !runsRoot && !f.npmWritesTiming) {
    debugLog('npm load skipped: the build cache served every script');
    f.finishServed(buildCache);
    return;
  }
  const useNpm = (why) => {
    debugLog(`npm load: ${pending} of ${scriptPlan.length} scripts still run (${why})`);
    finishWithNpm(buildCache);
  };
  if (!f.loadedConfig || f.npmWritesTiming) {
    useNpm(f.npmWritesTiming ? 'timing' : 'no npm config');
    return;
  }
  const { env, flat, captured } = f.loadedConfig;
  const { config } = captured;
  const where = config.localPrefix || h.cwd;
  const pendingDirs = pendingDepScriptDirs(path, where, scriptPlan, isBuilt);
  const needsIsolation = pendingDirs.length > 0 && !f.result.allMutable && !f.scriptsIsolated;
  const isolateViaWorker = needsIsolation && Boolean(buildCache && !buildCache.dead);
  let isolatedTrees = null;
  let native;
  try {
    const built = buildCache ? buildCache.hits : [];
    const savesBuilds = Boolean(buildCache);
    const isolateDirs = needsIsolation && !isolateViaWorker ? pendingDirs : [];
    const isolateUmask = typeof flat.umask === 'number' ? flat.umask : undefined;
    native = nativeScriptJob(h, f, {
      config,
      where,
      built,
      savesBuilds,
      isolateDirs,
      isolateUmask,
    });
  } catch (err) {
    useNpm(err.message);
    return;
  }
  const { job, banner } = native;
  f.rollbackWhere = where;
  if (isolateViaWorker) {
    try {
      const iso = await buildCache.isolateForScripts(pendingDirs);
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
    } catch (isoErr) {
      f.disarmInterrupt();
      rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
      const message = isoErr && isoErr.message;
      const err = new Error(`npm-reflink could not isolate packages before scripts: ${message}`);
      debugLog(`lifecycle script failed: ${err.message}`);
      await failWithNpm(h, f, err);
      return;
    }
  }

  const trashed = { locations: new Set(), uncounted: new Set(), bins: new Set() };
  const steps = { total: pending, done: 0 };
  let buildsRead = null;
  let planFinished = false;
  let settled = null;
  const saveBuilds = (skip) => {
    buildsRead = buildCache
      .save(skip)
      .catch((err) => debugLog(`build save failed: ${err && err.message}`));
    f.buildsPublished = buildsRead
      .then(() => buildCache.published())
      .then(() => buildCache.report());
    return buildsRead;
  };
  const update = (change) => {
    if (ui) {
      ui.update(change);
    }
  };
  const handlers = {
    ready: (_msg, answer) => {
      debugLog(`npm load skipped: ${pending} of ${scriptPlan.length} scripts run natively`);
      if (ui && job.foreground) {
        ui.close();
      }
      writeWarningsBeforeScripts(h, f);
      if (ui && pending > 0) {
        ui.start('Running scripts', { total: pending });
      }
      answer();
    },
    started: ({ script, package: name }) => {
      const { location, event } = scriptPlan[script];
      update({ done: steps.done, detail: `${name || location} ${event}` });
    },
    finished: () => {
      steps.done += 1;
      update({ done: steps.done });
    },
    skipped: () => {
      steps.total -= 1;
      update({ total: steps.total });
    },
    'optional-failed': ({ script, message }) => {
      const item = scriptPlan[script];
      debugLog(`optional script failed (${item.location} ${item.event}): ${message}`);
      trashFailedOptional(item, where, path, { verbose() {} }, trashed);
    },
    failing: () => {
      readNpmCompileCache(npmDir);
      loadNpmLifecycleApi(path, npmDir);
    },
    'save-builds': ({ skip }, answer) => saveBuilds(new Set(skip)).then(answer),
    banner: (shown, answer) => {
      if (ui && planFinished && !job.foreground) {
        ui.close();
      }
      banner(shown, answer);
    },
    'plan-finished': async ({ ran }, answer) => {
      planFinished = true;
      if (buildCache && !buildsRead) {
        saveBuilds(trashed.locations);
      }
      if (ui && ran > 0) {
        ui.done(`Ran ${pluralCount(ran, 'script')}`);
      }
      f.disarmInterrupt();
      settled = await settleInstalledTree(h, f, { where, flat, trashed, buildsRead });
      if (isolatedTrees && buildCache) {
        await buildCache.renewOwnFiles(isolatedTrees);
      }
      f.saveLockfile(where);
      if (showsWarnings(f.output.loglevel)) {
        writeNpmWarnings(npmDir, f.lockfileWarnings(where), f.output.color);
      }
      if (runsRoot) {
        await buildsRead;
        answer();
      }
    },
    'dependencies-events': ({ events }) => {
      steps.events = events.length;
      steps.done = -1;
      if (ui) {
        ui.start('Running dependencies scripts', { total: events.length });
      }
    },
    'dependencies-event': ({ scriptEvent }) => {
      steps.done += 1;
      update({ done: steps.done, detail: scriptEvent });
    },
  };
  const runner = startScriptRunner({
    spawn,
    bin,
    env,
    job,
    handlers,
    shouldDieOnSignal: () => planFinished,
  });
  f.stopScripts = runner.stop;
  f.deferInterrupt = runner.deferSignal;
  const { heard, last, reason, thrown, interruptedSignal } = await runner.finished.catch(
    (err) => ({
      heard: true,
      last: null,
      thrown: err,
      interruptedSignal: null,
    }),
  );
  f.stopScripts = null;
  f.deferInterrupt = null;
  if (!heard) {
    useNpm(`run-scripts ${reason}`);
    return;
  }
  if (interruptedSignal !== null) {
    if (!planFinished) {
      f.disarmInterrupt();
      const rolledBack = rollbackPublishedTrees(
        spawnSync,
        bin,
        where,
        publishedTrees,
        parsed.command,
      );
      f.reportInterrupt(rolledBack);
    }
    try {
      process.kill(process.pid, interruptedSignal);
    } catch {
      process.exit(INTERRUPT_SIGNALS[interruptedSignal] || 1);
    }
    return;
  }
  if (!last || last.event === 'failed') {
    if (!planFinished) {
      f.disarmInterrupt();
      rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
    }
    const error = thrown || (await nativeFailure(h, where, last, reason));
    debugLog(`lifecycle script failed: ${error.message}`);
    await failWithNpm(h, f, error, last || {});
    return;
  }
  if (ui && steps.events !== undefined) {
    ui.done(`Ran ${pluralCount(steps.events, 'dependencies script')}`);
  }
  f.writeSummary(where, settled.added, { warnedByNpm: true, funding: settled.funding });
  f.warnUnreviewed(trashed.locations);
  await f.buildsPublished;
  markCleanFastPathCache();
  process.exitCode = 0;
}

async function nativeFailure(h, where, last, reason) {
  if (last && last.script) {
    return scriptError(last.script);
  }
  if (last && last.unreadableManifest) {
    try {
      await readRootPackage(h.npmDir, where);
    } catch (err) {
      return err;
    }
    return new Error(last.unreadableManifest);
  }
  return new Error(last ? last.message : `npm-reflink run-scripts ${reason}`);
}
