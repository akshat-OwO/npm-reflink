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
  const omit = new Set(options.omit);
  const rootDependencies = linked ? linkedRootDependencies(tree.package, omit) : null;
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
    if (!manifest || (linked && !isLinkedByNpm(node, rootDependencies, omit))) {
      continue;
    }
    const sharesManifest = !linked && node.package === manifest;
    if (npmAddsGypInstall(manifest, node.realpath, sharesManifest) && !isAbsent(node)) {
      built.add(manifest);
    }
  }
  return built;
}

function linkedRootDependencies(manifest, omit) {
  const sections = {
    ...manifest.dependencies,
    ...(omit.has('dev') ? null : manifest.devDependencies),
    ...(omit.has('optional') ? null : manifest.optionalDependencies),
    ...(omit.has('peer') ? null : manifest.peerDependencies),
  };
  return new Set(Object.keys(sections));
}

function isLinkedByNpm({ target, edgesIn }, rootDependencies, omit) {
  return (
    rootDependencies.has(target.packageName || target.name) ||
    [...edgesIn].some((edge) => isLinkedFor(edge, target, omit))
  );
}

function isLinkedFor(edge, target, omit) {
  const { from } = edge;
  if (edge.optional || edge.bundled || from.extraneous) {
    return false;
  }
  if (!from.isProjectRoot && !from.isWorkspace) {
    return !from.inert && !from.shouldOmit(omit);
  }
  const isOmitted = (edge.dev && omit.has('dev')) || (edge.peer && omit.has('peer'));
  return !isOmitted && !(from.isProjectRoot && target.isWorkspace);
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
