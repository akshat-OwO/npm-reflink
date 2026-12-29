const SOCKS_PROTOCOLS = ['socks', 'socks4', 'socks4a', 'socks5', 'socks5h'];
const SOCKS_PROTOCOLS_SOURCE = [
  'SocksProxyAgent.protocols = [',
  "    'socks',",
  "    'socks4',",
  "    'socks4a',",
  "    'socks5',",
  "    'socks5h',",
  '];',
  '',
].join('\n');

const LOADED_WHEN_USED = [
  {
    request: 'sigstore',
    loadedBy: 'pacote/lib/registry.js',
    name: 'sigstore',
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
    uses: [
      "const querySelectorAll = require('./query-selector-all.js')\n",
      '  querySelectorAll (query, opts) {\n    return querySelectorAll(this, query, opts)\n  }\n',
    ],
    standIn: functionWhenUsed,
  },
  {
    request: 'tar',
    loadedBy: 'pacote/lib/fetcher.js',
    name: 'tar',
    uses: [
      "const tar = require('tar')\n",
      'const extractor = tar.x(this.#tarxOptions({ cwd: dest }))\n',
    ],
    standIn: moduleWhenUsed,
  },
  {
    request: 'tar',
    loadedBy: 'pacote/lib/dir.js',
    name: 'tar',
    uses: [
      "const tar = require('tar')\n",
      [
        '.then(files => tar.c(tarCreateOptions(this.package), files)\n',
        'const source = tar.c(options, files)\n',
      ],
    ],
    standIn: moduleWhenUsed,
  },
  {
    request: 'npm-packlist',
    loadedBy: 'pacote/lib/dir.js',
    name: 'packlist',
    uses: [
      "const packlist = require('npm-packlist')\n",
      [
        'return packlist(this.tree, { path: this.resolved, prefix, workspaces })\n',
        'return packlist(this.tree, { path: this.resolved, prefix, workspaces, ' +
          'globalIgnoreFile })\n',
      ],
    ],
    standIn: functionWhenUsed,
  },
  {
    request: '@npmcli/run-script',
    loadedBy: 'pacote/lib/dir.js',
    name: 'runScript',
    uses: ["const runScript = require('@npmcli/run-script')\n", 'return runScript({\n'],
    standIn: functionWhenUsed,
    unwrap: unwrapRunScript,
  },
  {
    request: '@npmcli/git',
    loadedBy: 'pacote/lib/git.js',
    name: 'git',
    uses: [
      "const git = require('@npmcli/git')\n",
      { text: 'if (er instanceof git.errors.GitPathspecError) {\n', count: 2 },
      'return git.revs(gitRemote, this.opts).then(remoteRefs => {\n',
      'return git.clone(repo, ref, tmp, { ...opts, spec })\n',
    ],
    standIn: moduleWhenUsed,
  },
  {
    request: 'glob',
    loadedBy: 'cacache/lib/util/glob.js',
    name: 'glob',
    uses: [
      "const { glob } = require('glob')\n",
      'module.exports = (path, options) => glob(globify(path), options)\n',
    ],
    standIn: namedFunctionsWhenUsed(['glob']),
  },
  {
    request: 'glob',
    loadedBy: '@npmcli/map-workspaces/lib/index.js',
    name: 'glob',
    uses: [
      "const { glob } = require('glob')\n",
      'let matches = await glob(patterns.map((p) => getGlobPattern(p)), getGlobOpts())\n',
    ],
    standIn: namedFunctionsWhenUsed(['glob']),
  },
  {
    request: 'socks-proxy-agent',
    loadedBy: '@npmcli/agent/lib/proxy.js',
    name: 'SocksProxyAgent',
    uses: [
      "const { SocksProxyAgent } = require('socks-proxy-agent')\n",
      'const SOCKS_PROTOCOLS = new Set(SocksProxyAgent.protocols)\n',
      'return SocksProxyAgent\n',
    ],
    target: {
      name: 'protocols',
      uses: [SOCKS_PROTOCOLS_SOURCE],
      checkStrings: true,
    },
    standIn: namedClassWhenUsed('SocksProxyAgent', { protocols: SOCKS_PROTOCOLS }),
  },
  {
    request: 'http-proxy-agent',
    loadedBy: '@npmcli/agent/lib/proxy.js',
    name: 'HttpProxyAgent',
    uses: [
      "const { HttpProxyAgent } = require('http-proxy-agent')\n",
      'return [HttpProxyAgent, HttpsProxyAgent]\n',
    ],
    standIn: namedClassWhenUsed('HttpProxyAgent'),
  },
  {
    request: 'https-proxy-agent',
    loadedBy: '@npmcli/agent/lib/proxy.js',
    name: 'HttpsProxyAgent',
    uses: [
      "const { HttpsProxyAgent } = require('https-proxy-agent')\n",
      'return [HttpProxyAgent, HttpsProxyAgent]\n',
    ],
    standIn: namedClassWhenUsed('HttpsProxyAgent'),
  },
];

const RARE_BY_REQUEST = new Map();
for (const entry of LOADED_WHEN_USED) {
  let list = RARE_BY_REQUEST.get(entry.request);
  if (!list) {
    list = [];
    RARE_BY_REQUEST.set(entry.request, list);
  }
  list.push(entry);
}

let rareModulesWait = false;

function isNodesOwnLoad(Module) {
  return isNodesOwnLoaderFunction(Module, '_load', function probeLoad(load, probe) {
    load.call(Module, 'npm-reflink-probe', probe, false);
  });
}

function blankKeepNewlines(text) {
  return text.replace(/[^\n]/g, ' ');
}

function maskJsSource(source) {
  const text = source.includes('\r\n') ? source.replace(/\r\n/g, '\n') : source;
  const n = text.length;
  const special = /[/'"`{}]/g;
  const braces = [];
  let noComments = '';
  let codeOnly = '';
  let i = 0;
  while (i < n) {
    special.lastIndex = i;
    const found = special.exec(text);
    if (!found) {
      const rest = text.slice(i);
      noComments += rest;
      codeOnly += rest;
      break;
    }
    const chunk = text.slice(i, found.index);
    noComments += chunk;
    codeOnly += chunk;
    i = found.index;
    const c = text[i];
    const next = text[i + 1];
    if (c === '/' && next === '/') {
      const nl = text.indexOf('\n', i);
      const end = nl === -1 ? n : nl;
      const blank = ' '.repeat(end - i);
      noComments += blank;
      codeOnly += blank;
      i = end;
    } else if (c === '/' && next === '*') {
      const close = text.indexOf('*/', i + 2);
      if (close === -1) {
        return null;
      }
      const blank = blankKeepNewlines(text.slice(i, close + 2));
      noComments += blank;
      codeOnly += blank;
      i = close + 2;
    } else if (c === "'" || c === '"') {
      let j = i + 1;
      while (j < n && text[j] !== c) {
        if (text[j] === '\n') {
          return null;
        }
        j += text[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      const lit = text.slice(i, j + 1);
      noComments += lit;
      codeOnly += `${c}${' '.repeat(lit.length - 2)}${c}`;
      i = j + 1;
    } else if (c === '`' || (c === '}' && braces[braces.length - 1] === '`')) {
      if (c === '}') {
        braces.pop();
      }
      let j = i + 1;
      while (j < n && text[j] !== '`' && !(text[j] === '$' && text[j + 1] === '{')) {
        j += text[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      if (text[j] === '`') {
        const lit = text.slice(i, j + 1);
        noComments += lit;
        codeOnly += `${c}${blankKeepNewlines(lit.slice(1, -1))}\``;
        i = j + 1;
      } else {
        braces.push('`');
        const lit = text.slice(i, j + 2);
        noComments += lit;
        codeOnly += `${c}${blankKeepNewlines(lit.slice(1, -2))}\${`;
        i = j + 2;
      }
    } else if (c === '/' && regexMayStartAfter(noComments)) {
      let j = i + 1;
      let inClass = false;
      while (j < n && (inClass || text[j] !== '/')) {
        if (text[j] === '\n') {
          return null;
        }
        if (text[j] === '\\') {
          j += 1;
        } else if (text[j] === '[') {
          inClass = true;
        } else if (text[j] === ']') {
          inClass = false;
        }
        j += 1;
      }
      if (j >= n) {
        return null;
      }
      j += 1;
      while (j < n && /[a-z]/i.test(text[j])) {
        j += 1;
      }
      const lit = text.slice(i, j);
      noComments += lit;
      codeOnly += ' '.repeat(lit.length);
      i = j;
    } else {
      if (c === '{') {
        braces.push('{');
      } else if (c === '}' && braces.pop() !== '{') {
        return null;
      }
      noComments += c;
      codeOnly += c;
      i += 1;
    }
  }
  if (braces.length !== 0) {
    return null;
  }
  return { noComments, codeOnly };
}

function hasOnlyKnownUses(masked, { name, uses, checkStrings = false }) {
  if (masked === null) {
    return false;
  }
  const { noComments } = masked;
  let remaining = masked.codeOnly;
  let remainingText = checkStrings ? noComments : null;
  const ident = new RegExp(`\\b${name}\\b`);
  for (const use of uses) {
    const variants = Array.isArray(use) ? use : [typeof use === 'string' ? use : use.text];
    const expected = typeof use === 'object' && !Array.isArray(use) ? use.count : 1;
    let matched = 0;
    for (const text of variants) {
      for (
        let at = noComments.indexOf(text);
        at !== -1;
        at = noComments.indexOf(text, at + text.length)
      ) {
        if (
          (at > 0 && !/[ \t\n]/.test(noComments[at - 1])) ||
          !ident.test(remaining.slice(at, at + text.length))
        ) {
          return false;
        }
        const blank = ' '.repeat(text.length);
        remaining = remaining.slice(0, at) + blank + remaining.slice(at + text.length);
        if (remainingText !== null) {
          remainingText =
            remainingText.slice(0, at) + blank + remainingText.slice(at + text.length);
        }
        matched += 1;
      }
    }
    if (matched !== expected) {
      return false;
    }
  }
  return !ident.test(remaining) && (remainingText === null || !ident.test(remainingText));
}

function unwrapRunScript(mod) {
  return (mod && mod.npmReflinkOriginalRunScript) || mod;
}

function functionWhenUsed(load) {
  return (...args) => load()(...args);
}

function namedFunctionsWhenUsed(names) {
  return (load) => {
    const standIn = {};
    for (const name of names) {
      standIn[name] = (...args) => load()[name](...args);
    }
    return standIn;
  };
}

function namedClassWhenUsed(exportName, knownProps) {
  return (load) => {
    let ctor;
    const real = () => (ctor ??= load()[exportName]);
    const proxy = new Proxy(function () {}, {
      construct(_, args, newTarget) {
        const Ctor = real();
        return Reflect.construct(Ctor, args, newTarget === proxy ? Ctor : newTarget);
      },
      apply(_, thisArg, args) {
        return Reflect.apply(real(), thisArg, args);
      },
      get(_, prop, receiver) {
        if (ctor === undefined && knownProps && Object.hasOwn(knownProps, prop)) {
          const value = knownProps[prop];
          return Array.isArray(value) ? value.slice() : value;
        }
        const Ctor = real();
        return Reflect.get(Ctor, prop, receiver === proxy ? Ctor : receiver);
      },
      set(_, prop, value, receiver) {
        const Ctor = real();
        return Reflect.set(Ctor, prop, value, receiver === proxy ? Ctor : receiver);
      },
      has(_, prop) {
        return prop in real();
      },
      ownKeys() {
        const keys = Reflect.ownKeys(real());
        return keys.includes('prototype') ? keys : [...keys, 'prototype'];
      },
      getOwnPropertyDescriptor(_, prop) {
        const own = Reflect.getOwnPropertyDescriptor(real(), prop);
        if (!own) {
          return undefined;
        }
        return prop === 'prototype'
          ? { ...own, writable: true, configurable: false }
          : { ...own, configurable: true };
      },
      getPrototypeOf() {
        return Reflect.getPrototypeOf(real());
      },
    });
    return { [exportName]: proxy };
  };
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
  const maskedFiles = new Map();
  const readMasked = (file) => {
    if (!maskedFiles.has(file)) {
      maskedFiles.set(file, maskJsSource(fs.readFileSync(file, 'utf8')));
    }
    return maskedFiles.get(file);
  };
  let inUse = false;
  const matchRare = (candidates, parent) => {
    const file = parent && parent.filename;
    if (typeof file !== 'string' || !file.startsWith(`${npmDir}/node_modules/`)) {
      return null;
    }
    const rare = candidates.find((known) => file.endsWith(`/node_modules/${known.loadedBy}`));
    if (rare === undefined) {
      return null;
    }
    try {
      const found = Module._resolveFilename(rare.request, parent);
      if (
        !found.startsWith(`${npmDir}/node_modules/`) ||
        Module._cache[found] !== undefined ||
        !hasOnlyKnownUses(readMasked(file), rare)
      ) {
        return null;
      }
      if (rare.target && !hasOnlyKnownUses(readMasked(found), rare.target)) {
        return null;
      }
      return rare;
    } catch {
      return null;
    }
  };
  Module._load = function npmReflinkLoad(request, parent) {
    const candidates = RARE_BY_REQUEST.get(request);
    if (candidates === undefined || inUse) {
      return load.apply(this, arguments);
    }
    const rare = matchRare(candidates, parent);
    if (rare === null) {
      return load.apply(this, arguments);
    }
    let loaded;
    const loadNow = () => {
      inUse = true;
      try {
        const mod = parent.require(request);
        return rare.unwrap ? rare.unwrap(mod) : mod;
      } finally {
        inUse = false;
      }
    };
    return rare.standIn(() => (loaded ??= loadNow()));
  };
}
