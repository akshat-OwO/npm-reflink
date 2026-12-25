const GIVE_OWN_FILES_TIMEOUT_MS = 30 * 60_000;
const FIRST_NPM_MAJOR_IGNORING_PREPARE = 11;
const LINK_LIFECYCLE_EVENTS = ['preinstall', 'install', 'postinstall', 'prepare'];

function warnSharedFiles(message) {
  process.emit('log', 'warn', 'npm-reflink', stripControl(message));
}

function attachOwnFiles(x) {
  const { path } = x;
  const given = new Map();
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
    if (!res || !res.ok) {
      throw new Error((res && res.error) || 'the npm-reflink worker stopped');
    }
    return res;
  };
  const give = async (prefix, opts) => {
    try {
      const checked = await ask({ op: 'own-files', step: 'check' }, prefix, opts);
      if (checked.done) {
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
    if (!trees.includes(path.relative(prefix, modules)) && x.fs.existsSync(modules)) {
      await x.giveOwnFilesOnce(folder, opts);
    }
  };
  const linksByTree = new WeakMap();
  const linksOf = (tree) => {
    if (!tree || !tree.inventory) {
      return [];
    }
    if (!linksByTree.has(tree)) {
      const links = [...tree.inventory.values()].filter((node) => node.isLink && !node.isStoreLink);
      linksByTree.set(tree, links);
    }
    return linksByTree.get(tree);
  };
  const runsScripts = (arb, link, ignoreScripts) => {
    const options = arb.options || {};
    const { filterSet } = arb.diff || {};
    const omit = new Set(Array.isArray(options.omit) ? options.omit : []);
    if (
      (filterSet && filterSet.size > 0 && !filterSet.has(link)) ||
      link.inert ||
      (omit.size > 0 && typeof link.shouldOmit === 'function' && link.shouldOmit(omit))
    ) {
      return false;
    }
    const pkg = link.target.package || {};
    const scripts = pkg.scripts || {};
    if (ignoreScripts) {
      return Boolean(scripts.prepare);
    }
    if (
      !LINK_LIFECYCLE_EVENTS.some((event) => scripts[event]) &&
      (pkg.gypfile === false || !x.fs.existsSync(path.join(link.target.path, 'binding.gyp')))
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
    if (!answers.has(arb.diff)) {
      const runs = linksOf(arb.idealTree).some((link) => runsScripts(arb, link, ignoreScripts));
      answers.set(arb.diff, runs);
    }
    return answers.get(arb.diff);
  };
  x.isScriptOfLink = ({ event, path: folder }, ignoreScripts) => {
    if (!LINK_LIFECYCLE_EVENTS.includes(event) || typeof folder !== 'string') {
      return false;
    }
    const { idealTree } = x.activeArborist || {};
    const { actualTree } = x.loadedArborist || {};
    return linksOf(idealTree || actualTree).some(
      (link) =>
        (ignoreScripts || !link.isWorkspace) &&
        path.resolve(link.target.path) === path.resolve(folder),
    );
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
