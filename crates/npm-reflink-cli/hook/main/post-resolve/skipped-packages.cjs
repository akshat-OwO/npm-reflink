const unsupportedByTree = new WeakMap();
const refusedByTree = new WeakMap();

function omittedByOptions(node, options) {
  const omit = Array.isArray(options.omit) ? options.omit : [];
  return (
    (node.peer && omit.includes('peer')) ||
    (node.dev && omit.includes('dev')) ||
    (node.optional && omit.includes('optional')) ||
    (node.devOptional && omit.includes('optional') && omit.includes('dev'))
  );
}

function npmMarksSkipped(tree) {
  return typeof tree.inert === 'boolean';
}

function packagesMarkedSkipped(tree) {
  const inert = [...tree.inventory.values()].filter((node) => node.inert);
  return new Set([...inert, ...(refusedByTree.get(tree) || [])]);
}

function locationsOf(nodes) {
  return [...nodes].map((node) => node.location.replace(/\\/g, '/'));
}

function postResolveExtraneous(tree) {
  const flags = {};
  for (const node of tree.inventory.values()) {
    if (node.extraneous && !node.isProjectRoot) {
      flags[postResolveLocation(node)] = Object.fromEntries(
        POST_RESOLVE_FLAGS.map((flag) => [flag, Boolean(node[flag])]),
      );
    }
  }
  return flags;
}

function packagesAt(tree, locations) {
  const wanted = new Set(locations);
  return [...tree.inventory.values()].filter((node) =>
    wanted.has(node.location.replace(/\\/g, '/')),
  );
}

function unsupportedPackages(tree, { arboristLib, options, path }) {
  const known = unsupportedByTree.get(tree);
  if (known) {
    return known;
  }
  const { checkEngine, checkPlatform } = require(
    require.resolve('npm-install-checks', { paths: [path.join(arboristLib, 'arborist')] }),
  );
  const { npmVersion, nodeVersion, cpu, os, libc } = options;
  const unsupported = [];
  for (const node of tree.inventory.values()) {
    if (!node.optional || node.isProjectRoot || omittedByOptions(node, options)) {
      continue;
    }
    try {
      checkEngine(node.package, npmVersion, nodeVersion, false);
      checkPlatform(node.package, false, { cpu, os, libc });
    } catch {
      unsupported.push(node);
    }
  }
  unsupportedByTree.set(tree, unsupported);
  return unsupported;
}

function packagesNotDownloaded(tree, context) {
  if (npmMarksSkipped(tree)) {
    return packagesMarkedSkipped(tree);
  }
  const unsupported = unsupportedPackages(tree, context);
  if (unsupported.length === 0 || (!context.ci && hasBundlers(tree))) {
    return new Set(unsupported);
  }
  const optionalSet = require(context.path.join(context.arboristLib, 'optional-set.js'));
  return new Set(unsupported.flatMap((node) => [...optionalSet(node)]));
}

function hasBundlers(tree) {
  return [...tree.inventory.values()].some(
    (node) => !node.isProjectRoot && node.package.bundleDependencies,
  );
}

function installedOnlyBelowSkipped(skipped, options, ci) {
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
  const installs = (edge) => edge.type !== 'peerOptional' && (ci || !edge.bundled);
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

function omitsPackages(options) {
  return options.installStrategy !== 'linked' && (options.omit || []).length > 0;
}

function isOmittedPackage(node, options) {
  return (node.top.isProjectRoot || node.top.isWorkspace) && omittedByOptions(node, options);
}

function omittedPackages(tree, options) {
  if (!omitsPackages(options)) {
    return [];
  }
  return [...tree.inventory.values()].filter((node) => isOmittedPackage(node, options));
}

function postResolveDetachAbsent(tree, { skipped, omitted = [], options, reifySource }) {
  const absent = [...omitted, ...omittedPackages(tree, options)];
  if (reifyDetachesInert(reifySource) || reifyTrashesSkippedOptional(reifySource)) {
    absent.push(...skipped);
  }
  for (const node of absent) {
    if (node.root === tree) {
      node.parent = null;
    }
  }
}
