const RESOLVE_TARBALLS_RESOLVING = 15;
const RESOLVE_HEAP_SHARE = 0.5;
const DEP_PROD = 1;
const DEP_REQUIRED = 2;
const DEP_INSTALLABLE = 4;
const DEP_NOT_PEER = 8;
const DEP_ALL = DEP_PROD | DEP_REQUIRED | DEP_INSTALLABLE | DEP_NOT_PEER;
const DEP_CROSS_REGISTRY = 16;
const DEP_FIELDS = ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies'];

function resolutionPrefetchOff(env = process.env) {
  if (env.NPM_REFLINK_PREFETCH === '0') {
    return 'NPM_REFLINK_PREFETCH=0';
  }
  if (env.NPM_REFLINK_RESOLVE_PREFETCH === '0') {
    return 'NPM_REFLINK_RESOLVE_PREFETCH=0';
  }
  return null;
}

function onFirstUse(read) {
  let value;
  return () => (value === undefined ? (value = read()) : value);
}

function exemptsRewrittenUrls(fs, path, arboristLib) {
  try {
    const reify = fs.readFileSync(path.join(arboristLib, 'arborist', 'reify.js'), 'utf8');
    return (
      reify.includes('new URL(this.#registryResolved(node.resolved))') &&
      reify.includes('new URL(this.options.replaceRegistryHost)')
    );
  } catch {
    return false;
  }
}

function loadResolutionDeps(fs, path, npmDir, arboristLib) {
  const load = (name) => require(require.resolve(name, { paths: [npmDir] }));
  const deps = {
    npa: load('npm-package-arg'),
    pickManifest: load('npm-pick-manifest'),
    semver: load('semver'),
    checkPlatform: load('npm-install-checks').checkPlatform,
    mapWorkspaces: load('@npmcli/map-workspaces'),
    pickRegistry: load('npm-registry-fetch').pickRegistry,
    releaseAge: null,
    rewritesRegistryExemption: onFirstUse(() => exemptsRewrittenUrls(fs, path, arboristLib)),
  };
  try {
    deps.releaseAge = require(path.join(arboristLib, 'release-age-exclude.js'));
  } catch {
  }
  if (
    typeof deps.npa !== 'function' ||
    typeof deps.pickManifest !== 'function' ||
    typeof deps.pickRegistry !== 'function'
  ) {
    throw new Error('unsupported npm-package-arg, npm-pick-manifest or npm-registry-fetch');
  }
  return deps;
}

function rootOverrides(npa, pkg) {
  const out = new Map();
  const overrides =
    pkg && typeof pkg.overrides === 'object' && pkg.overrides ? pkg.overrides : null;
  if (!overrides) {
    return out;
  }
  const rootSpec = (name) => {
    for (const field of DEP_FIELDS) {
      const value = pkg[field] && pkg[field][name];
      if (typeof value === 'string') {
        return value;
      }
    }
    return null;
  };
  for (const [key, raw] of Object.entries(overrides)) {
    let value =
      typeof raw === 'string'
        ? raw
        : raw && typeof raw === 'object' && typeof raw['.'] === 'string'
          ? raw['.']
          : null;
    if (value && value.startsWith('$')) {
      value = rootSpec(value.slice(1));
    }
    let parsed;
    try {
      parsed = npa(key);
    } catch {
      continue;
    }
    if (!value || !parsed.name) {
      continue;
    }
    const range =
      (parsed.type === 'range' || parsed.type === 'version') && parsed.fetchSpec !== '*'
        ? parsed.fetchSpec
        : null;
    if (!out.has(parsed.name)) {
      out.set(parsed.name, []);
    }
    out.get(parsed.name).push({ range, value });
  }
  return out;
}

function urlOverrides(npa, pkg) {
  const names = new Set();
  const urls = new Set();
  const addSpec = (name, spec) => {
    try {
      const parsed = npa.resolve(name, spec);
      if (parsed.type === 'remote') {
        names.add(name);
        urls.add(parsed.fetchSpec);
      }
    } catch {
      names.add(name);
    }
  };
  const addReference = (name, ref) => {
    const specs = DEP_FIELDS.map((field) => pkg[field]?.[ref]).filter(
      (spec) => typeof spec === 'string',
    );
    if (specs.length === 0) {
      names.add(name);
    }
    for (const spec of specs) {
      addSpec(name, spec);
    }
  };
  const visit = (rules, parent) => {
    for (const [key, value] of Object.entries(rules)) {
      let name = parent;
      if (key !== '.') {
        try {
          name = npa(key).name;
        } catch {
          continue;
        }
      }
      if (value && typeof value === 'object') {
        visit(value, name);
      } else if (typeof value === 'string' && name) {
        if (value.startsWith('$')) {
          addReference(name, value.slice(1));
        } else {
          addSpec(name, value);
        }
      }
    }
  };
  if (pkg && typeof pkg.overrides === 'object' && pkg.overrides) {
    visit(pkg.overrides, null);
  }
  return { names, urls };
}

async function readLockedPackages(fs, path, root) {
  for (const file of [
    'npm-shrinkwrap.json',
    'package-lock.json',
    'node_modules/.package-lock.json',
  ]) {
    const hidden = file.startsWith('node_modules/');
    let text;
    try {
      text = await fs.promises.readFile(path.join(root, file), 'utf8');
    } catch {
      continue;
    }
    try {
      const lock = JSON.parse(text);
      if (lock && lock.packages && typeof lock.packages === 'object') {
        return { packages: lock.packages, hidden };
      }
      if (lock && lock.dependencies && typeof lock.dependencies === 'object') {
        const packages = {};
        for (const [name, dep] of Object.entries(lock.dependencies)) {
          if (dep && typeof dep.version === 'string') {
            packages[`node_modules/${name}`] = { version: dep.version };
          }
        }
        return { packages, hidden };
      }
    } catch {}
    return null;
  }
  return null;
}

function lockedInstallSet(packages, installable, isRegistrySpec) {
  const visited = new Set();
  const reached = new Set();
  const nonRegistry = new Set();
  const queue = [];
  const reach = (location) => {
    let at = location;
    for (let hops = 0; hops < 8; hops += 1) {
      const entry = packages[at];
      if (!entry || typeof entry !== 'object' || visited.has(at)) {
        return;
      }
      visited.add(at);
      if (entry.link && typeof entry.resolved === 'string') {
        at = entry.resolved;
        continue;
      }
      if (at !== '' && !installable(entry)) {
        return;
      }
      reached.add(at);
      queue.push(at);
      return;
    }
  };
  const resolve = (from, name) => {
    let base = from;
    for (;;) {
      const candidate = `${base ? `${base}/` : ''}node_modules/${name}`;
      if (Object.hasOwn(packages, candidate)) {
        return candidate;
      }
      if (!base) {
        return null;
      }
      const up = base.lastIndexOf('/node_modules/');
      base = up === -1 ? '' : base.slice(0, up);
    }
  };
  reach('');
  for (const location of Object.keys(packages)) {
    if (location !== '' && !location.includes('node_modules/')) {
      reach(location);
    }
  }
  while (queue.length > 0) {
    const from = queue.shift();
    const entry = packages[from];
    const names = new Map();
    const fields = from.includes('node_modules/')
      ? ['dependencies', 'optionalDependencies', 'peerDependencies']
      : DEP_FIELDS;
    for (const field of fields) {
      if (entry[field] && typeof entry[field] === 'object') {
        for (const [name, spec] of Object.entries(entry[field])) {
          names.set(name, names.get(name) !== false && isRegistrySpec(name, spec));
        }
      }
    }
    for (const [name, registry] of names) {
      const to = resolve(from, name);
      if (to) {
        if (!registry) {
          nonRegistry.add(to);
        }
        reach(to);
      }
    }
  }
  return { reached, nonRegistry };
}

function linkedStoreIntegrities(packages) {
  const out = new Set();
  if (!packages || typeof packages !== 'object') {
    return out;
  }
  for (const [location, entry] of Object.entries(packages)) {
    if (
      !location.startsWith('node_modules/.store/') ||
      !entry ||
      typeof entry !== 'object' ||
      entry.link
    ) {
      continue;
    }
    const sha512 = pickSha512(entry.integrity);
    if (sha512) {
      out.add(sha512);
    }
  }
  return out;
}

function unrewrittenByRegistryHost(url, opts) {
  const rrh =
    !opts.replaceRegistryHost || opts.replaceRegistryHost === 'npmjs'
      ? 'registry.npmjs.org'
      : String(opts.replaceRegistryHost);
  if (rrh === 'never') {
    return true;
  }
  let registry;
  try {
    registry = new URL(opts.registry || 'https://registry.npmjs.org');
  } catch {
    return false;
  }
  const registryPath = registry.pathname.replace(/\/$/, '');
  const hasPrefix = (pathname, prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`);
  if ((rrh === 'always' || rrh === url.host) && new URL(url.pathname, registry).href !== url.href) {
    return false;
  }
  let match = null;
  try {
    match = new URL(rrh);
  } catch {
    match = null;
  }
  const matchHost = match ? match.hostname : rrh;
  const matchPath = match ? match.pathname.replace(/\/$/, '') : null;
  if (
    (rrh === 'always' || matchHost === url.hostname) &&
    (!matchPath || hasPrefix(url.pathname, matchPath))
  ) {
    const moved = new URL(url.href);
    moved.protocol = registry.protocol;
    moved.hostname = registry.hostname;
    moved.port = registry.port;
    if (matchPath) {
      moved.pathname = registryPath + url.pathname.slice(matchPath.length);
    } else if (registryPath && !hasPrefix(url.pathname, registryPath)) {
      moved.pathname = registryPath + url.pathname;
    }
    if (moved.href !== url.href) {
      return false;
    }
  }
  return true;
}

function rewriteRegistryResolved(resolved, opts) {
  let resolvedUrl;
  let registryUrl;
  try {
    resolvedUrl = new URL(resolved);
    const rawRegistry = opts.registry || 'https://registry.npmjs.org';
    registryUrl = new URL(`${rawRegistry.replace(/(?<!\/)\/+$/, '')}/`);
  } catch {
    return null;
  }
  if (
    (resolvedUrl.protocol !== 'http:' && resolvedUrl.protocol !== 'https:') ||
    (registryUrl.protocol !== 'http:' && registryUrl.protocol !== 'https:')
  ) {
    return null;
  }
  const rrh =
    !opts.replaceRegistryHost || opts.replaceRegistryHost === 'npmjs'
      ? 'registry.npmjs.org'
      : String(opts.replaceRegistryHost);
  if (rrh === 'never') {
    return resolved;
  }
  const registryPath = registryUrl.pathname.replace(/\/$/, '');
  let matchUrl = null;
  try {
    matchUrl = new URL(rrh);
  } catch {
    matchUrl = null;
  }
  const matchHost = matchUrl ? matchUrl.hostname : rrh;
  const matchPath = matchUrl ? matchUrl.pathname.replace(/\/$/, '') : null;
  const hasPathPrefix = (pathname, prefix) =>
    pathname === prefix || pathname.startsWith(`${prefix}/`);
  const hostMatches = rrh === 'always' || matchHost === resolvedUrl.hostname;
  const pathMatches = !matchPath || hasPathPrefix(resolvedUrl.pathname, matchPath);
  if (!hostMatches || !pathMatches) {
    return resolved;
  }
  resolvedUrl.protocol = registryUrl.protocol;
  resolvedUrl.hostname = registryUrl.hostname;
  resolvedUrl.port = registryUrl.port;
  if (matchPath) {
    resolvedUrl.pathname = registryPath + resolvedUrl.pathname.slice(matchPath.length);
  } else if (registryPath && !hasPathPrefix(resolvedUrl.pathname, registryPath)) {
    resolvedUrl.pathname = registryPath + resolvedUrl.pathname;
  }
  return resolvedUrl.toString();
}

function registryExemption(name, resolved, registryEdges, opts, pickRegistry, rewrite = true) {
  if (!registryEdges || !resolved) {
    return false;
  }
  try {
    const effective = rewrite ? rewriteRegistryResolved(resolved, opts) : resolved;
    if (!effective) {
      return false;
    }
    const resolvedUrl = new URL(effective);
    if (resolvedUrl.protocol !== 'http:' && resolvedUrl.protocol !== 'https:') {
      return false;
    }
    if (!rewrite && !unrewrittenByRegistryHost(resolvedUrl, opts)) {
      return false;
    }
    const registry = new URL(pickRegistry(name, opts));
    if (registry.protocol !== 'http:' && registry.protocol !== 'https:') {
      return false;
    }
    const registryPath = registry.pathname.replace(/\/?$/, '/');
    return (
      resolvedUrl.origin === registry.origin &&
      (registryPath === '/' || resolvedUrl.pathname.startsWith(registryPath))
    );
  } catch {
    return false;
  }
}
