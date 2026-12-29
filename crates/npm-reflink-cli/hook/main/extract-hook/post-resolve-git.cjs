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

function postResolveGitSession(x, arb) {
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
  const keysFor = (nodes) => {
    const answer = gitSessionKeys(ctx, npmVersion, nodes, Date.now());
    if (answer.fallback) {
      return answer;
    }
    asked = answer;
    for (const [location, { fetcher }] of asked.fetchers) {
      const node = asked.keys.nodes[location];
      if (node.hosted && x.probedSources.has(fetcher.resolved)) {
        node.source = x.probedSources.get(fetcher.resolved);
      }
    }
    return { keys: asked.keys };
  };
  return {
    asks(answer) {
      return Boolean(answer) && (answer.status === 'git' || answer.status === 'git_probe');
    },
    async reply(answer) {
      if (answer.status === 'git') {
        return keysFor(Array.isArray(answer.gitNodes) ? answer.gitNodes : []);
      }
      const probes = Array.isArray(answer.gitProbe) ? answer.gitProbe : [];
      if (!asked || probes.length === 0) {
        return { fallback: 'status=git_probe without Git dependencies' };
      }
      const probed = await probeGitSources(x, ctx, { probes, ...asked });
      return probed.fallback ? probed : { keys: asked.keys };
    },
    warnings() {
      return asked ? asked.warnings : [];
    },
  };
}
