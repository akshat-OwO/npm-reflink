function startResolutionPrefetch(ctx, arb, options) {
  const p = createPrefetchPackuments(ctx, arb, options);
  if (!p) {
    return null;
  }
  attachPrefetchWalk(p);
  attachPrefetchTarballs(p);
  const {
    opts,
    ci,
    fs,
    path,
    root,
    deps,
    queueLockedTarballs,
    queueTarball,
    queueHeldTarballs,
    walk,
    resolveEdge,
    packumentAbort,
    running,
    queue,
    startTarball,
    packuments,
    stats,
    local,
    tally,
    startedAt,
    tarballs,
    shared,
    inner,
  } = p;
  let lockSeeded;
  const lockSeeding = new Promise((resolve) => {
    lockSeeded = resolve;
  });

  (async () => {
    const rm = new Set(Array.isArray(opts.rm) ? opts.rm : []);
    let pkg = null;
    if (!opts.global) {
      try {
        pkg = JSON.parse(await fs.promises.readFile(path.join(root, 'package.json'), 'utf8'));
      } catch {
        pkg = null;
      }
    }
    if (pkg && typeof pkg === 'object') {
      p.overrides = rootOverrides(deps.npa, pkg);
      p.urlOverrides = urlOverrides(deps.npa, pkg);
      const lock = await readLockedPackages(fs, path, root);
      p.locked = lock ? lock.packages : null;
      await queueLockedTarballs(lock);
      lockSeeded();
      let workspaces = new Map();
      if (pkg.workspaces) {
        try {
          workspaces = await deps.mapWorkspaces({ cwd: root, pkg });
        } catch {
          workspaces = new Map();
        }
      }
      p.workspaceNames = new Set(workspaces.keys());
      if (p.settled) {
        return;
      }
      const rootPkg = { ...pkg };
      for (const field of DEP_FIELDS) {
        if (rootPkg[field] && rm.size) {
          rootPkg[field] = Object.fromEntries(
            Object.entries(rootPkg[field]).filter(([name]) => !rm.has(name)),
          );
        }
      }
      walk(rootPkg, DEP_ALL, '', true);
      for (const dir of workspaces.values()) {
        let wsPkg;
        try {
          wsPkg = JSON.parse(await fs.promises.readFile(path.join(dir, 'package.json'), 'utf8'));
        } catch {
          continue;
        }
        const location = path.relative(root, dir).split(path.sep).join('/');
        walk(wsPkg, DEP_ALL, location, true);
      }
    }
    for (const raw of Array.isArray(opts.add) ? opts.add : []) {
      let parsed;
      try {
        parsed = deps.npa(String(raw), root);
      } catch {
        continue;
      }
      if (parsed.name) {
        resolveEdge(parsed.name, parsed.rawSpec || '*', DEP_ALL, '').catch(() => {});
      }
    }
  })()
    .catch((err) => debugLog(`resolution prefetch: seeding failed (${err && err.message})`))
    .finally(() => lockSeeded());

  function queueBelowSkipped(tree) {
    if (!tarballs || !tree || !tree.inventory) {
      return;
    }
    const alreadyInstalled = (node) => {
      if (ci) {
        return false;
      }
      try {
        const manifest = fs.readFileSync(path.join(node.path, 'package.json'), 'utf8');
        return JSON.parse(manifest).version === node.version;
      } catch {
        return false;
      }
    };
    try {
      const { arboristLib } = ctx;
      const skipped = packagesNotDownloaded(tree, { arboristLib, options: opts, path, ci });
      for (const node of installedOnlyBelowSkipped(skipped, opts, ci)) {
        if (/^https?:/.test(node.resolved || '') && !alreadyInstalled(node)) {
          queueTarball(
            node.packageName,
            node.resolved,
            pickSha512(node.integrity),
            () => node.isRegistryDependency,
          );
        }
      }
    } catch (err) {
      debugLog(`resolution prefetch: skipped packages: ${err && err.message}`);
    }
  }

  function settle(tree) {
    if (p.settled) {
      return;
    }
    queueBelowSkipped(tree);
    queueHeldTarballs(tree);
    p.settled = true;
    packumentAbort.abort();
    const needed = new Set();
    if (tree && tree.inventory && typeof tree.inventory.values === 'function') {
      for (const node of tree.inventory.values()) {
        const sha512 = node && pickSha512(node.integrity);
        if (sha512) {
          needed.add(sha512);
        }
      }
    }
    let kept = 0;
    let cancelled = 0;
    for (const [integrity, abort] of running) {
      if (needed.has(integrity)) {
        kept += 1;
      } else {
        cancelled += 1;
        abort.abort();
      }
    }
    const waiting = queue.splice(0).filter((job) => needed.has(job.integrity));
    for (const job of waiting) {
      startTarball(job);
    }
    packuments.clear();
    stats.resolvePackuments += local.fetched;
    stats.resolveVersions += local.versions;
    debugLog(
      `resolution prefetch: ${local.fetched}/${local.packuments}` +
        ` packuments (${local.failed} failed` +
          `${local.dropped ? `, ` +
          `${local.dropped} not kept in memory` : ''}` +
        `${local.adopted ? `, ${local.adopted} joined from Arborist` : ''}` +
        `), Arborist read ${local.served} from it, ${local.versions}` +
        ` versions walked, tarballs: ${tally.queued} queued, ${tally.stored}` +
        ` already stored, ${tally.downloaded} downloaded (${tally.streamed}` +
        ` streamed), ${kept} still downloading and ${waiting.length}` +
        ` starting for npm, ${cancelled} cancelled in ${Date.now() - startedAt}` +
        `ms`,
    );
    process.once('exit', () => {
      if (tally.queued) {
        debugLog(
          `resolution prefetch: tarballs finally ${tally.downloaded}` +
            ` downloaded (${tally.streamed} streamed), ${tally.cancelled}` +
            ` cancelled, ${tally.failed} failed`,
        );
      }
    });
  }

  debugLog(`resolution prefetch: started${tarballs ? '' : ' (packuments only)'}`);
  return {
    async run(build) {
      const target = arb.options;
      target.packumentCache = shared;
      let tree = null;
      try {
        tree = await build();
        if (process.env.NPM_REFLINK_RESOLVE_PREFETCH_DRAIN === '1') {
          while (p.packumentsInFlight > 0 || queue.length > 0 || running.size > 0) {
            await new Promise((resolve) => setTimeout(resolve, 20));
          }
        }
        return tree;
      } finally {
        if (target.packumentCache === shared) {
          target.packumentCache = inner;
        }
        if (tree) {
          await lockSeeding;
        }
        settle(tree);
      }
    },
  };
}
