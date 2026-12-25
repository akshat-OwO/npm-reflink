const LOADED_WHEN_USED = [
  {
    request: 'sigstore',
    loadedBy: 'pacote/lib/registry.js',
    name: 'sigstore',
    mentions: 3,
    uses: [
      "const sigstore = require('sigstore')\n",
      'await sigstore.verify(bundle, options)\n',
    ],
    standIn: moduleWhenUsed,
  },
  {
    request: './query-selector-all.js',
    loadedBy: '@npmcli/arborist/lib/node.js',
    name: 'querySelectorAll',
    mentions: 4,
    uses: [
      "const querySelectorAll = require('./query-selector-all.js')\n",
      '// this object gives querySelectorAll somewhere to stash context about a node\n',
      '  querySelectorAll (query, opts) {\n    return querySelectorAll(this, query, opts)\n  }\n',
    ],
    standIn: functionWhenUsed,
  },
];

let rareModulesWait = false;

function isNodesOwnLoad(Module) {
  return isNodesOwnLoaderFunction(Module, '_load', function probeLoad(load, probe) {
    load.call(Module, 'npm-reflink-probe', probe, false);
  });
}

function hasOnlyKnownUses(source, { name, mentions, uses }) {
  return (
    source.split(name).length === mentions + 1 &&
    uses.every((text) => source.split(text).length === 2)
  );
}

function functionWhenUsed(load) {
  return (...args) => load()(...args);
}

function moduleWhenUsed(load) {
  return new Proxy(
    {},
    {
      get: (_, name) => load()[name],
      set: (_, name, value) => Reflect.set(load(), name, value),
      has: (_, name) => name in load(),
      ownKeys: () => Reflect.ownKeys(load()),
      getOwnPropertyDescriptor: (_, name) => {
        const own = Reflect.getOwnPropertyDescriptor(load(), name);
        return own && { ...own, configurable: true };
      },
    },
  );
}

function loadRareModulesWhenUsed(npmDir) {
  if (rareModulesWait) {
    return;
  }
  rareModulesWait = true;
  const Module = require('node:module');
  if (process.platform === 'win32' || npmMayReplaceItself(npmDir) || !isNodesOwnLoad(Module)) {
    debugLog('npm loads the modules it rarely uses at once');
    return;
  }
  const fs = require('node:fs');
  const load = Module._load;
  let inUse = false;
  const canWait = (rare, parent) => {
    const file = parent && parent.filename;
    if (
      typeof file !== 'string' ||
      !file.startsWith(`${npmDir}/node_modules/`) ||
      !file.endsWith(`/node_modules/${rare.loadedBy}`)
    ) {
      return false;
    }
    try {
      const found = Module._resolveFilename(rare.request, parent);
      return (
        found.startsWith(`${npmDir}/node_modules/`) &&
        Module._cache[found] === undefined &&
        hasOnlyKnownUses(fs.readFileSync(file, 'utf8'), rare)
      );
    } catch {
      return false;
    }
  };
  Module._load = function npmReflinkLoad(request, parent) {
    const rare = LOADED_WHEN_USED.find((known) => known.request === request);
    if (rare === undefined || inUse || !canWait(rare, parent)) {
      return load.apply(this, arguments);
    }
    let loaded;
    const loadNow = () => {
      inUse = true;
      try {
        return parent.require(request);
      } finally {
        inUse = false;
      }
    };
    return rare.standIn(() => (loaded ??= loadNow()));
  };
}
