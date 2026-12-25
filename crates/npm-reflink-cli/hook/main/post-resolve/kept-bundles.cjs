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

async function postResolvePutBackBundled(arb, tree, arboristLib) {
  const Diff = require(require('node:path').join(arboristLib, 'diff.js'));
  const actual = await arb.loadActual({ ignoreMissing: true });
  Diff.calculate({
    shrinkwrapInflated: new Set(),
    filterNodes: [],
    omit: new Set(),
    actual,
    ideal: tree,
  });
}
