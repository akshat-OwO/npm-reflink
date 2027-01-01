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

function withFoldersAbove(location) {
  const [folder, ...names] = location.split(/(?:^|\/)node_modules\//);
  const steps = [folder];
  for (const name of names) {
    const above = steps.at(-1);
    steps.push(`${above}${above && '/'}node_modules/${name}`);
  }
  return steps;
}

const isInRootModules = ([folder, ...packages]) => folder === '' && packages.length === 1;

function inNpmUnpackOrder(nodes, siblingOrder) {
  if (nodes.length < 2) {
    return nodes;
  }
  const places = new Map(siblingOrder().map((location, i) => [location, i]));
  const placeOf = (location) => places.get(location) ?? -1;
  return nodes
    .map((node) => ({ node, steps: withFoldersAbove(node.location) }))
    .sort(({ steps: a }, { steps: b }) => {
      if (isInRootModules(a) !== isInRootModules(b)) {
        return isInRootModules(a) ? -1 : 1;
      }
      const at = a.findIndex((step, i) => step !== b[i]);
      return at === -1 || at >= b.length
        ? a.length - b.length
        : placeOf(b[at]) - placeOf(a[at]);
    })
    .map(({ node }) => node);
}

function lockfileOrder(fs, path, root, npmVersion) {
  const readsShrinkwrap = Number.parseInt(npmVersion, 10) < 12;
  const files = [...(readsShrinkwrap ? ['npm-shrinkwrap.json'] : []), 'package-lock.json'];
  const file = files.map((name) => path.join(root, name)).find((name) => fs.existsSync(name));
  try {
    return Object.keys(JSON.parse(fs.readFileSync(file, 'utf8')).packages);
  } catch (err) {
    debugLog(`git keys: no lockfile order (${err && err.message})`);
    return [];
  }
}

function treeOrder(node) {
  const children = [...node.children.values()];
  return [
    ...children.flatMap((child) => [postResolveLocation(child), ...treeOrder(child)]),
    ...[...node.fsChildren].flatMap((folder) => [
      postResolveLocation(folder),
      ...treeOrder(folder),
    ]),
  ];
}

function gitSessionKeys(ctx, npmVersion, nodes, startedAt, siblingOrder = () => []) {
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
      unchecked.push({
        location: node.location,
        bundleDepth: node.bundleDepth,
        message: `skipping integrity check for git dependency ${fetcher.spec.fetchSpec}`,
      });
    }
  }
  const warnings = inNpmUnpackOrder(unchecked, siblingOrder);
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
