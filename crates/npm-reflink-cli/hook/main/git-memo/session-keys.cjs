function isGitResolved(resolved) {
  return typeof resolved === 'string' && /^git(?:\+[a-z]+)?:\/\//.test(resolved);
}

function gitMemoKey({ npmVersion, env, resolved, ignoreScripts, config }) {
  return {
    ...keyToolchain(npmVersion, env),
    resolved,
    ignoreScripts: Boolean(ignoreScripts),
    config,
  };
}

function inNpmUnpackOrder(a, b) {
  const [from, to] = [a, b].map((node) => node.location.split(/(?:^|\/)node_modules\//));
  const at = from.findIndex((name, i) => name !== to[i]);
  if (at === -1 || at >= to.length) {
    return from.length - to.length;
  }
  return to[at].localeCompare(from[at], 'en');
}

function gitSessionKeys(ctx, npmVersion, nodes, startedAt) {
  const keys = { nodes: {} };
  const fetchers = new Map();
  const unchecked = [];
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
      key: gitMemoKey({
        npmVersion,
        env: ctx.env,
        resolved: node.resolved,
        ignoreScripts: ctx.opts.ignoreScripts,
        config,
      }),
      hosted: facts.hosted,
    };
    fetchers.set(node.location, { fetcher, tarballUrl: facts.tarballUrl });
    if (node.hasIntegrity) {
      unchecked.push({ location: node.location, spec: fetcher.spec.fetchSpec });
    }
  }
  const warnings = unchecked
    .sort(inNpmUnpackOrder)
    .map(({ spec }) => `skipping integrity check for git dependency ${spec}`);
  debugLog(`git keys: ${nodes.length} in ${Date.now() - startedAt}ms`);
  return { keys, fetchers, warnings };
}

async function probeGitSources(
  { fs, path, probedSources },
  ctx,
  { probes, fetchers, keys, allowMissing = false },
) {
  const probeStart = Date.now();
  const answers = await Promise.all(
    probes.map(async (probe) => {
      const known = fetchers.get(probe.location);
      const source = known
        ? await probeHostedTarball(
            { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack },
            known.fetcher,
            known.tarballUrl,
          )
        : null;
      if (known && source) {
        probedSources.set(known.fetcher.resolved, source);
      }
      return { probe, source };
    }),
  );
  debugLog(`git probes: ${probes.length} in ${Date.now() - probeStart}ms`);
  for (const { probe, source } of answers) {
    if (!source) {
      return { fallback: `git probe failed for ${probe.location}` };
    }
    const recorded = Array.isArray(probe.sources) && probe.sources.includes(source);
    if (!recorded && !allowMissing) {
      return { fallback: `git-miss: no record of the ${source} for ${probe.location}` };
    }
    keys.nodes[probe.location].source = source;
  }
  return {};
}
