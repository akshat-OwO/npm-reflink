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
  let absent = null;
  const isAbsent = (node) => {
    absent ||= new Set([...omittedPackages(tree, options), ...packagesMarkedSkipped(tree)]);
    return absent.has(node);
  };
  const built = new Set();
  if (linked && npmAddsGypInstall(tree.package, tree.path, false)) {
    built.add(tree.package);
  }
  for (const node of tree.inventory.values()) {
    const manifest = node.isLink && node.target ? node.target.package : null;
    if (!manifest || (linked && !isOtherPackagesDependency(node, tree))) {
      continue;
    }
    const sharesManifest = !linked && node.package === manifest;
    if (npmAddsGypInstall(manifest, node.realpath, sharesManifest) && !isAbsent(node)) {
      built.add(manifest);
    }
  }
  return built;
}

function isOtherPackagesDependency(link, tree) {
  return [...link.edgesIn].some(
    ({ type, from, name }) =>
      from !== link.target && (type !== 'workspace' || declaresDependency(tree.package, name)),
  );
}

function declaresDependency(manifest, name) {
  const sections = ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies'];
  return sections.some((section) => name in Object(manifest[section]));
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
