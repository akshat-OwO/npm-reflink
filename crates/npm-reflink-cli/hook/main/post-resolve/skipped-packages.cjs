const skippedByTree = new WeakMap();

function omittedByOptions(node, options) {
  const omit = Array.isArray(options.omit) ? options.omit : [];
  return (
    (node.peer && omit.includes('peer')) ||
    (node.dev && omit.includes('dev')) ||
    (node.optional && omit.includes('optional')) ||
    (node.devOptional && omit.includes('optional') && omit.includes('dev'))
  );
}

function skippedPackages(tree, { arboristLib, options, path }) {
  const known = skippedByTree.get(tree);
  if (known) {
    return known;
  }
  const skipped = new Set();
  if (typeof tree.inert === 'boolean') {
    for (const node of tree.inventory.values()) {
      if (node.inert) {
        skipped.add(node);
      }
    }
  } else {
    const optionalSet = require(path.join(arboristLib, 'optional-set.js'));
    const { checkEngine, checkPlatform } = require(
      require.resolve('npm-install-checks', { paths: [path.join(arboristLib, 'arborist')] }),
    );
    const { npmVersion, nodeVersion, cpu, os, libc } = options;
    for (const node of tree.inventory.values()) {
      if (!node.optional || node.isProjectRoot || omittedByOptions(node, options)) {
        continue;
      }
      try {
        checkEngine(node.package, npmVersion, nodeVersion, false);
        checkPlatform(node.package, false, { cpu, os, libc });
      } catch {
        for (const member of optionalSet(node)) {
          skipped.add(member);
        }
      }
    }
  }
  skippedByTree.set(tree, skipped);
  return skipped;
}

function installedOnlyBelowSkipped(skipped, options) {
  const kept = new Set();
  const keepDependencies = (from) => {
    for (const edge of from.edgesOut.values()) {
      if (edge.to && !skipped.has(edge.to)) {
        kept.add(edge.to);
      }
    }
  };
  skipped.forEach(keepDependencies);
  kept.forEach(keepDependencies);
  const installs = (edge) => edge.type !== 'peerOptional';
  const neededElsewhere = [...kept].filter((node) =>
    [...node.edgesIn].some(
      (edge) => installs(edge) && !skipped.has(edge.from) && !kept.has(edge.from),
    ),
  );
  for (const node of neededElsewhere) {
    kept.delete(node);
    for (const edge of node.edgesOut.values()) {
      if (installs(edge) && kept.delete(edge.to)) {
        neededElsewhere.push(edge.to);
      }
    }
  }
  return [...kept].filter(
    (node) => !node.isLink && !node.inBundle && !omittedByOptions(node, options),
  );
}

function omittedPackages(tree, options) {
  if (options.installStrategy === 'linked' || !(options.omit || []).length) {
    return [];
  }
  return [...tree.inventory.values()].filter(
    (node) =>
      (node.top.isProjectRoot || node.top.isWorkspace) && omittedByOptions(node, options),
  );
}

function postResolveDetachAbsent(tree, { skipped, options, reifySource }) {
  const absent = omittedPackages(tree, options);
  if (reifyDetachesInert(reifySource) || reifyTrashesSkippedOptional(reifySource)) {
    absent.push(...skipped);
  }
  for (const node of absent) {
    if (node.root === tree) {
      node.parent = null;
    }
  }
}
