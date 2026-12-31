function postResolveInstallsGit(tree, context) {
  const wanted = [...tree.inventory.values()].filter(
    (node) =>
      !node.isLink && isGitResolved(node.resolved) && !isOmittedPackage(node, context.options),
  );
  if (wanted.length === 0) {
    return false;
  }
  const skipped = packagesNotDownloaded(tree, context);
  return wanted.some((node) => !skipped.has(node));
}

function postResolveGitSession(x, arb, tree) {
  const { npmConfig, pacote, getFetcher, tarballFallsBack, ensureClonesTracked, npmVersion } = x;
  const ctx = {
    captured: npmConfig,
    env: process.env,
    opts: arb.options,
    pacote,
    getFetcher,
    fallsBack: tarballFallsBack,
    get canTellSource() {
      return ensureClonesTracked() && Boolean(tarballFallsBack);
    },
  };
  let asked = null;
  const preparing = new Set();
  const prepare = (memo, node) => {
    const outcome = prepareIntoGitMemo(memo, node)
      .catch((err) => err.message)
      .finally(() => preparing.delete(outcome));
    preparing.add(outcome);
    return outcome;
  };
  const keysFor = (nodes) => {
    const answer = gitSessionKeys(ctx, npmVersion, nodes, Date.now(), () => treeOrder(tree));
    if (answer.fallback) {
      return answer;
    }
    asked = { ...answer, nodes: new Map(nodes.map((node) => [node.location, node])) };
    for (const [location, { fetcher }] of asked.fetchers) {
      const node = asked.keys.nodes[location];
      if (node.hosted && x.probedSources.has(fetcher.resolved)) {
        node.source = x.probedSources.get(fetcher.resolved);
      }
    }
    return { keys: asked.keys };
  };
  const listed = (list) => (Array.isArray(list) ? list : []);
  const fetchMissing = async (answer, downloads) => {
    const requests = listed(answer.prefetch);
    const probes = listed(answer.gitProbe);
    const prepares = listed(answer.gitPrepare).map((req) => asked && asked.nodes.get(req.location));
    if (prepares.includes(undefined) || (!asked && prepares.length + probes.length > 0)) {
      return { fallback: 'status=prefetch with unknown Git dependencies' };
    }
    const failed = downloads.start(requests);
    if (failed) {
      return { fallback: failed };
    }
    const startedAt = Date.now();
    const memo = {
      ...asked,
      preparation: { getFetcher, Arborist: arb.constructor, clonedSpecs: x.clonedSpecs },
      opts: arb.options,
      worker: x.ensureClient(arb.options),
      probedSources: x.probedSources,
    };
    const outcomes = await Promise.all([
      downloads.stored(requests),
      probes.length > 0
        ? probeGitSources(x, ctx, { probes, ...asked, allowMissing: true }).then(
            (probed) => probed.fallback,
            (err) => `git probe failed (${err && err.message})`,
          )
        : null,
      ...prepares.map((node) => prepare(memo, node)),
    ]);
    debugLog(
      `post-resolve fast-path: ${requests.length} packages, ${prepares.length} Git prepared,` +
        ` ${probes.length} probed in ${Date.now() - startedAt}ms`,
    );
    const why = outcomes.find(Boolean);
    return why ? { fallback: why } : { keys: asked ? asked.keys : { nodes: {} } };
  };
  return {
    asks(answer) {
      return Boolean(answer) && ['git', 'git_probe', 'prefetch'].includes(answer.status);
    },
    async reply(answer, downloads) {
      if (answer.status === 'git') {
        return keysFor(listed(answer.gitNodes));
      }
      if (answer.status === 'prefetch') {
        return fetchMissing(answer, downloads);
      }
      const probes = listed(answer.gitProbe);
      if (!asked || probes.length === 0) {
        return { fallback: 'status=git_probe without Git dependencies' };
      }
      const allowMissing = Boolean(downloads && downloads.allowed);
      const probed = await probeGitSources(x, ctx, { probes, ...asked, allowMissing });
      return probed.fallback ? probed : { keys: asked.keys };
    },
    async leaveToNpm() {
      if (preparing.size > 0) {
        debugLog(`post-resolve fast-path: npm waits for ${preparing.size} Git preparations`);
        await Promise.all(preparing);
      }
    },
    warnings() {
      return asked ? asked.warnings : [];
    },
  };
}
