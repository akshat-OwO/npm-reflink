function postResolveIsNew(node) {
  return Boolean(node.package && node.package._from);
}

function postResolveBundlersAbove(node) {
  const found = [];
  for (let child = node.parent; child && !child.isTop; child = child.parent) {
    const bundler = child.parent;
    const { bundleDependencies } = (bundler && !bundler.isTop && bundler.package) || {};
    if (bundleDependencies && bundleDependencies.length > 0 && !bundler.inert) {
      found.push({ bundler, child });
    }
  }
  return found;
}

function postResolveIsUnchanged(node, installed) {
  const current = installed[postResolveLocation(node)];
  return Boolean(current) && current.integrity === (node.integrity || undefined);
}

function postResolveBelowBundled(tree, { installed, options }) {
  const omitted = new Set(omittedPackages(tree, options));
  const replacesPackages = ({ bundler }) =>
    !omitted.has(bundler) || postResolveIsUnchanged(bundler, installed);
  const found = [];
  for (const node of tree.inventory.values()) {
    if (postResolveIsNew(node) && !installed[postResolveLocation(node)]) {
      const above = postResolveBundlersAbove(node).filter(replacesPackages);
      if (above.length > 0) {
        found.push({ node, above });
      }
    }
  }
  return found;
}

async function postResolveInstalledInBundles(arb, belowBundled, installed) {
  const isInstalled = ({ child }) => Boolean(installed[postResolveLocation(child)]);
  if (!belowBundled.some(({ above }) => above.some(isInstalled))) {
    return new Set();
  }
  const actual = await new arb.constructor({ ...arb.options }).loadActual();
  return new Set(
    [...actual.inventory.values()].filter((node) => node.inBundle).map(postResolveLocation),
  );
}

function postResolveDropBelowBundled({ belowBundled, installed, installedInBundles, result }) {
  const placed = postResolvePlaced(result);
  const staysInstalled = (location) => Boolean(installed[location]) && !placed.has(location);
  const isReplaced = ({ bundler, child }) =>
    staysInstalled(postResolveLocation(bundler))
      ? installedInBundles.has(postResolveLocation(child))
      : !postResolveIsNew(child) && !(child.resolved && !child.inBundle);
  const dropped = belowBundled.filter(
    ({ node, above }) => !placed.has(postResolveLocation(node)) && above.some(isReplaced),
  );
  for (const { node } of dropped) {
    node.parent = null;
  }
  return dropped.length > 0;
}
