const GIVE_OWN_FILES_TIMEOUT_MS = 30 * 60_000;
const FIRST_NPM_MAJOR_IGNORING_PREPARE = 11;
const LINK_LIFECYCLE_EVENTS = ['preinstall', 'install', 'postinstall', 'prepare'];

function warnSharedFiles(message) {
  process.emit('log', 'warn', 'npm-reflink', stripControl(message));
}

function attachOwnFiles(x) {
  const { path, fs } = x;
  const given = new Map();
  const wholeTreePrefixes = new Set();
  const interruptedTrees = new Set();
  const isolatedScriptDirs = new Set();
  const scriptChains = new Map();
  const ask = async (request, prefix, opts, local = {}) => {
    const client = x.ensureClient(opts);
    const res = client.dead
      ? null
      : await client.request(
          {
            ...request,
            cwd: prefix,
            umask: typeof opts.umask === 'number' ? opts.umask : undefined,
          },
          local,
        );
    if (!res && request.step !== 'renew') {
      interruptedTrees.add(prefix);
    }
    for (const { folder, path: place, inTrash } of (res && res.kept) || []) {
      warnSharedFiles(
        `${folder} changed while npm-reflink replaced its files, and the changed folder` +
          ` couldn't be put back. It is now ${place}` +
          (inTrash
            ? '. This is a temporary folder: copy it elsewhere now, before you run' +
              ' `npm-reflink gc`, which deletes it once it is an hour old'
            : ''),
      );
    }
    if (!res || !res.ok) {
      throw new Error((res && res.error) || 'the npm-reflink worker stopped');
    }
    return res;
  };
  const give = async (prefix, opts) => {
    try {
      const checked = await ask({ op: 'own-files', step: 'check' }, prefix, opts);
      if (checked.done) {
        wholeTreePrefixes.add(prefix);
        return checked.trees;
      }
      if (checked.shared > 0) {
        warnSharedFiles(
          'NPM_REFLINK_HARDLINKS=0: this node_modules shares files with other folders, such as' +
            ' the npm-reflink store. Giving every file its own copy; this happens once.',
        );
      }
      const res = await ask({ op: 'own-files', step: 'give' }, prefix, opts, {
        timeoutMs: GIVE_OWN_FILES_TIMEOUT_MS,
      });
      debugLog(`own files: copied ${res.given} files in ${prefix}`);
      wholeTreePrefixes.add(prefix);
      return checked.trees;
    } catch (err) {
      warnSharedFiles(
        'NPM_REFLINK_HARDLINKS=0: files in this node_modules may still be shared with other' +
          ` folders, such as the npm-reflink store: ${err && err.message}`,
      );
      return null;
    }
  };
  const giveBeforeScripts = async (prefix, opts) => {
    try {
      const res = await ask({ op: 'isolate-tree' }, prefix, opts, {
        timeoutMs: GIVE_OWN_FILES_TIMEOUT_MS,
      });
      wholeTreePrefixes.add(prefix);
      return res.trees || null;
    } catch (err) {
      debugLog(`own files: some may still be shared: ${err && err.message}`);
      return null;
    }
  };
  x.giveOwnFilesOnce = (prefix, opts) => {
    const root = path.resolve(prefix);
    if (!given.has(root)) {
      const hardlinksOff = process.env.NPM_REFLINK_HARDLINKS === '0';
      given.set(root, hardlinksOff ? give(root, opts) : giveBeforeScripts(root, opts));
    }
    return given.get(root);
  };
  x.giveOwnFilesToLink = async (prefix, folder, opts) => {
    const trees = (await x.giveOwnFilesOnce(prefix, opts)) || [];
    const modules = path.join(folder, 'node_modules');
    const rel = path.relative(prefix, modules).split(path.sep).join('/');
    if (!trees.includes(rel) && fs.existsSync(modules)) {
      await x.giveOwnFilesOnce(folder, opts);
    }
  };
  const linksByTree = new WeakMap();
  const linksOf = (tree, diff) => {
    if (!tree || !tree.inventory) {
      return [];
    }
    const cached = linksByTree.get(tree);
    if (cached && cached.diff === diff) {
      return cached.links;
    }
    const links = [...tree.inventory.values()].filter(
      (node) => node && node.isLink && !node.isStoreLink,
    );
    linksByTree.set(tree, { diff, links });
    return links;
  };
  const hasTarget = (link) => typeof link.target?.path === 'string';
  const runsScripts = (arb, link, ignoreScripts) => {
    const options = arb.options || {};
    const { filterSet } = arb.diff || {};
    const omit = new Set(Array.isArray(options.omit) ? options.omit : []);
    if (
      !hasTarget(link) ||
      (filterSet && filterSet.size > 0 && !filterSet.has(link)) ||
      link.inert
    ) {
      return false;
    }
    const omitted =
      omit.size > 0 &&
      (arb.diff.omit && !arb.diff.omitted
        ? typeof link.shouldOmit === 'function' && link.shouldOmit(omit)
        : typeof link.target.shouldOmit === 'function' && link.target.shouldOmit(omit));
    if (omitted) {
      return false;
    }
    const pkg = link.target.package || {};
    const scripts = pkg.scripts || {};
    if (ignoreScripts) {
      return Boolean(scripts.prepare);
    }
    if (
      !LINK_LIFECYCLE_EVENTS.some((event) => scripts[event]) &&
      (pkg.gypfile === false || !fs.existsSync(path.join(link.target.path, 'binding.gyp')))
    ) {
      return false;
    }
    const gate = x.scriptGate();
    return !gate || gate(link, options);
  };
  const answers = new WeakMap();
  x.runsLinkScripts = (ignoreScripts) => {
    const arb = x.activeArborist;
    if (
      !arb ||
      !arb.diff ||
      (ignoreScripts &&
        (arb.options.binLinks === false ||
          Number.parseInt(x.npmVersion, 10) >= FIRST_NPM_MAJOR_IGNORING_PREPARE))
    ) {
      return false;
    }
    let cached = answers.get(arb.diff);
    if (!cached) {
      cached = Object.create(null);
      answers.set(arb.diff, cached);
    }
    const key = ignoreScripts ? 'ignored' : 'normal';
    if (cached[key] === undefined) {
      cached[key] = linksOf(arb.idealTree, arb.diff).some((link) =>
        runsScripts(arb, link, ignoreScripts),
      );
    }
    return cached[key];
  };
  x.isScriptOfLink = ({ event, path: folder }, ignoreScripts) => {
    if (
      (ignoreScripts ? event !== 'prepare' : !LINK_LIFECYCLE_EVENTS.includes(event)) ||
      typeof folder !== 'string'
    ) {
      return false;
    }
    const { idealTree, diff } = x.activeArborist || {};
    const { actualTree } = x.loadedArborist || {};
    const resolvedFolder = path.resolve(folder);
    return linksOf(idealTree || actualTree, diff).some(
      (link) =>
        hasTarget(link) &&
        (ignoreScripts || !link.isWorkspace) &&
        path.resolve(link.target.path) === resolvedFolder,
    );
  };
  x.projectIsolationInterrupted = (root, dir) =>
    interruptedTrees.has(root) &&
    !wholeTreePrefixes.has(root) &&
    !path.relative(root, dir).split(path.sep).includes('node_modules');
  x.linkIsolationInterrupted = (prefix, folder) =>
    [prefix, folder].some((dir) => {
      const root = path.resolve(dir);
      return interruptedTrees.has(root) && !wholeTreePrefixes.has(root);
    });
  x.isolateForScripts = (prefix, dirs, opts) => {
    const root = path.resolve(prefix);
    if (wholeTreePrefixes.has(root)) {
      return Promise.resolve({ scope: 'whole-tree', isolatedDirs: 0, isolatedFiles: 0 });
    }
    const candidates = dirs
      .filter((dir) => typeof dir === 'string' && dir.length > 0)
      .map((dir) => path.resolve(dir))
      .filter(
        (dir) => dir.split(path.sep).includes('node_modules') && !isolatedScriptDirs.has(dir),
      );
    if (candidates.length === 0) {
      return Promise.resolve({ scope: 'direct-dependencies', isolatedDirs: 0, isolatedFiles: 0 });
    }
    const prev = scriptChains.get(root) || Promise.resolve();
    const run = prev.catch(() => {}).then(async () => {
      if (given.has(root)) {
        await given.get(root);
      }
      if (wholeTreePrefixes.has(root)) {
        return { scope: 'whole-tree', isolatedDirs: 0, isolatedFiles: 0 };
      }
      const remaining = [...new Set(candidates)].filter(
        (dir) => !isolatedScriptDirs.has(dir) && fs.existsSync(dir),
      );
      if (remaining.length === 0) {
        return { scope: 'direct-dependencies', isolatedDirs: 0, isolatedFiles: 0 };
      }
      let cwd = root;
      let realCwd = null;
      const normalized = [];
      for (const dir of remaining) {
        if (dir.startsWith(`${cwd}${path.sep}`)) {
          normalized.push(dir);
          continue;
        }
        try {
          if (realCwd === null) {
            realCwd = fs.realpathSync(root);
          }
          cwd = realCwd;
          normalized.push(fs.realpathSync(dir));
        } catch {
          normalized.push(dir);
        }
      }
      const umask = typeof opts.umask === 'number' ? opts.umask : undefined;
      const wholeTreeRequired = hasDacOverride(fs) || process.env.NPM_REFLINK_HARDLINKS === '0';
      const localOpts =
        wholeTreeRequired && !process.env.NPM_REFLINK_WORKER_TIMEOUT_MS
          ? { timeoutMs: GIVE_OWN_FILES_TIMEOUT_MS }
          : {};
      const askIsolate = async (client, extra = {}) => {
        if (!client || client.dead) {
          return null;
        }
        return client.request(
          { op: 'isolate-for-scripts', cwd, dirs: normalized, umask, ...extra },
          localOpts,
        );
      };
      let res = await askIsolate(x.ensureClient(opts));
      if (!res && wholeTreeRequired) {
        const integrities =
          x.extractedIntegrity && x.extractedIntegrity.size > 0
            ? Object.fromEntries(x.extractedIntegrity)
            : undefined;
        const retryClient = createWorkerClient({
          spawn: x.spawn,
          fs,
          path,
          bin: x.bin,
          cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
        });
        res = await askIsolate(retryClient, integrities ? { integrities } : {});
      }
      if (!res) {
        if (wholeTreeRequired) {
          throw new Error('the npm-reflink worker stopped before whole-tree isolation');
        }
        const detached = detachScriptTargets(fs, path, cwd, normalized, umask);
        for (const dir of remaining) {
          isolatedScriptDirs.add(dir);
        }
        for (const dir of normalized) {
          isolatedScriptDirs.add(dir);
        }
        debugLog(
          `isolate-for-scripts fallback detached ${detached.files} files in` +
            ` ${detached.dirs} dirs`,
        );
        return {
          scope: 'direct-dependencies',
          isolatedDirs: detached.dirs,
          isolatedFiles: detached.files,
          trees: [],
        };
      }
      if (!res.ok) {
        throw new Error(res.error || 'the npm-reflink worker stopped');
      }
      if (res.scope === 'whole-tree') {
        wholeTreePrefixes.add(root);
        if (Array.isArray(res.trees) && res.trees.length > 0) {
          given.set(root, Promise.resolve(res.trees));
        }
      } else {
        for (const dir of remaining) {
          isolatedScriptDirs.add(dir);
        }
        for (const dir of normalized) {
          isolatedScriptDirs.add(dir);
        }
      }
      if (res.isolatedDirs > 0 || res.isolatedFiles > 0) {
        debugLog(
          `isolated hardlinked package before its scripts: ${normalized.join(', ')}` +
            ` (${res.scope})`,
        );
      }
      return res;
    });
    scriptChains.set(root, run);
    return run;
  };
  x.renewOwnFiles = async (prefix, opts) => {
    const trees = await given.get(path.resolve(prefix));
    if (!trees) {
      return;
    }
    try {
      await ask({ op: 'own-files', step: 'renew', trees }, path.resolve(prefix), opts);
    } catch (err) {
      debugLog(`own files: not recorded: ${err && err.message}`);
    }
  };
}
