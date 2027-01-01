const UNUSABLE_HIDDEN_LOCKFILE = new Set([
  'existing-tree: node_modules has no Hidden Lockfile',
  "existing-tree: node_modules doesn't match its Hidden Lockfile",
  'existing-tree: the Hidden Lockfile is older than lockfileVersion 3',
  "existing-tree: nothing to change, but the tree isn't up to date",
]);

function postResolveNeedsInstalledTree(result) {
  return result?.status === 'fallback' && UNUSABLE_HIDDEN_LOCKFILE.has(result.reason);
}

function lacksCurrentHiddenLockfile(text) {
  const [, version] = /"lockfileVersion"\s*:\s*(\d+)/.exec(text) || [];
  return text === '' || Number(version) < 3;
}

function hasInstalledPackages(fs, folder) {
  return fs.readdirSync(folder).some((name) => !name.startsWith('.'));
}

function npmRunsItsScripts({ package: pkg }) {
  const { preinstall, install, postinstall } = pkg.scripts || {};
  return Boolean(pkg.hasInstallScript || preinstall || install || postinstall);
}

function hasSameIntegrity(ssri, ideal, actual) {
  return ideal === actual || Boolean(ideal && actual && ssri.parse(ideal).match(actual));
}

function replacedWithScripts(tree, actual, { options, facts, arboristLib }) {
  if (options.ignoreScripts) {
    return undefined;
  }
  const ssri = require(require.resolve('ssri', { paths: [arboristLib] }));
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
      hasSameIntegrity(ssri, node.integrity || null, current.integrity || null);
    return !isKept && !skipped.has(location) && !omittedByOptions(node, options);
  });
}

async function postResolveInstalledTree(arb, tree, context) {
  const readAtMs = Date.now();
  let actual;
  try {
    actual = await arb.loadActual({ ignoreMissing: true });
  } catch (err) {
    return { why: `npm can't load the installed tree: ${err && err.message}` };
  }
  const { meta } = actual;
  if (!meta || meta.hiddenLockfile || actual.isLink || actual.children.size === 0) {
    return {};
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
      !postResolveLocation(node).startsWith('node_modules/') ||
      (node.package.bundleDependencies || []).length > 0,
  );
  if (unusual) {
    return { why: `npm updates the tree because of ${unusual.location}` };
  }
  const scripted = replacedWithScripts(tree, actual, context);
  if (scripted) {
    return { why: `npm installs ${scripted.location}, which has scripts` };
  }
  const packages = {};
  for (const node of nodes) {
    packages[postResolveLocation(node)] = meta.constructor.metaFromNode(
      node,
      arb.path,
      meta.resolveOptions,
    );
  }
  debugLog(
    `post-resolve fast-path: npm loaded ${nodes.length} installed packages in ` +
      `${Date.now() - readAtMs}ms`,
  );
  const lockfile = JSON.stringify({ lockfileVersion: 3, packages });
  return { installedTree: { lockfile, readAtMs } };
}
