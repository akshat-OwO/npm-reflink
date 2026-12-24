const SIGNATURES = 'sigstore';
const LOADS_SIGNATURES = "const sigstore = require('sigstore')\n";
const CHECKS_A_SIGNATURE = 'await sigstore.verify(bundle, options)\n';

let signaturesWait = false;

function isNodesOwnLoad(Module) {
  return isNodesOwnLoaderFunction(Module, '_load', function probeLoad(load, probe) {
    load.call(Module, 'npm-reflink-probe', probe, false);
  });
}

function onlyChecksSignatures(source) {
  const parts = source.split(SIGNATURES);
  return (
    parts.length === 4 &&
    source.split(LOADS_SIGNATURES).length === 2 &&
    source.split(CHECKS_A_SIGNATURE).length === 2
  );
}

function whenUsed(load) {
  let loaded;
  const module = () => (loaded ??= load());
  return new Proxy(
    {},
    {
      get: (_, name) => module()[name],
      set: (_, name, value) => Reflect.set(module(), name, value),
      has: (_, name) => name in module(),
      ownKeys: () => Reflect.ownKeys(module()),
      getOwnPropertyDescriptor: (_, name) => {
        const own = Reflect.getOwnPropertyDescriptor(module(), name);
        return own && { ...own, configurable: true };
      },
    },
  );
}

function loadSignaturesWhenUsed(npmDir) {
  if (signaturesWait) {
    return;
  }
  signaturesWait = true;
  const Module = require('node:module');
  if (process.platform === 'win32' || npmMayReplaceItself(npmDir) || !isNodesOwnLoad(Module)) {
    debugLog('npm loads its signature checks at once');
    return;
  }
  const fs = require('node:fs');
  const load = Module._load;
  let inUse = false;
  const canWait = (parent) => {
    const file = parent && parent.filename;
    if (
      typeof file !== 'string' ||
      !file.startsWith(`${npmDir}/node_modules/`) ||
      !file.endsWith('/node_modules/pacote/lib/registry.js')
    ) {
      return false;
    }
    try {
      const found = Module._resolveFilename(SIGNATURES, parent);
      return (
        found.startsWith(`${npmDir}/node_modules/`) &&
        Module._cache[found] === undefined &&
        onlyChecksSignatures(fs.readFileSync(file, 'utf8'))
      );
    } catch {
      return false;
    }
  };
  Module._load = function npmReflinkLoad(request, parent) {
    const arborist = `${npmDir}/node_modules/@npmcli/arborist/`;
    const isQueryCode = request === './query-selector-all.js';
    if (isQueryCode && parent && parent.filename.startsWith(arborist)) {
      const from = this;
      const wanted = arguments;
      let query;
      return function (...given) {
        query ??= load.apply(from, wanted);
        return query.apply(this, given);
      };
    }
    if (request !== SIGNATURES || inUse || !canWait(parent)) {
      return load.apply(this, arguments);
    }
    return whenUsed(() => {
      inUse = true;
      try {
        return parent.require(SIGNATURES);
      } finally {
        inUse = false;
      }
    });
  };
}
