async function tryPostResolve(x, r, arb, options) {
  const { readReifySource } = r;
  const {
    fs,
    path,
    resolveDownloading,
    resolveLookups,
    resolveInflight,
    npmDir,
    npmVersion,
    arboristLib,
  } = x;
  if (r.postResolveTried) {
    return null;
  }
  r.postResolveTried = true;
  const decline = (why) => {
    debugLog(`post-resolve fast-path: fallback: ${why}`);
    return null;
  };
  const early = postResolveOptionsDecline(arb, options);
  if (early) {
    return decline(early);
  }
  const opts = { ...arb.options, ...options };
  const linked = opts.installStrategy === 'linked';
  if (linked && !(readReifySource() || '').includes('#linkedIdealForAudit')) {
    return decline("this npm's linked reify");
  }
  const ci = process.env.npm_command === 'ci';
  let fresh = ci;
  try {
    if (!fs.lstatSync(path.join(arb.path, 'node_modules')).isDirectory()) {
      return decline('node_modules is not a folder');
    }
  } catch (err) {
    if (!err || err.code !== 'ENOENT') {
      return decline(`node_modules: ${err && err.message}`);
    }
    fresh = true;
  }

  const hiddenText = await readHiddenLockfile(fs, path, arb.path);
  const installed =
    hiddenText === null ? null : cleanHiddenLockfilePackages(hiddenText, arb.path, path);
  if (installed === null) {
    return decline("Hidden Lockfile needs npm's loader");
  }
  const { readsInstalledTree } = x.postResolve;
  const reading = readsInstalledTree ? startReadingInstalledTree(arb) : null;
  let tree;
  try {
    tree = await arb.buildIdealTree({ ...options, complete: false });
  } catch (err) {
    throw (await overrideErrorOfInstalledRoot(arb, err, { fs, path, arboristLib })) || err;
  }
  const rootScripts =
    tree && tree.package && isPlainJsonObject(tree.package.scripts) ? tree.package.scripts : null;
  if (
    !fresh &&
    hiddenText &&
    !opts.ignoreScripts &&
    Number.parseInt(npmVersion, 10) >= 12 &&
    rootScripts &&
    typeof rootScripts.preinstall === 'string' &&
    rootScripts.preinstall.length > 0
  ) {
    return decline('root preinstall on npm 12+');
  }
  const readInstalledTree = async (skips) => {
    try {
      if (!hasInstalledPackages(fs, path.join(arb.path, 'node_modules'))) {
        return {};
      }
      const context = { options: opts, skips, arboristLib, reading };
      return await postResolveInstalledTree(arb, tree, context);
    } catch (err) {
      return { why: `npm can't load the installed tree: ${err && err.message}` };
    }
  };
  const why_ = (why) => ({ why });
  const prepare = async () => {
    const why = postResolveTreeDecline(arb, tree, { ignoreScripts: Boolean(opts.ignoreScripts) });
    if (why) {
      return why_(why);
    }
    const platform = { arboristLib, options: opts, path, ci };
    let found = {};
    if (reading) {
      found = await readInstalledTree(postResolveSkips(tree, platform));
      if (!found.installedTree) {
        return why_(found.why || 'npm uses the Hidden Lockfile');
      }
    }
    let bundlers = linked
      ? { unloaded: [], loaded: [], fromBundles: [] }
      : postResolveBundlers(tree);
    if (!fresh && postResolveReplacesBundled(bundlers.loaded, { installed, options: opts })) {
      const context = { arboristLib, path, installed, options: opts };
      const refused = await postResolvePutBackBundled(arb, tree, context);
      if (refused) {
        return why_(refused);
      }
      bundlers = postResolveBundlers(tree);
      debugLog('post-resolve fast-path: npm put bundled packages back');
    }
    if (!fresh && bundlers.loaded.length > 0) {
      const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
      const rejected = postResolveRejectedInBundle(bundlers, {
        tree,
        installed,
        isDownloaded: (node) => !packagesNotDownloaded(tree, platform).has(node),
        legacyPeerDeps: Boolean(arb.legacyPeerDeps),
        npmVersion,
        npa: load('npm-package-arg'),
        semver: load('semver'),
      });
      if (rejected) {
        return why_(`bundled-version-rejected: ${rejected}`);
      }
    }
    if (!fresh && postResolveKeepInstalledBundles(bundlers, { tree, installed })) {
      bundlers = postResolveBundlers(tree);
    }
    const belowBundled = postResolveBelowBundled(bundlers, { installed, options: arb.options });
    const installedInBundles = await postResolveInstalledInBundles(arb, belowBundled, installed);
    const downloading = (node) => {
      const sha512 = pickSha512(node.integrity);
      return Boolean(sha512 && resolveDownloading.has(sha512));
    };
    const lookups = [];
    for (const node of tree.inventory.values()) {
      const sha512 = pickSha512(node.integrity);
      const lookup = sha512 && resolveLookups.get(sha512);
      if (lookup) {
        lookups.push(lookup);
      }
    }
    await Promise.all(lookups);
    const downloadOf = (node) => resolveInflight.get(pickSha512(node.integrity));
    const downloads = [...tree.inventory.values()].filter(downloading);
    const installsGit = postResolveInstallsGit(tree, platform);
    const awaited = fresh ? postResolveAwaitedFirst(downloads, arb.options) : downloads;
    if (awaited.length > 0) {
      debugLog(`post-resolve fast-path: waiting for ${awaited.length} downloads`);
      await Promise.all(awaited.map(downloadOf));
    }
    const pending = new Map(
      downloads
        .filter(downloading)
        .map((node) => [pickSha512(node.integrity), downloadOf(node)]),
    );

    let format = tree.package[Symbol.for('indent')];
    if (format === undefined) {
      format = '  ';
    }
    const saveFormat =
      arb.options.formatPackageLock && format ? format : arb.options.formatPackageLock;
    const unsaved = (options.save === false || ci) && !linked ? tree.meta.data : null;
    const builtWithGyp = manifestsBuiltWithGyp(tree, opts);
    let lockJson;
    try {
      if (unsaved) {
        tree.meta.data = { ...unsaved };
      }
      const serialize = () => tree.meta.toString({ format: saveFormat });
      lockJson = withInstallScriptMarks(builtWithGyp, serialize);
    } catch (err) {
      return why_(`lockfile: ${err && err.message}`);
    } finally {
      if (unsaved) {
        tree.meta.data = unsaved;
      }
    }
    const hasBundlers =
      bundlers.unloaded.length > 0 || bundlers.loaded.length > 0 || bundlers.fromBundles.length > 0;
    const [major, minor, patch] = String(npmVersion || '')
      .split('.')
      .map((part) => Number.parseInt(part, 10));
    const depthWalk =
      Number.isFinite(major) &&
      (major < 11 || (major === 11 && (minor < 6 || (minor === 6 && patch < 3))));
    const facts = postResolveTreeFacts(tree, {
      linked,
      includeDepOrder: !linked && hasBundlers && depthWalk,
      actualTree: arb.actualTree,
      installed: fresh ? null : installed,
      arboristLib,
      options: opts,
      path,
    });
    if (unsaved) {
      const root = {};
      for (const [k, v] of Object.entries(unsaved)) {
        if (
          v !== undefined &&
          k !== 'packages' &&
          k !== 'dependencies' &&
          k !== 'lockfileVersion' &&
          k !== 'requires'
        ) {
          root[k] = v;
        }
      }
      facts.unsavedRoot = root;
    }
    let normalizeBin = null;
    if (!linked && opts.binLinks !== false) {
      try {
        const binLinksDir = path.dirname(require.resolve('bin-links', { paths: [npmDir] }));
        normalizeBin = require(
          require.resolve('npm-normalize-package-bin', { paths: [binLinksDir] }),
        );
      } catch (err) {
        return why_(`bin-links: ${err && err.message}`);
      }
    }
    let audit = null;
    let AuditReport = null;
    if (arb.options.audit !== false) {
      try {
        AuditReport = require(path.join(arboristLib, 'audit-report.js'));
        if (bundlers.unloaded.length === 0) {
          audit = AuditReport.load(tree, { ...arb.options });
          audit.catch(() => {});
        }
      } catch (err) {
        return why_(`audit: ${err && err.message}`);
      }
    }
    return {
      facts,
      lockJson,
      saveFormat,
      builtWithGyp,
      audit,
      AuditReport,
      bundlers,
      belowBundled,
      installedInBundles,
      normalizeBin,
      pending,
      installsGit,
      installedTree: found.installedTree,
    };
  };
  let prepared;
  try {
    prepared = await prepare();
  } catch (err) {
    return decline(`unexpected error (${err && err.message})`);
  }
  if (prepared.why) {
    return decline(prepared.why);
  }
  const {
    facts,
    lockJson,
    saveFormat,
    builtWithGyp,
    AuditReport,
    bundlers,
    belowBundled,
    installedInBundles,
    normalizeBin,
    pending,
    installsGit,
    installedTree,
  } = prepared;
  let { audit } = prepared;
  if (installedTree) {
    facts.installedTree = installedTree;
  }
  const declineAfterAudit = (why) => {
    if (audit) {
      handOffQuickAudit(require(path.join(arboristLib, 'audit-report.js')), tree, audit);
    }
    return decline(why);
  };
  x.npmLockfile = lockJson;
  const foretold = postResolveForetold(x, { root: arb.path, lockJson, facts });
  const startGit = () => (installsGit && !foretold ? postResolveGitSession(x, arb, tree) : null);
  const downloads = postResolveDownloads(x, arb, pending, fresh);
  const run = () =>
    runPostResolveDownloading(
      x,
      r,
      `${lockJson}\0${JSON.stringify(facts)}`,
      { downloads, fresh },
      git,
    );
  const hasNoBundlers = Object.values(bundlers).every((found) => found.length === 0);
  const readsTree = !fresh && !linked && !foretold && !installedTree && hasNoBundlers;
  const addInstalledTree = async () => {
    const read = await readInstalledTree(facts);
    facts.installedTree = read.installedTree;
    return read.why;
  };
  if (readsTree && lacksCurrentHiddenLockfile(hiddenText)) {
    const why = await addInstalledTree();
    if (why) {
      return declineAfterAudit(why);
    }
  }
  let git = startGit();
  let answer = foretold ? { result: foretold } : await run();
  if (readsTree && !facts.installedTree && postResolveNeedsInstalledTree(answer.result)) {
    const why = await addInstalledTree();
    if (why) {
      return declineAfterAudit(why);
    }
    if (facts.installedTree) {
      git = startGit();
      answer = await run();
    }
  }
  if (answer.result && answer.result.reason === 'shared-files') {
    if (await x.giveOwnFilesOnce(arb.path, opts)) {
      git = startGit();
      answer = await run();
    }
  }
  if (answer.result && answer.result.status === 'fetch_bundles') {
    try {
      facts.bundleIntegrities = await fetchBundleCopies(x, opts, answer.result.bundleSpecs);
    } catch (err) {
      return declineAfterAudit(`bundle fetch: ${err && err.message}`);
    }
    git = startGit();
    answer = await run();
  }
  if (answer.unsettled) {
    const err = new Error(
      `npm-reflink: the Fast-Path Install stopped while it updated` +
        ` node_modules (${answer.unsettled}). Run the install` +
        ` again.`,
    );
    err.code = 'ENPMREFLINK';
    throw err;
  }
  if (answer.error) {
    return declineAfterAudit(answer.error);
  }
  const result = answer.result;
  if (result.status !== 'done' && result.status !== 'noop') {
    return declineAfterAudit(`status=${result.status} reason=${result.reason || 'unknown'}`);
  }
  const count = (n) => (typeof n === 'number' && n >= 0 ? n : 0);
  debugLog(
    `post-resolve fast-path: status=${result.status}` +
      ` added=${count(result.added)} changed=${count(result.changed)}` +
      ` removed=${count(result.removed)}`,
  );
  notePostResolveInstall();

  const warn = (...args) => {
    require(require.resolve('proc-log', { paths: [npmDir] })).log.warn(...args);
  };
  const warnings = [
    ...unpackWarnings(git ? git.warnings() : [], resultDeprecations(result)),
    ...packWarningsOf(result),
  ];
  for (const args of warnings) {
    warn(...args);
  }
  const binsChanged = normalizeBin ? postResolveNormalizeBins(result, tree, normalizeBin) : false;
  const gypMarked = postResolveMarkGyp(result, tree);
  addGypInstallScripts(builtWithGyp);
  const bundlesPruned = postResolveDropBelowBundled({
    belowBundled,
    installed,
    installedInBundles,
    result,
  });
  const fetchedBundled = postResolveFetchedBundled(bundlers.loaded, result);
  const manifestsReplaced =
    fetchedBundled.length > 0 &&
    postResolveUseInstalledManifests(
      fetchedBundled,
      cleanHiddenLockfilePackages(await readHiddenLockfile(fs, path, arb.path), arb.path, path),
    );
  const calcDepFlags = (...args) =>
    require(path.join(arboristLib, 'calc-dep-flags.js'))(...args);
  const isOnDisk = (node) => fs.existsSync(path.join(node.path, 'package.json'));
  const placed = postResolvePlaced(result);
  const isPlaced = (bundler) => placed.has(postResolveLocation(bundler));
  const orderIndex = Array.isArray(facts.bundleOrder)
    ? new Map(facts.bundleOrder.map((location, index) => [location, index]))
    : null;
  const keptRead = postResolveReadBundles({
    bundlers: bundlers.loaded.filter((bundler) => !isPlaced(bundler)),
    result,
    installed,
  });
  const omittedBeforeBundles = omittedPackages(tree, arb.options);
  const skippedBundlers = isPlainJsonObject(result.skippedBundlers) ? result.skippedBundlers : {};
  const bundlesApplied = await postResolveApplyBundles({
    fs,
    arb,
    tree,
    bundlers,
    skipped: skippedBundlers,
    result,
    orderIndex,
    isOnDisk,
    calcDepFlags,
  });
  const shadowsChanged = postResolveDropShadowed(bundlers, skippedBundlers, result);
  if (
    AuditReport &&
    (bundlers.unloaded.length > 0 || bundlesApplied.skippedChanged || shadowsChanged)
  ) {
    audit = AuditReport.load(tree, { ...arb.options });
  }
  const treeChanged =
    binsChanged ||
    gypMarked ||
    bundlesPruned ||
    manifestsReplaced ||
    shadowsChanged ||
    keptRead ||
    bundlesApplied.changed ||
    bundlesApplied.unloadedCount > 0;
  const usePackageLock =
    typeof arb[Symbol.for('usePackageLock')] === 'boolean'
      ? arb[Symbol.for('usePackageLock')]
      : arb.options.usePackageLock;
  if (tree.meta.yarnLock) {
    tree.meta.yarnLock = null;
    warn(...YARN_LOCK_WARNING);
  }
  if (options.save !== false && usePackageLock) {
    await saveLockfileText(tree.meta, { format: saveFormat }, treeChanged ? null : lockJson);
  }
  arb.diff = postResolveDiff(result, tree);
  arb.auditReport = audit ? await audit : null;
  postResolveDetachAbsent(tree, {
    skipped: npmMarksSkipped(tree)
      ? packagesMarkedSkipped(tree)
      : packagesAt(tree, result.skipped || []),
    omitted: omittedBeforeBundles,
    options: arb.options,
    reifySource: readReifySource(),
  });
  arb.actualTree = tree;
  arb.idealTree = null;
  return arb.actualTree;
}
