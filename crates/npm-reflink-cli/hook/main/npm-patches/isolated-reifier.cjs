function indexIdealTreeIntegrity(tree, index) {
  if (!tree || !tree.inventory || typeof tree.inventory.values !== 'function') {
    return;
  }
  for (const node of tree.inventory.values()) {
    const resolved = node && node.resolved;
    const integrity = node && pickSha512(node.integrity);
    if (typeof resolved !== 'string' || !integrity) {
      continue;
    }
    if (!index.has(resolved)) {
      index.set(resolved, integrity);
    } else if (index.get(resolved) !== integrity) {
      index.set(resolved, null);
    }
  }
}

function patchCreateIsolatedTree(npmDir, index) {
  let Arborist;
  try {
    Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  } catch (err) {
    debugLog(`linked integrity index disabled: cannot load arborist (${err && err.message})`);
    return;
  }
  const proto = Arborist && Arborist.prototype;
  if (!proto) {
    return;
  }
  for (const key of ['createIsolatedTree', Symbol.for('createIsolatedTree')]) {
    const original = proto[key];
    if (typeof original !== 'function' || original.npmReflinkExtractHook) {
      continue;
    }
    const wrapped = function npmReflinkCreateIsolatedTree(...args) {
      try {
        indexIdealTreeIntegrity(args[0] || this.idealTree, index);
      } catch (err) {
        debugLog(`linked integrity index failed: ${err && err.message}`);
      }
      return original.apply(this, args);
    };
    wrapped.npmReflinkExtractHook = true;
    proto[key] = wrapped;
  }
}

const GETKEY_TEXT_NPM_11 = [
  "const getKey = (startNode) => {",
  "  const deps = []",
  "  const branch = []",
  "  depth({",
  "    tree: startNode,",
  "    getChildren: node => node.dependencies,",
  "    visit: node => {",
  "      branch.push(`${node.packageName}@${node.version}`)",
  "      deps.push(`${branch.join('->')}::${node.resolved}`)",
  "    },",
  "    leave: () => {",
  "      branch.pop()",
  "    },",
  "  })",
  "  deps.sort()",
  "  // TODO these replaces were originally to deal with node 14" +
    " not supporting base64url and likely don't need to happen anymore",
  "  // Changing this is a pretty significant breaking change, but" +
    " removing parts of the hash increases collision possibilities (even if slight).",
  "  const hash = crypto.createHash('shake256', { outputLength: 16 })",
  "    .update(deps.join(','))",
  "    .digest('base64')",
  "    .replace(/\\+/g, '-')",
  "    .replace(/\\//g, '_')",
  "    .replace(/=+$/m, '')",
  "  return `${startNode.packageName}@${startNode.version}-${hash}`",
  "}",
].join('\n');
const GETKEY_TEXT_NPM_12 = [
  "const getKey = (startNode) => {",
  "  const deps = []",
  "  const branch = []",
  "  depth({",
  "    tree: startNode,",
  "    getChildren: node => node.dependencies,",
  "    visit: node => {",
  "      branch.push(`${node.packageName}@${node.version}`)",
  "      // a patch changes the materialized contents, so it must change the store key.",
  "      // the patch segment is only appended when present, so unpatched keys are unchanged.",
  "      const patch = node.patched ? `::patch:${node.patched.integrity}` : ''",
  "      deps.push(`${branch.join('->')}::${node.resolved}${patch}`)",
  "    },",
  "    leave: () => {",
  "      branch.pop()",
  "    },",
  "  })",
  "  deps.sort()",
  "  // TODO these replaces were originally to deal with node 14" +
    " not supporting base64url and likely don't need to happen anymore",
  "  // Changing this is a pretty significant breaking change, but" +
    " removing parts of the hash increases collision possibilities (even if slight).",
  "  const hash = crypto.createHash('shake256', { outputLength: 16 })",
  "    .update(deps.join(','))",
  "    .digest('base64')",
  "    .replace(/\\+/g, '-')",
  "    .replace(/\\//g, '_')",
  "    .replace(/=+$/m, '')",
  "  // a patched entry gets a distinct, identifiable side-store" +
    " key so unpatched consumers keep sharing the original",
  "  const patchSuffix = startNode.patched ? '+patch' : ''",
  "  return `${startNode.packageName}@${startNode.version}-${hash}${patchSuffix}`",
  "}",
].join('\n');
const GETKEY_METHOD_TEXTS = [GETKEY_TEXT_NPM_11, GETKEY_TEXT_NPM_12];
function getKeyTexts() {
  return GETKEY_METHOD_TEXTS;
}

const GETKEY_HEADER = 'const getKey = (startNode) => {';

const countOf = (source, text) => {
  let count = 0;
  for (let at = source.indexOf(text); at !== -1; at = source.indexOf(text, at + text.length)) {
    count += 1;
  }
  return count;
};

function npmReflinkCachedGetKey(startNode, compute) {
  const state =
    npmReflinkCachedGetKey.state ||
    (npmReflinkCachedGetKey.state = { keys: new WeakMap(), records: new WeakMap() });
  if (typeof startNode !== 'object' || startNode === null) {
    return compute(startNode);
  }
  const primitive = (value) =>
    value === null || (typeof value !== 'object' && typeof value !== 'function');
  const nodes = [startNode];
  const seen = new Set(nodes);
  for (let i = 0; i < nodes.length; i += 1) {
    const node = nodes[i];
    if (
      !primitive(node.packageName) ||
      !primitive(node.version) ||
      !primitive(node.resolved) ||
      (node.patched && !primitive(node.patched.integrity))
    ) {
      return compute(startNode);
    }
    const deps = node.dependencies;
    if (deps === undefined || deps === null) {
      continue;
    }
    if (!Array.isArray(deps)) {
      return compute(startNode);
    }
    for (const dep of deps) {
      if (typeof dep !== 'object' || dep === null) {
        return compute(startNode);
      }
      if (!seen.has(dep)) {
        seen.add(dep);
        nodes.push(dep);
      }
    }
  }
  const unchanged = (record, node) => {
    const deps = node.dependencies;
    if (
      record.packageName !== node.packageName ||
      record.version !== node.version ||
      record.resolved !== node.resolved ||
      record.patched !== node.patched ||
      record.patchedIntegrity !== (node.patched ? node.patched.integrity : undefined) ||
      record.dependencies !== deps
    ) {
      return false;
    }
    if (!Array.isArray(deps)) {
      return true;
    }
    if (record.children.length !== deps.length) {
      return false;
    }
    for (let i = 0; i < deps.length; i += 1) {
      if (record.children[i] !== deps[i]) {
        return false;
      }
    }
    return true;
  };
  const cached = state.keys.get(startNode);
  let consistent = true;
  for (const node of nodes) {
    const record = state.records.get(node);
    if (record === undefined ? cached !== undefined : !unchanged(record, node)) {
      consistent = false;
      break;
    }
  }
  if (cached !== undefined && consistent) {
    return cached;
  }
  if (!consistent) {
    state.keys = new WeakMap();
    state.records = new WeakMap();
  }
  const key = compute(startNode);
  for (const node of nodes) {
    if (!state.records.has(node)) {
      const deps = node.dependencies;
      state.records.set(node, {
        packageName: node.packageName,
        version: node.version,
        resolved: node.resolved,
        patched: node.patched,
        patchedIntegrity: node.patched ? node.patched.integrity : undefined,
        dependencies: deps,
        children: Array.isArray(deps) ? deps.slice() : null,
      });
    }
  }
  state.keys.set(startNode, key);
  return key;
}

function patchIsolatedReifierSource(source) {
  if (typeof source !== 'string' || source.includes('npmReflink')) {
    return null;
  }
  const text = GETKEY_METHOD_TEXTS.find((candidate) => countOf(source, candidate) === 1);
  if (!text) {
    return null;
  }
  const defAt = source.indexOf(text);
  const header =
    'const getKey = (startNode) => npmReflinkCachedGetKey(startNode, npmReflinkGetKeyUncached); ' +
    'const npmReflinkGetKeyUncached = (startNode) => {';
  return (
    source.slice(0, defAt) +
    header +
    text.slice(GETKEY_HEADER.length) +
    source.slice(defAt + text.length) +
    `\n${npmReflinkCachedGetKey.toString()}\n`
  );
}

function preloadIsolatedReifier(fs, path, npmDir) {
  let file;
  try {
    const arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    file = path.join(arboristLib, 'arborist', 'isolated-reifier.js');
  } catch (err) {
    debugLog(`getKey cache not applied: cannot resolve arborist (${err && err.message})`);
    return;
  }
  if (require.cache[file]) {
    debugLog('getKey cache not applied: isolated-reifier.js already loaded');
    return;
  }
  let patched = null;
  try {
    patched = patchIsolatedReifierSource(fs.readFileSync(file, 'utf8'));
  } catch (err) {
    debugLog(`getKey cache not applied: cannot read isolated-reifier.js (${err && err.message})`);
    return;
  }
  if (patched === null) {
    debugLog('getKey cache not applied: unsupported isolated-reifier.js');
    return;
  }
  const Module = require('node:module');
  const mod = new Module(file, null);
  mod.filename = file;
  mod.paths = Module._nodeModulePaths(path.dirname(file));
  require.cache[file] = mod;
  try {
    mod._compile(patched, file);
    mod.loaded = true;
  } catch (err) {
    delete require.cache[file];
    debugLog(`getKey cache not applied: ${err && err.message}`);
    return;
  }
  debugLog('getKey cache applied');
}
