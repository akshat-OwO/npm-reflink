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

function unlistedBundledEdges(node) {
  const pkg = node && node.package;
  const bd = pkg && pkg.bundleDependencies;
  const names = Array.isArray(bd)
    ? bd
    : bd === true && isPlainJsonObject(pkg.dependencies)
      ? Object.keys(pkg.dependencies)
      : [];
  const prefix = `${postResolveLocation(node)}/node_modules/`;
  const hidden = [];
  for (const name of names) {
    if (typeof name !== 'string' || !node.edgesOut) {
      continue;
    }
    const edge = node.edgesOut.get(name);
    if (edge && edge.to && !postResolveLocation(edge.to).startsWith(prefix)) {
      hidden.push([name, edge]);
    }
  }
  return hidden;
}

function realStoreEntry(fs, { storeEntry }) {
  try {
    return storeEntry ? fs.realpathSync(storeEntry) : null;
  } catch (err) {
    debugLog(`skipped bundle not read: ${err && err.message}`);
    return null;
  }
}

async function postResolveApplyBundles({
  fs,
  arb,
  tree,
  bundlers,
  skipped,
  result,
  orderIndex = null,
  isOnDisk,
  calcDepFlags,
}) {
  const rank = (node) => (orderIndex ? (orderIndex.get(postResolveLocation(node)) ?? Infinity) : 0);
  const byOrder = (a, b) => a.node.depth - b.node.depth || rank(a.node) - rank(b.node);
  const placed = postResolvePlaced(result);
  const replaced = new Set(result.diff?.replaced);
  const isReplaced = (node) => replaced.has(postResolveLocation(node));
  const shrinkwraps = [];
  const tasks = [];
  const seen = new Set();
  for (const [location, bundle] of Object.entries(skipped || {})) {
    const node = tree.inventory.get(location);
    if (!node) {
      continue;
    }
    const storeEntry = realStoreEntry(fs, bundle);
    const hasBundleDeps = Boolean(
      node.package && node.package.bundleDependencies && node.package.bundleDependencies.length > 0,
    );
    if (node.hasShrinkwrap) {
      shrinkwraps.push({ node, bundle, storeEntry, hasBundleDeps });
    }
    if (hasBundleDeps || (!node.hasShrinkwrap && !storeEntry)) {
      seen.add(node);
      tasks.push({ kind: 'skipped', node, bundle, storeEntry });
    }
  }
  for (const node of (bundlers && bundlers.loaded) || []) {
    if (!seen.has(node) && placed.has(postResolveLocation(node))) {
      seen.add(node);
      tasks.push({ kind: 'loaded', node });
    }
  }
  for (const node of (bundlers && bundlers.unloaded) || []) {
    if (!seen.has(node) && placed.has(postResolveLocation(node))) {
      seen.add(node);
      tasks.push({ kind: 'unloaded', node });
    }
  }
  if (shrinkwraps.length === 0 && tasks.length === 0) {
    return { changed: false, skippedChanged: false, unloadedCount: 0 };
  }
  const before = new Map(
    [...tree.inventory.values()].map((node) => [node, postResolveRecorded(node)]),
  );
  shrinkwraps.sort(byOrder);
  tasks.sort(byOrder);
  let ranSkipped = false;
  let unloadedCount = 0;
  const hiddenEdges = [];
  try {
    for (const { node, bundle, storeEntry, hasBundleDeps } of shrinkwraps) {
      if (node.root !== tree) {
        continue;
      }
      if (storeEntry) {
        await postResolveLoadShrinkwrap(arb, node, storeEntry);
        ranSkipped = true;
      } else if (!hasBundleDeps) {
        if (bundle.unpacks) {
          postResolveResetContents(node);
        }
        calcDepFlags(node, false);
        ranSkipped = true;
      }
    }
    for (const task of tasks) {
      const { node } = task;
      if (node.root !== tree) {
        continue;
      }
      if (task.kind === 'skipped') {
        if (task.storeEntry) {
          await postResolveLoadBundle(arb, node, task.storeEntry);
        } else {
          if (task.bundle.unpacks) {
            postResolveResetContents(node);
            for (const [name, edge] of unlistedBundledEdges(node)) {
              node.edgesOut.delete(name);
              hiddenEdges.push([node, name, edge]);
            }
          }
          calcDepFlags(node, false);
        }
        ranSkipped = true;
      } else if (task.kind === 'loaded') {
        const unpacked = postResolveBundledNodes(node).filter(
          (child) => !placed.has(postResolveLocation(child)) && isOnDisk(child),
        );
        for (const child of unpacked) {
          child.resolved = null;
          child.integrity = null;
          for (const flag of POST_RESOLVE_FLAGS) {
            child[flag] = true;
          }
        }
        calcDepFlags(node, false);
      } else {
        const source = result.bundleSources?.[postResolveLocation(node)];
        const dir = source && realStoreEntry(fs, { storeEntry: source });
        const resolved = new Set(node.children.keys());
        for (const [name, child] of node.children) {
          if (isReplaced(child)) {
            resolved.delete(name);
          }
        }
        await postResolveLoadBundle(arb, node, dir || node.path, resolved);
        unloadedCount += 1;
      }
    }
  } finally {
    for (const [node, name, edge] of hiddenEdges) {
      if (!node.edgesOut.has(name)) {
        node.edgesOut.set(name, edge);
      }
    }
  }
  const after = [...tree.inventory.values()];
  const changed =
    after.length !== before.size ||
    after.some((node) => before.get(node) !== postResolveRecorded(node));
  return { changed, skippedChanged: ranSkipped && changed, unloadedCount };
}
