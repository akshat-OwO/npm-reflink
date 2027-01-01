const UNUSABLE_HIDDEN_LOCKFILE = new Set([
  'existing-tree: node_modules has no Hidden Lockfile',
  "existing-tree: node_modules doesn't match its Hidden Lockfile",
  'existing-tree: the Hidden Lockfile is older than lockfileVersion 3',
]);

function postResolveNeedsInstalledTree(result) {
  return result?.status === 'fallback' && UNUSABLE_HIDDEN_LOCKFILE.has(result.reason);
}

function npmRunsItsScripts({ package: pkg }) {
  const { preinstall, install, postinstall } = pkg.scripts || {};
  return Boolean(pkg.hasInstallScript || preinstall || install || postinstall);
}

function replacedWithScripts(tree, actual, { options, facts }) {
  if (options.ignoreScripts) {
    return undefined;
  }
  const skipped = new Set(facts.skipped || facts.unsupported);
  const installed = new Map(
    [...actual.inventory.values()].map((node) => [postResolveLocation(node), node]),
  );
  return [...tree.inventory.values()].find((node) => {
    if (node.isProjectRoot || node.isLink || node.isWorkspace || !npmRunsItsScripts(node)) {
      return false;
    }
    const location = postResolveLocation(node);
    const current = installed.get(location);
    const isKept =
      current &&
      current.version === node.version &&
      (current.integrity || null) === (node.integrity || null);
    return !isKept && !skipped.has(location) && !omittedByOptions(node, options);
  });
}

async function postResolveInstalledTree(arb, tree, { options, facts }) {
  const readAtMs = Date.now();
  let actual;
  try {
    actual = await arb.loadActual({ ignoreMissing: true });
  } catch (err) {
    debugLog(`post-resolve fast-path: npm can't load the installed tree: ${err && err.message}`);
    return null;
  }
  const { meta } = actual;
  if (!meta || meta.hiddenLockfile || actual.isLink) {
    return null;
  }
  const nodes = [...actual.inventory.values()].filter((node) => node !== actual);
  const unusual = nodes.find(
    (node) =>
      node.isLink ||
      node.isWorkspace ||
      node.inBundle ||
      node.extraneous ||
      node.hasShrinkwrap ||
      node.errors.length > 0 ||
      !node.location.replace(/\\/g, '/').startsWith('node_modules/') ||
      (node.package.bundleDependencies || []).length > 0,
  );
  if (unusual) {
    debugLog(`post-resolve fast-path: npm updates the tree because of ${unusual.location}`);
    return null;
  }
  const scripted = replacedWithScripts(tree, actual, { options, facts });
  if (scripted) {
    debugLog(`post-resolve fast-path: npm installs ${scripted.location}, which has scripts`);
    return null;
  }
  const packages = {};
  for (const node of nodes) {
    packages[node.location.replace(/\\/g, '/')] = meta.constructor.metaFromNode(
      node,
      arb.path,
      meta.resolveOptions,
    );
  }
  debugLog(
    `post-resolve fast-path: npm loaded ${nodes.length} installed packages in ` +
      `${Date.now() - readAtMs}ms`,
  );
  return { lockfile: JSON.stringify({ lockfileVersion: 3, packages }), readAtMs };
}
