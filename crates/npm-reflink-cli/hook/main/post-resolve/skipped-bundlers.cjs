function postResolveAwaitedFirst(downloads, options) {
  const isRewritten = (node) => {
    try {
      return !unrewrittenByRegistryHost(new URL(node.resolved), options);
    } catch {
      return false;
    }
  };
  const mayOnlyReadBundle = (node) =>
    node.optional && Boolean(node.package.bundleDependencies || node.hasShrinkwrap);
  const rewritten = downloads.filter(isRewritten);
  return rewritten.every(mayOnlyReadBundle) ? rewritten : [];
}

async function postResolveLoadBundle(arb, node, dir, resolved = new Set()) {
  const loader = new arb.constructor({ ...arb.options, path: dir });
  await loader.loadActual({
    root: node,
    transplantFilter: (child) => Boolean(child.package._id) && !resolved.has(child.name),
  });
}

async function postResolveLoadShrinkwrap(arb, node, dir) {
  const loader = new arb.constructor({ ...arb.options, path: dir });
  await loader.loadVirtual({ root: node });
}

function postResolveResetContents(node) {
  const contents = node.hasShrinkwrap
    ? postResolvePackagesBelow(node)
    : postResolveBundledNodes(node);
  for (const child of contents) {
    if (!node.hasShrinkwrap) {
      child.resolved = null;
      child.integrity = null;
    }
    for (const flag of POST_RESOLVE_FLAGS) {
      child[flag] = true;
    }
  }
}

function realStoreEntry(fs, { storeEntry }) {
  try {
    return storeEntry ? fs.realpathSync(storeEntry) : null;
  } catch (err) {
    debugLog(`skipped bundle not read: ${err && err.message}`);
    return null;
  }
}

async function postResolveLoadSkippedBundles({
  fs,
  arb,
  tree,
  skipped,
  calcDepFlags,
  orderIndex = null,
}) {
  const rank = (node) => (orderIndex ? (orderIndex.get(postResolveLocation(node)) ?? Infinity) : 0);
  const reached = Object.entries(skipped)
    .map(([location, bundle]) => ({ node: tree.inventory.get(location), bundle }))
    .filter(({ node }) => node)
    .sort(
      (a, b) =>
        Number(b.node.hasShrinkwrap) - Number(a.node.hasShrinkwrap) ||
        a.node.depth - b.node.depth ||
        rank(a.node) - rank(b.node),
    );
  if (reached.length === 0) {
    return false;
  }
  const before = new Map(
    [...tree.inventory.values()].map((node) => [node, postResolveRecorded(node)]),
  );
  for (const { node, bundle } of reached) {
    const storeEntry = realStoreEntry(fs, bundle);
    if (!storeEntry) {
      if (bundle.unpacks) {
        postResolveResetContents(node);
      }
      calcDepFlags(node, false);
      continue;
    }
    if (node.hasShrinkwrap) {
      await postResolveLoadShrinkwrap(arb, node, storeEntry);
    }
    if (node.package.bundleDependencies && node.package.bundleDependencies.length > 0) {
      await postResolveLoadBundle(arb, node, storeEntry);
    }
  }
  const after = [...tree.inventory.values()];
  return (
    after.length !== before.size ||
    after.some((node) => before.get(node) !== postResolveRecorded(node))
  );
}
