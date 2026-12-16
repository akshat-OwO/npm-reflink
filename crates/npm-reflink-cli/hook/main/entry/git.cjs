function attachGitFastPath(h) {
  const {
    fs,
    path,
    bin,
    ui,
    startGitSession,
    npmDir,
    npmVersion,
    parsed,
    probeGitSources,
    prefetchArgs,
    prefetchInGitSession,
    reportReasons,
  } = h;
  const treesAside = () => {
    const trees = [];
    const listeners = new Map();
    const stop = () => {
      for (const [event, listener] of listeners) {
        process.removeListener(event, listener);
      }
      listeners.clear();
    };
    const putBack = () => {
      stop();
      const moved = trees.splice(0);
      if (moved.length > 0) {
        putTreesBack(fs, moved);
        debugLog(`git prepare: put ${moved.length} node_modules back`);
      }
    };
    const arm = () => {
      for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
        const listener = () => {
          putBack();
          if (process.listenerCount(signal) === 0) {
            try {
              process.kill(process.pid, signal);
            } catch {
              process.exit(INTERRUPT_SIGNALS[signal]);
            }
          }
        };
        listeners.set(signal, listener);
        process.on(signal, listener);
      }
      const onExit = () => putBack();
      listeners.set('exit', onExit);
      process.on('exit', onExit);
    };
    return {
      move(dirs) {
        const moved = moveTreesAside(fs, path, dirs);
        if (moved.length > 0 && trees.length === 0) {
          arm();
        }
        trees.push(...moved);
        return moved.length;
      },
      putBack,
      discard() {
        stop();
        discardTrees(fs, path, trees.splice(0), bin);
      },
    };
  };

  const gitFastPath = async (first) => {
    const aside = treesAside();
    let outcome;
    try {
      outcome = await gitSessionFastPath(first, aside);
      return outcome;
    } finally {
      try {
        if (outcome && outcome.result && outcome.result.status === 'done') {
          aside.discard();
        } else {
          aside.putBack();
        }
      } catch (err) {
        debugLog(`git prepare: could not settle node_modules moved aside (${err && err.message})`);
      }
    }
  };

  const gitSessionFastPath = async (first, aside) => {
    if (!Array.isArray(first.gitNodes) || first.gitNodes.length === 0) {
      return { fallback: 'status=git without Git dependencies' };
    }
    const keysStart = Date.now();
    if (ui) {
      ui.start('Checking store');
    }
    const session = startGitSession();
    try {
      const [loaded, opening] = await Promise.all([
        loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command }).then(
          (ctx) => ({ ctx }),
          (err) => ({ err }),
        ),
        session.next(),
      ]);
      if (loaded.err) {
        return {
          fallback: `git-key: npm config unavailable (${loaded.err && loaded.err.message})`,
        };
      }
      const { ctx } = loaded;
      if (!opening.result) {
        return { fallback: opening.error };
      }
      if (opening.result.status !== 'git') {
        return await finishGitSession(session, opening, [], ctx);
      }
      const nodes = Array.isArray(opening.result.gitNodes) ? opening.result.gitNodes : [];
      if (nodes.length === 0) {
        return { fallback: 'status=git without Git dependencies' };
      }
      const keys = { nodes: {} };
      const fetchers = new Map();
      const warnings = [];
      for (const node of nodes) {
        let fetcher;
        try {
          fetcher = ctx.getFetcher(`${node.name}@${node.resolved}`, {
            ...ctx.opts,
            resolved: node.resolved,
            integrity: null,
            _isRoot: Boolean(node.rootDependency),
          });
        } catch (err) {
          return { fallback: `git-key: ${node.location}: ${err && (err.code || err.message)}` };
        }
        const facts = gitFetchFacts(ctx.pacote, fetcher, ctx.env, ctx.canTellSource);
        const config = facts.cacheable ? gitChildConfig(ctx.captured, fetcher, ctx.env) : null;
        if (!config) {
          return { fallback: `git-key: ${node.location} has no Git Memo key` };
        }
        keys.nodes[node.location] = {
          key: {
            ...keyToolchain(npmVersion, ctx.env),
            resolved: node.resolved,
            ignoreScripts: Boolean(ctx.opts.ignoreScripts),
            config,
          },
          hosted: facts.hosted,
        };
        fetchers.set(node.location, { fetcher, tarballUrl: facts.tarballUrl });
        if (node.hasIntegrity) {
          warnings.push(`skipping integrity check for git dependency ${fetcher.spec.fetchSpec}`);
        }
      }
      debugLog(`git keys: ${nodes.length} in ${Date.now() - keysStart}ms`);
      session.send(keys);
      if (ui) {
        ui.start('Installing from store');
      }
      let res = await session.next();
      const counts = { downloaded: 0, prepared: 0 };
      while (
        res.result &&
        (res.result.status === 'git_probe' || res.result.status === 'prefetch')
      ) {
        if (res.result.status === 'git_probe') {
          const probes = Array.isArray(res.result.gitProbe) ? res.result.gitProbe : [];
          const probed = await probeGitSources(
            ctx,
            probes,
            fetchers,
            keys,
            prefetchArgs.length > 0,
          );
          if (probed.fallback) {
            return probed;
          }
        } else {
          const fetched = await prefetchInGitSession(
            ctx,
            res.result,
            nodes,
            fetchers,
            keys,
            aside,
          );
          if (fetched.fallback) {
            return fetched;
          }
          counts.downloaded += fetched.downloaded;
          counts.prepared += fetched.prepared;
        }
        session.send(keys);
        if (ui) {
          ui.start('Installing from store');
        }
        res = await session.next();
      }
      return await finishGitSession(session, res, warnings, ctx, counts);
    } finally {
      session.close();
    }
  };

  const finishGitSession = async (session, res, warnings, ctx, counts = {}) => {
    if (!res.result) {
      return { fallback: res.error };
    }
    const exited = await session.finish();
    if (exited.error) {
      return { fallback: exited.error };
    }
    debugLog(`git session: ${session.answered} answers from one fast-path run`);
    const { status } = res.result;
    if (status === 'done' || status === 'noop') {
      return {
        result: res.result,
        warnings,
        npmConfig: ctx,
        downloaded: counts.downloaded || 0,
        prepared: counts.prepared || 0,
      };
    }
    reportReasons(res.result);
    return { fallback: `status=${status} reason=${res.result.reason || 'unknown'}` };
  };
  Object.assign(h, { gitFastPath });
}
