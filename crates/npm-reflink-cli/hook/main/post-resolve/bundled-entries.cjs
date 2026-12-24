function postResolveIsNew(node) {
  return Boolean(node.package && node.package._from);
}

function postResolveIsUnchanged(node, installed) {
  const current = installed[postResolveLocation(node)];
  return Boolean(current) && current.integrity === (node.integrity || undefined);
}

function postResolvePackagesBelow(node) {
  const below = [...node.children.values()];
  for (const child of below) {
    below.push(...child.children.values());
  }
  return below;
}

function postResolveBelowBundled(bundlers, { installed, options }) {
  const omits = omitsPackages(options);
  const isUnpacked = (bundler) =>
    !bundler.isTop &&
    (!omits || !isOmittedPackage(bundler, options) || postResolveIsUnchanged(bundler, installed));
  const above = new Map();
  for (const bundler of Object.values(bundlers).flat().filter(isUnpacked)) {
    for (const child of bundler.children.values()) {
      for (const node of postResolvePackagesBelow(child)) {
        if (postResolveIsNew(node) && !installed[postResolveLocation(node)]) {
          above.set(node, [...(above.get(node) || []), { bundler, child }]);
        }
      }
    }
  }
  return [...above].map(([node, found]) => ({ node, above: found }));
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

function postResolveShadowed(bundlers) {
  const shadowed = new Set();
  for (const bundler of bundlers) {
    for (const name of bundler.children.keys()) {
      const shadow = bundler.parent && bundler.parent.resolve(name);
      if (shadow) {
        shadowed.add(shadow);
      }
    }
  }
  for (const node of shadowed) {
    for (const { to } of node.edgesOut.values()) {
      if (to) {
        shadowed.add(to);
      }
    }
  }
  const needed = new Set();
  let before;
  do {
    before = shadowed.size;
    for (const node of shadowed) {
      if ([...node.edgesIn].some(({ from }) => !shadowed.has(from))) {
        shadowed.delete(node);
        needed.add(node);
      }
    }
  } while (shadowed.size < before);
  return { shadowed, needed };
}

function postResolveDropShadowed({ unloaded, loaded }, skipped, result) {
  const placed = postResolvePlaced(result);
  const isPlaced = (node) => placed.has(postResolveLocation(node));
  const isSkipped = (node) => Boolean(skipped[postResolveLocation(node)]);
  const unpacked = [
    ...unloaded.filter((node) => isPlaced(node) || isSkipped(node)),
    ...loaded.filter(isSkipped),
  ];
  const { shadowed, needed } = postResolveShadowed(unpacked);
  const dropped = [...shadowed].filter((node) => !isPlaced(node));
  for (const node of dropped) {
    node.parent = null;
  }
  const kept = [...needed].filter((node) => node.extraneous);
  for (const node of kept) {
    node.extraneous = false;
  }
  return dropped.length > 0 || kept.length > 0;
}

function postResolveFetchedBundled(bundlers, result) {
  const placed = postResolvePlaced(result);
  return bundlers
    .flatMap(postResolveBundledNodes)
    .filter((node) => postResolveIsNew(node) && !placed.has(postResolveLocation(node)));
}

function postResolveUseInstalledManifests(fetched, installed) {
  let changed = false;
  for (const node of fetched) {
    const entry = installed && installed[postResolveLocation(node)];
    if (entry && !entry.link) {
      node.package = { name: node.name, ...entry };
      changed = true;
    }
  }
  return changed;
}
