function postResolveReplacesBundled(bundlers, { installed, options }) {
  const omits = omitsPackages(options);
  const isAnotherVersion = (node) => {
    const entry = installed[postResolveLocation(node)];
    return postResolveIsNew(node) && (!entry || entry.version !== node.version);
  };
  const kept = bundlers.filter((bundler) => postResolveIsUnchanged(bundler, installed));
  if (omits && kept.some((bundler) => isOmittedPackage(bundler, options))) {
    return false;
  }
  return kept
    .flatMap((bundler) => [...bundler.children.values()])
    .filter((child) => (installed[postResolveLocation(child)] || {}).inBundle)
    .some((child) => [child, ...postResolvePackagesBelow(child)].some(isAnotherVersion));
}

function npmRefusesToFetch(node, { installed, options }) {
  const { allowGit = 'all', allowRemote = 'all' } = options;
  const allowed = /^git[+:]/.test(node.resolved) ? allowGit : allowRemote;
  return (
    Boolean(node.resolved) &&
    allowed !== 'all' &&
    node.edgesIn.size === 0 &&
    !(node.isProjectRoot || node.isLink || node.inBundle || node.inert) &&
    !postResolveIsUnchanged(node, installed) &&
    !(omitsPackages(options) && isOmittedPackage(node, options))
  );
}

async function postResolvePutBackBundled(arb, tree, { arboristLib, path, installed, options }) {
  const Diff = require(path.join(arboristLib, 'diff.js'));
  const actual = await arb.loadActual({ ignoreMissing: true });
  Diff.calculate({
    shrinkwrapInflated: new Set(),
    filterNodes: [],
    omit: new Set(),
    actual,
    ideal: tree,
  });
  unsupportedByTree.delete(tree);
  const refused = [...tree.inventory.values()].filter((node) =>
    npmRefusesToFetch(node, { installed, options }),
  );
  const required = refused.find((node) => !node.optional || !npmMarksSkipped(tree));
  if (required) {
    return `npm refuses to fetch ${required.location}, which nothing needs`;
  }
  const optionalSet = require(path.join(arboristLib, 'optional-set.js'));
  refusedByTree.set(tree, new Set(refused.flatMap((node) => [...optionalSet(node)])));
  return null;
}
