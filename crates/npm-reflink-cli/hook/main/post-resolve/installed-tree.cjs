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

function installedCopies(actual, arboristLib) {
  const ssri = require(require.resolve('ssri', { paths: [arboristLib] }));
  const installed = new Map(
    [...actual.inventory.values()].map((node) => [postResolveLocation(node), node]),
  );
  const copyOf = (node) => installed.get(postResolveLocation(node));
  const isKept = (node) => {
    const current = copyOf(node);
    return Boolean(
      current &&
        current.version === node.version &&
        hasSameIntegrity(ssri, node.integrity || null, current.integrity || null),
    );
  };
  return { copyOf, isKept };
}

function replacedWithScripts(tree, { isKept }, { options, skips }) {
  if (options.ignoreScripts) {
    return undefined;
  }
  const skipped = new Set(skips.skipped || skips.unsupported);
  return [...tree.inventory.values()].find((node) => {
    if (node.isProjectRoot || node.isLink || node.isWorkspace || !npmRunsItsScripts(node)) {
      return false;
    }
    return (
      !isKept(node) &&
      !skipped.has(postResolveLocation(node)) &&
      !omittedByOptions(node, options)
    );
  });
}

function keptInsideReplaced(tree, { copyOf, isKept }) {
  const isReplaced = (node) => Boolean(copyOf(node)) && !isKept(node);
  return [...tree.inventory.values()].find((node) => {
    let above = node.parent;
    while (above && !above.isProjectRoot && !isReplaced(above)) {
      above = above.parent;
    }
    return above && !above.isProjectRoot && isKept(node);
  });
}

function startReadingInstalledTree(arb) {
  const readAtMs = Date.now();
  const loading = arb.loadActual({ ignoreMissing: true });
  loading.catch(() => {});
  return { readAtMs, loading };
}

async function postResolveInstalledTree(arb, tree, context) {
  const { readAtMs, loading } = context.reading || startReadingInstalledTree(arb);
  const actual = await loading;
  const { meta } = actual;
  if (!meta || meta.hiddenLockfile || actual.isLink || actual.children.size === 0) {
    return {};
  }
  const nodes = [...actual.inventory.values()].filter((node) => node !== actual);
  const wanted = new Set([...tree.inventory.values()].map(postResolveLocation));
  const bundles = ({ package: pkg }) => (pkg.bundleDependencies || []).length > 0;
  const projectBundles = bundles(actual);
  const unusual = nodes.find(
    (node) =>
      node.isLink ||
      node.isWorkspace ||
      bundles(node) ||
      (projectBundles && node.inBundle) ||
      (node.extraneous && !wanted.has(postResolveLocation(node))) ||
      node.hasShrinkwrap ||
      node.errors.length > 0 ||
      !postResolveLocation(node).startsWith('node_modules/'),
  );
  if (unusual) {
    return { why: `npm updates the tree because of ${unusual.location}` };
  }
  const copies = installedCopies(actual, context.arboristLib);
  const scripted = replacedWithScripts(tree, copies, context);
  if (scripted) {
    return { why: `npm installs ${scripted.location}, which has scripts` };
  }
  const inside = context.reading && keptInsideReplaced(tree, copies);
  if (inside) {
    return { why: `npm keeps ${inside.location} inside a package it replaces` };
  }
  const packages = {};
  for (const node of nodes) {
    const { extraneous, ...entry } = meta.constructor.metaFromNode(
      node,
      arb.path,
      meta.resolveOptions,
    );
    packages[postResolveLocation(node)] = entry;
  }
  debugLog(
    `post-resolve fast-path: npm loaded ${nodes.length} installed packages in ` +
      `${Date.now() - readAtMs}ms`,
  );
  const lockfile = JSON.stringify({ lockfileVersion: 3, packages });
  return { installedTree: { lockfile, readAtMs } };
}
