const GIVE_OWN_FILES_TIMEOUT_MS = 30 * 60_000;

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
