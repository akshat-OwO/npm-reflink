function patchArboristReify(x) {
  const {
    npmDir,
    fs,
    path,
    arboristLib,
    postResolve,
    isolateTreeOnce,
    treeNeedsNoIsolation,
    extractedIntegrity,
  } = x;
  const r = {};
  let Arborist;
  try {
    Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  } catch {
    return;
  }
  const proto = Arborist && Arborist.prototype;
  const originalReify = proto && proto.reify;
  if (typeof originalReify !== 'function' || originalReify.npmReflinkReifyHook) {
    return;
  }
  const originalLoadActual = proto && proto.loadActual;
  const linkedReifyPending = new WeakSet();
  const linkedActualPromises = new WeakMap();
  const rootLoaderCache = { loaded: false, Node: null, realpath: null, readPkg: null };
  r.linkedSkipSupport = null;

  if (typeof originalLoadActual === 'function' && !originalLoadActual.npmReflinkLoadActualHook) {
    const wrappedLoadActual = function npmReflinkLoadActual(loadOpts = {}) {
      if (!preparesAheadOfNpm()) {
        x.loadedArborist = this;
      }
      if (this.actualTree) {
        return Promise.resolve(this.actualTree);
      }
      const inflight = linkedActualPromises.get(this);
      if (inflight) {
        return inflight;
      }
      if (
        !linkedReifyPending.has(this) ||
        (loadOpts &&
          (loadOpts.root ||
            loadOpts.global ||
            loadOpts.forceActual ||
            loadOpts.filter ||
            loadOpts.transplantFilter))
      ) {
        return originalLoadActual.call(this, loadOpts);
      }
      linkedReifyPending.delete(this);
      const promise = (async () => {
        let root = null;
        let overrideErr = null;
        try {
          root = await loadRootOnlyActualTree(this, {
            fs,
            path,
            arboristLib,
            cache: rootLoaderCache,
          });
        } catch (err) {
          if (err && err.code === 'EOVERRIDE') {
            overrideErr = err;
          } else {
            debugLog(`linked loadActual skip fell back: ${err && err.message}`);
          }
        }
        if (overrideErr) {
          throw overrideErr;
        }
        if (root) {
          debugLog('linked loadActual skipped: unfiltered linked reify');
          return root;
        }
        return originalLoadActual.call(this, loadOpts);
      })();
      linkedActualPromises.set(this, promise);
      const clearInflight = () => {
        if (linkedActualPromises.get(this) === promise) {
          linkedActualPromises.delete(this);
        }
      };
      promise.then(clearInflight, clearInflight);
      return promise;
    };
    wrappedLoadActual.npmReflinkLoadActualHook = true;
    proto.loadActual = wrappedLoadActual;
  }

  const reifyNodeSym = Symbol.for('reifyNode');
  const originalReifyNode = proto && proto[reifyNodeSym];
  if (typeof originalReifyNode === 'function' && !originalReifyNode.npmReflinkReifyNodeHook) {
    const wrappedReifyNode = function npmReflinkReifyNode(node) {
      const res = originalReifyNode.call(this, node);
      if (
        this.options?.installStrategy === 'linked' &&
        Number.parseInt(x.npmVersion, 10) >= 11 &&
        node &&
        node.isStoreLink &&
        typeof node.path === 'string' &&
        res &&
        typeof res.then === 'function'
      ) {
        if (!x.pendingStoreLinks) {
          x.pendingStoreLinks = new Map();
        }
        const tracked = Promise.resolve(res).then(
          () => {},
          () => {},
        );
        x.pendingStoreLinks.set(node.path, tracked);
        tracked.finally(() => {
          if (x.pendingStoreLinks && x.pendingStoreLinks.get(node.path) === tracked) {
            x.pendingStoreLinks.delete(node.path);
          }
        });
      }
      return res;
    };
    wrappedReifyNode.npmReflinkReifyNodeHook = true;
    proto[reifyNodeSym] = wrappedReifyNode;
  }

  r.reifySource = undefined;
  const readReifySource = () => {
    if (r.reifySource === undefined) {
      try {
        r.reifySource = fs.readFileSync(path.join(arboristLib, 'arborist', 'reify.js'), 'utf8');
      } catch {
        r.reifySource = null;
      }
    }
    return r.reifySource;
  };

  r.postResolveTried = !postResolve;
  r.readReifySource = readReifySource;

  const reifyWithStore = async function npmReflinkReifyWithStore(options = {}) {
    extractedIntegrity.clear();
    const installed = await tryPostResolve(x, r, this, options);
    if (installed) {
      treeNeedsNoIsolation(this.path);
      return installed;
    }
    try {
      const opts = { ...this.options, ...options };
      const prefix = path.resolve((typeof this.path === 'string' && this.path) || process.cwd());
      const isDry = Boolean(opts.dryRun || opts.packageLockOnly || opts.global);
      if (!isDry) {
        await isolateTreeOnce(prefix, opts);
      }
    } catch (err) {
      debugLog(`isolate-tree before reify failed: ${err && err.message}`);
    }
    let skippedLinkedActual = false;
    if (
      arboristLib &&
      typeof originalLoadActual === 'function' &&
      canSkipLinkedLoadActual(this, options)
    ) {
      if (r.linkedSkipSupport === null) {
        try {
          const reifySource = fs.readFileSync(
            path.join(arboristLib, 'arborist', 'reify.js'),
            'utf8',
          );
          r.linkedSkipSupport = reifyIgnoresLinkedActualChildren(reifySource);
          if (!r.linkedSkipSupport) {
            debugLog('linked loadActual skip unavailable: unsupported reify.js');
          }
        } catch (err) {
          r.linkedSkipSupport = false;
          debugLog(`linked loadActual skip unavailable: ${err && err.message}`);
        }
      }
      if (r.linkedSkipSupport) {
        linkedReifyPending.add(this);
        skippedLinkedActual = true;
      }
    }
    x.activeArborist = this;
    try {
      const reified = await originalReify.call(this, options);
      await x.renewOwnFiles(this.path, { ...this.options, ...options });
      return reified;
    } finally {
      if (x.activeArborist === this) {
        x.activeArborist = null;
      }
      if (skippedLinkedActual) {
        linkedReifyPending.delete(this);
      }
    }
  };
  const wrappedReify = x.npmQuestions
    ? async function npmReflinkReify(options) {
        const saveAnswer = expectNpmAnswer(x, this.path);
        const reified = await reifyWithStore.call(this, options);
        await saveAnswer();
        return reified;
      }
    : reifyWithStore;
  wrappedReify.npmReflinkReifyHook = true;
  proto.reify = wrappedReify;
}
