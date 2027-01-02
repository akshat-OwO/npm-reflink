const CANONICAL_RELATIVE_LOCATION =
  /^(?!\.\.?(?:\/|$))[^/\\:]+(?:\/(?!\.\.?(?:\/|$))[^/\\:]+)*$/;

const LOCKFILE_EDGE_FIELDS = [
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'devDependencies',
];

const OBJECT_PROTOTYPE_KEYS = new Set(Object.getOwnPropertyNames(Object.prototype));

function isStringArray(value) {
  if (!Array.isArray(value)) {
    return false;
  }
  for (const item of value) {
    if (typeof item !== 'string') {
      return false;
    }
  }
  return true;
}

function isStringMap(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if (OBJECT_PROTOTYPE_KEYS.has(key) || typeof value[key] !== 'string') {
      return false;
    }
  }
  return true;
}

function hasNoProtoKeys(value) {
  if (value === null || typeof value !== 'object') {
    return true;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      if (!hasNoProtoKeys(item)) {
        return false;
      }
    }
    return true;
  }
  for (const key of Object.keys(value)) {
    if (OBJECT_PROTOTYPE_KEYS.has(key) || !hasNoProtoKeys(value[key])) {
      return false;
    }
  }
  return true;
}

function isStringOrSafeObjectList(value) {
  if (typeof value === 'string' || (isPlainJsonObject(value) && hasNoProtoKeys(value))) {
    return true;
  }
  if (!Array.isArray(value)) {
    return false;
  }
  for (const item of value) {
    if (typeof item !== 'string' && !(isPlainJsonObject(item) && hasNoProtoKeys(item))) {
      return false;
    }
  }
  return true;
}

function isPeerDependenciesMeta(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const name of Object.keys(value)) {
    const meta = value[name];
    if (OBJECT_PROTOTYPE_KEYS.has(name) || !isPlainJsonObject(meta)) {
      return false;
    }
    if (meta.optional !== undefined && typeof meta.optional !== 'boolean') {
      return false;
    }
    if (!hasNoProtoKeys(meta)) {
      return false;
    }
  }
  return true;
}

function isWorkspaces(value) {
  if (isStringArray(value)) {
    return true;
  }
  if (!isPlainJsonObject(value) || !isStringArray(value.packages)) {
    return false;
  }
  return hasNoProtoKeys(value);
}

function isPatchRecord(value) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if ((key !== 'path' && key !== 'integrity') || typeof value[key] !== 'string') {
      return false;
    }
  }
  return true;
}

const EXTENSION_PROVENANCE_FIELDS = new Set([
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'peerDependenciesMeta',
]);

function isExtensionProvenance(value, idKey) {
  if (!isPlainJsonObject(value)) {
    return false;
  }
  for (const key of Object.keys(value)) {
    if (key === idKey) {
      if (typeof value[key] !== 'string') {
        return false;
      }
    } else if (!EXTENSION_PROVENANCE_FIELDS.has(key) || !isStringArray(value[key])) {
      return false;
    }
  }
  return true;
}

function hiddenLockfileEntryLoadsCleanly(meta, isRoot = false) {
  for (const key of Object.keys(meta)) {
    const value = meta[key];
    switch (key) {
      case 'name':
      case 'version':
      case 'resolved':
      case 'integrity':
        if (typeof value !== 'string') {
          return false;
        }
        break;
      case 'dev':
      case 'optional':
      case 'peer':
      case 'devOptional':
      case 'extraneous':
      case 'inBundle':
      case 'hasInstallScript':
      case 'hasShrinkwrap':
        if (typeof value !== 'boolean') {
          return false;
        }
        break;
      case 'dependencies':
      case 'optionalDependencies':
      case 'peerDependencies':
      case 'devDependencies':
      case 'acceptDependencies':
      case 'bin':
        if (!isStringMap(value)) {
          return false;
        }
        break;
      case 'engines':
        if (typeof value !== 'string' && !isStringMap(value) && !isStringArray(value)) {
          return false;
        }
        break;
      case 'os':
      case 'cpu':
      case 'libc':
        if (typeof value !== 'string' && !isStringArray(value)) {
          return false;
        }
        break;
      case 'bundleDependencies':
        if (!isStringArray(value)) {
          return false;
        }
        break;
      case 'license':
        if (!isStringOrSafeObjectList(value)) {
          return false;
        }
        break;
      case 'funding':
      case 'deprecated':
        if (!hasNoProtoKeys(value)) {
          return false;
        }
        break;
      case 'peerDependenciesMeta':
        if (!isPeerDependenciesMeta(value)) {
          return false;
        }
        break;
      case 'workspaces':
        if (!isWorkspaces(value)) {
          return false;
        }
        break;
      case 'patched':
        if (!isPatchRecord(value)) {
          return false;
        }
        break;
      case 'packageExtensionsApplied':
        if (!isExtensionProvenance(value, 'selector')) {
          return false;
        }
        break;
      case 'npmExtensionApplied':
        if (!isExtensionProvenance(value, 'extensionPoint')) {
          return false;
        }
        break;
      case 'packageExtensionsHash':
      case 'npmExtensionHash':
        if (!isRoot || typeof value !== 'string') {
          return false;
        }
        break;
      default:
        return false;
    }
  }
  const accepts = meta.acceptDependencies || {};
  for (const field of LOCKFILE_EDGE_FIELDS) {
    const deps = meta[field];
    if (deps === undefined) {
      continue;
    }
    for (const name of Object.keys(deps)) {
      const accept = accepts[name];
      if (accept !== undefined && typeof accept !== 'string') {
        return false;
      }
    }
  }
  return true;
}

function hiddenLockfileLinkLoadsCleanly(meta) {
  if (typeof meta.resolved !== 'string') {
    return false;
  }
  for (const key of Object.keys(meta)) {
    switch (key) {
      case 'link':
        if (meta.link !== true) {
          return false;
        }
        break;
      case 'resolved':
        break;
      case 'dev':
      case 'optional':
      case 'peer':
      case 'devOptional':
      case 'extraneous':
      case 'inBundle':
        if (typeof meta[key] !== 'boolean') {
          return false;
        }
        break;
      default:
        return false;
    }
  }
  return true;
}

function hiddenLockfileTopLevelLoadsCleanly(data) {
  if (data.lockfileVersion !== 2 && data.lockfileVersion !== 3) {
    return false;
  }
  if (!isPlainJsonObject(data.packages)) {
    return false;
  }
  for (const key of Object.keys(data)) {
    switch (key) {
      case 'name':
      case 'version':
        if (typeof data[key] !== 'string') {
          return false;
        }
        break;
      case 'requires':
        if (typeof data.requires !== 'boolean') {
          return false;
        }
        break;
      case 'lockfileVersion':
      case 'packages':
        break;
      default:
        return false;
    }
  }
  return true;
}

function cleanHiddenLockfilePackages(text, rootPath, path) {
  if (text === '') {
    return {};
  }
  let data;
  try {
    data = JSON.parse(text.charCodeAt(0) === 0xfeff ? text.slice(1) : text);
  } catch {
    return null;
  }
  if (!isPlainJsonObject(data) || !hiddenLockfileTopLevelLoadsCleanly(data)) {
    return null;
  }
  const packages = data.packages;
  const nodes = new Set(['']);
  const links = [];
  for (const location of Object.keys(packages)) {
    const meta = packages[location];
    if (!isPlainJsonObject(meta)) {
      return null;
    }
    if (!location) {
      if (!hiddenLockfileEntryLoadsCleanly(meta, true)) {
        return null;
      }
    } else if (meta.link !== undefined) {
      if (!hiddenLockfileLinkLoadsCleanly(meta)) {
        return null;
      }
      links.push(meta.resolved);
    } else {
      if (!hiddenLockfileEntryLoadsCleanly(meta)) {
        return null;
      }
      nodes.add(location);
    }
  }
  for (const resolved of links) {
    const target = CANONICAL_RELATIVE_LOCATION.test(resolved)
      ? resolved
      : path.relative(rootPath, path.resolve(rootPath, resolved)).replace(/\\/g, '/');
    if (!nodes.has(target)) {
      return null;
    }
  }
  return packages;
}

function hiddenLockfileLoadsCleanly(text, rootPath, path) {
  return cleanHiddenLockfilePackages(text, rootPath, path) !== null;
}

function readHiddenLockfile(fs, path, rootPath) {
  return fs.promises
    .readFile(path.join(rootPath, 'node_modules', '.package-lock.json'), 'utf8')
    .catch((err) => (err && err.code === 'ENOENT' ? '' : null));
}

async function overrideErrorOfInstalledRoot(arb, resolveError, context) {
  if (resolveError && resolveError.code === 'EWORKSPACESCONFIG') {
    return null;
  }
  try {
    await loadRootOnlyActualTree(arb, { ...context, cache: {} });
  } catch (err) {
    return err && err.code === 'EOVERRIDE' ? err : null;
  }
  return null;
}

async function loadRootOnlyActualTree(arb, { fs, path, arboristLib, cache }) {
  if (!cache.loaded) {
    cache.loaded = true;
    try {
      cache.Node = require(path.join(arboristLib, 'node.js'));
      cache.realpath = require(path.join(arboristLib, 'realpath.js'));
      const loaderDir = path.join(arboristLib, 'arborist');
      const loaderSource = fs.readFileSync(path.join(loaderDir, 'load-actual.js'), 'utf8');
      if (/\brequire\('@npmcli\/package-json'\)/.test(loaderSource)) {
        const PackageJson = require(
          require.resolve('@npmcli/package-json', { paths: [loaderDir] }),
        );
        if (PackageJson && typeof PackageJson.normalize === 'function') {
          cache.readPkg = async (dir) => {
            try {
              return (await PackageJson.normalize(dir)).content;
            } catch (err) {
              if (err && err.code === 'EJSONPARSE') {
                err.path = path.join(dir, 'package.json');
              }
              throw err;
            }
          };
        }
      } else if (/\brequire\('read-package-json-fast'\)/.test(loaderSource)) {
        const rpj = require(require.resolve('read-package-json-fast', { paths: [loaderDir] }));
        if (typeof rpj === 'function') {
          cache.readPkg = (dir) => rpj(path.join(dir, 'package.json'));
        }
      }
    } catch (err) {
      debugLog(`linked loadActual skip unavailable: ${err && err.message}`);
      cache.Node = null;
      cache.realpath = null;
      cache.readPkg = null;
    }
  }
  if (
    typeof cache.Node !== 'function' ||
    typeof cache.realpath !== 'function' ||
    typeof cache.readPkg !== 'function'
  ) {
    return null;
  }
  const rpcache = arb[Symbol.for('realpathCache')] || new Map();
  const stcache = arb[Symbol.for('statCache')] || new Map();
  const real = await cache.realpath(arb.path, rpcache, stcache);
  if (path.normalize(arb.path) !== real) {
    return null;
  }
  const params = {
    installLinks: arb.installLinks,
    legacyPeerDeps: arb.legacyPeerDeps,
    path: arb.path,
    realpath: real,
    loadOverrides: true,
  };
  const readingHiddenLockfile = readHiddenLockfile(fs, path, arb.path);
  try {
    params.pkg = await cache.readPkg(real);
  } catch (err) {
    params.error = err;
  }
  const root = new cache.Node(params);
  root.assertRootOverrides();
  if (params.pkg && params.pkg.workspaces) {
    debugLog('linked loadActual skip fell back: project has workspaces');
    return null;
  }
  const hiddenLockfile = await readingHiddenLockfile;
  if (hiddenLockfile === null || !hiddenLockfileLoadsCleanly(hiddenLockfile, arb.path, path)) {
    debugLog('linked loadActual skip fell back: Hidden Lockfile needs npm loader');
    return null;
  }
  arb.actualTree = root;
  return root;
}
