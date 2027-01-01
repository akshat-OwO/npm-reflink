function isNodeGypFolder(folder) {
  try {
    return require('node:fs').statSync(require('node:path').join(folder, 'binding.gyp')).isFile();
  } catch {
    return false;
  }
}

function npmAddsGypInstall(manifest, folder, sharesManifest) {
  const scripts = isPlainJsonObject(manifest.scripts) ? manifest.scripts : null;
  return (
    (scripts !== null || sharesManifest) &&
    !(scripts && (scripts.install || scripts.preinstall)) &&
    manifest.gypfile !== false &&
    isNodeGypFolder(folder)
  );
}

function manifestsBuiltWithGyp(tree, options) {
  const linked = options.installStrategy === 'linked';
  const absent = new Set([...omittedPackages(tree, options), ...packagesMarkedSkipped(tree)]);
  const built = new Set();
  if (linked && npmAddsGypInstall(tree.package, tree.path, false)) {
    built.add(tree.package);
  }
  for (const node of tree.inventory.values()) {
    const manifest = node.isLink && node.target ? node.target.package : null;
    if (!manifest || absent.has(node) || (linked && !isOtherPackagesDependency(node))) {
      continue;
    }
    if (npmAddsGypInstall(manifest, node.realpath, !linked && node.package === manifest)) {
      built.add(manifest);
    }
  }
  return built;
}

function isOtherPackagesDependency(link) {
  return [...link.edgesIn].some(({ type, from }) => type !== 'workspace' && from !== link.target);
}

function withInstallScriptMarks(manifests, save) {
  const marked = [...manifests].filter((manifest) => !manifest.hasInstallScript);
  for (const manifest of marked) {
    manifest.hasInstallScript = true;
  }
  try {
    return save();
  } finally {
    for (const manifest of marked) {
      delete manifest.hasInstallScript;
    }
  }
}

function addGypInstallScripts(manifests) {
  for (const manifest of manifests) {
    manifest.scripts = Object.assign(manifest.scripts || {}, { install: 'node-gyp rebuild' });
  }
}
