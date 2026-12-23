function isPlainJsonObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function postResolveOptionsDecline(arb, options = {}, env = process.env) {
  if (!arb || typeof arb !== 'object' || typeof arb.path !== 'string' || arb.path === '') {
    return 'no project path';
  }
  const base = isPlainJsonObject(arb.options) ? arb.options : {};
  const call = isPlainJsonObject(options) ? options : {};
  const opts = { ...base, ...call };
  const named = (value) => (Array.isArray(value) ? value.length > 0 : Boolean(value));
  if (env.npm_command !== 'install' && env.npm_command !== 'ci') {
    return `npm ${env.npm_command || 'without a command'}`;
  }
  if (opts.global) {
    return 'global install';
  }
  if (opts.dryRun) {
    return 'dry run';
  }
  if (opts.packageLockOnly) {
    return 'package-lock-only';
  }
  if (named(call.add)) {
    return 'packages named on the command line';
  }
  if (named(call.rm)) {
    return 'packages removed';
  }
  if (opts.update) {
    return 'update';
  }
  if (opts.workspacesEnabled === false || named(opts.workspaces)) {
    return 'workspace filter';
  }
  if (opts.json || env.npm_config_json === 'true') {
    return 'json output';
  }
  if (env.npm_config_long === 'true') {
    return 'long output';
  }
  if (arb.actualTree) {
    return 'actual tree already loaded';
  }
  return null;
}

function postResolveTreeDecline(arb, tree, { ignoreScripts = false } = {}) {
  if (!tree || !tree.inventory || !tree.meta || !tree.package) {
    return 'no ideal tree';
  }
  if (arb.explicitRequests && arb.explicitRequests.size > 0) {
    return 'explicit requests';
  }
  for (const name of ['resolvedAdd', 'updateNames']) {
    const list = arb[Symbol.for(name)];
    if (Array.isArray(list) && list.length > 0) {
      return name;
    }
  }
  if (arb[Symbol.for('updateAll')]) {
    return 'updateAll';
  }
  const trash = arb[Symbol.for('trashList')];
  if (trash && trash.size > 0) {
    return 'trash list';
  }
  const { meta } = tree;
  if (typeof meta.filename !== 'string' || !/(^|[\\/])package-lock\.json$/.test(meta.filename)) {
    return `lockfile ${meta.filename}`;
  }
  if (meta.packageExtensionsHash || meta.npmExtensionHash) {
    return 'manifest extensions';
  }
  const scripts = isPlainJsonObject(tree.package.scripts) ? tree.package.scripts : {};
  if (
    !ignoreScripts &&
    ['predependencies', 'dependencies', 'postdependencies'].some((event) =>
      Object.hasOwn(scripts, event),
    )
  ) {
    return 'root dependencies scripts';
  }
  for (const node of tree.inventory.values()) {
    if (Array.isArray(node.errors) && node.errors.length > 0) {
      return `failed to load ${node.location}`;
    }
    if (node.patched || node.packageExtensionsApplied || node.npmExtensionApplied) {
      return `extended ${node.location}`;
    }
  }
  return null;
}

function postResolveBundlers(tree) {
  const unloaded = [];
  const loaded = [];
  const fromBundles = [];
  for (const node of tree.inventory.values()) {
    const bundled = node.package && node.package.bundleDependencies;
    if (node.isProjectRoot || node.inert || node.isLink || !bundled || !bundled.length) {
      continue;
    }
    if (![...node.children.values()].some((child) => child.inBundle)) {
      unloaded.push(node);
    } else if (!node.inBundle) {
      loaded.push(node);
    } else {
      fromBundles.push(node);
    }
  }
  return { unloaded: unloaded.sort((a, b) => a.depth - b.depth), loaded, fromBundles };
}

const POST_RESOLVE_FLAGS = ['extraneous', 'dev', 'optional', 'devOptional', 'peer'];

function postResolveFlagBits({ extraneous, dev, optional, devOptional, peer }) {
  if (extraneous) {
    return 16;
  }
  const either = devOptional && !dev && !optional;
  return (dev ? 1 : 0) | (optional ? 2 : 0) | (either ? 4 : 0) | (peer ? 8 : 0);
}

function postResolveSetFlags(node, flags) {
  for (const flag of POST_RESOLVE_FLAGS) {
    node[flag] = Boolean(flags[flag]);
  }
  node.devOptional ||= node.dev || node.optional;
}

function postResolveFlagsOutsideBundles(result, tree) {
  let changed = false;
  for (const [location, flags] of Object.entries((result && result.flagsOutsideBundles) || {})) {
    const node = tree.inventory.get(location);
    if (node) {
      const before = postResolveFlagBits(node);
      postResolveSetFlags(node, flags);
      changed ||= postResolveFlagBits(node) !== before;
    }
  }
  return changed;
}

function postResolveRecorded(node) {
  return JSON.stringify([node.resolved || null, node.integrity || null, postResolveFlagBits(node)]);
}

function postResolveReadBundles({ bundlers, nodes, result, installed, isOnDisk, calcDepFlags }) {
  const placed = postResolvePlaced(result);
  const walksAgain = bundlers.some((bundler) => placed.has(postResolveLocation(bundler)));
  const reachable = walksAgain ? [...nodes] : [];
  const flagsBefore = reachable.map(postResolveFlagBits);
  const computed = (result && result.bundleFlags) || {};
  let changed = false;
  for (const bundler of bundlers) {
    const children = postResolveBundledNodes(bundler);
    const before = children.map(postResolveRecorded);
    if (placed.has(postResolveLocation(bundler))) {
      const unpacked = children.filter(
        (node) => !placed.has(postResolveLocation(node)) && isOnDisk(node),
      );
      for (const node of unpacked) {
        node.resolved = null;
        node.integrity = null;
        for (const flag of POST_RESOLVE_FLAGS) {
          node[flag] = true;
        }
      }
      calcDepFlags(bundler, false);
    } else {
      for (const node of children) {
        const entry = installed[postResolveLocation(node)];
        if (!entry) {
          continue;
        }
        node.resolved = entry.resolved || null;
        node.integrity = entry.integrity || null;
        postResolveSetFlags(node, computed[postResolveLocation(node)] || entry);
      }
    }
    changed ||= children.some((node, i) => postResolveRecorded(node) !== before[i]);
  }
  return changed || reachable.some((node, i) => postResolveFlagBits(node) !== flagsBefore[i]);
}

function postResolveBundledNodes(bundler) {
  const nodes = [];
  const pending = [bundler];
  while (pending.length > 0) {
    for (const child of pending.pop().children.values()) {
      if (child.inBundle) {
        nodes.push(child);
        pending.push(child);
      }
    }
  }
  return nodes;
}

function postResolveLocation(node) {
  return node.location.replace(/\\/g, '/');
}

function postResolvePlaced(result) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  const keys = ['added', 'uncounted', 'changed'];
  return new Set(keys.flatMap((key) => (Array.isArray(lists[key]) ? lists[key] : [])));
}

function postResolveMarkGyp(result, tree) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  let changed = false;
  for (const location of Array.isArray(lists.gyp) ? lists.gyp : []) {
    const node = tree.inventory.get(location);
    if (node && node.package && !node.package.hasInstallScript) {
      node.package.hasInstallScript = true;
      changed = true;
    }
  }
  return changed;
}

async function postResolveLoadBundles(arb, tree, bundlers, result) {
  const placed = postResolvePlaced(result);
  let loaded = 0;
  for (const node of bundlers) {
    if (node.root !== tree || !placed.has(postResolveLocation(node))) {
      continue;
    }
    const resolved = new Set(node.children.keys());
    const loader = new arb.constructor({ ...arb.options, path: node.path });
    await loader.loadActual({
      root: node,
      transplantFilter: (child) => Boolean(child.package._id) && !resolved.has(child.name),
    });
    loaded += 1;
  }
  return loaded;
}

function postResolveLinkBins(tree) {
  const bins = {};
  for (const node of tree.inventory.values()) {
    const target = node.isLink && node.target;
    if (!target || !target.package || !node.package) {
      continue;
    }
    const loaded = node.package.bin || {};
    if (JSON.stringify(loaded) !== JSON.stringify(target.package.bin || {})) {
      bins[postResolveLocation(node)] = loaded;
    }
  }
  return bins;
}

function postResolveTreeFacts(tree, { linked = false, ...context }) {
  const skips = npmMarksSkipped(tree)
    ? { skipped: locationsOf(packagesMarkedSkipped(tree)) }
    : { unsupported: locationsOf(unsupportedPackages(tree, context)) };
  if (!linked) {
    const linkBins = postResolveLinkBins(tree);
    return Object.keys(linkBins).length > 0 ? { ...skips, linkBins } : skips;
  }
  const manifestIntegrity = {};
  const depOrder = {};
  const flaggedInstallScript = [];
  const compareKeys = lockfileKeyCompare(tree);
  for (const node of tree.inventory.values()) {
    if (node === tree || node.isProjectRoot) {
      continue;
    }
    const location = node.location.replace(/\\/g, '/');
    const integrity = !node.isLink && node.package && node.package._integrity;
    if (typeof integrity === 'string' && integrity) {
      manifestIntegrity[location] = integrity;
    }
    const order = !node.isLink && !node.isWorkspace && postResolveDepOrder(node, compareKeys);
    if (order) {
      depOrder[location] = order;
    }
    if (!node.isLink && !node.isWorkspace && node.package && node.package.hasInstallScript) {
      flaggedInstallScript.push(location);
    }
  }
  const facts = { manifestIntegrity, ...skips };
  if (Object.keys(depOrder).length > 0) {
    facts.depOrder = depOrder;
  }
  if (flaggedInstallScript.length > 0) {
    facts.flaggedInstallScript = flaggedInstallScript;
  }
  return facts;
}

const POST_RESOLVE_DEP_ORDER_FIELDS = [
  'dependencies',
  'optionalDependencies',
  'peerDependencies',
  'peerDependenciesMeta',
];

function lockfileKeyCompare(tree) {
  const Shrinkwrap = tree && tree.meta && tree.meta.constructor;
  const prefKeys = Shrinkwrap && Array.isArray(Shrinkwrap.keyOrder) ? Shrinkwrap.keyOrder : [];
  const collator = new Intl.Collator('en');
  return (a, b) => {
    const ia = prefKeys.indexOf(a);
    const ib = prefKeys.indexOf(b);
    if (ia !== -1 || ib !== -1) {
      return ia === -1 ? 1 : ib === -1 ? -1 : ia - ib;
    }
    return collator.compare(a, b);
  };
}

function postResolveDepOrder(node, compareKeys) {
  const pkg = node && node.package;
  if (!isPlainJsonObject(pkg)) {
    return null;
  }
  let differs = false;
  const order = {};
  for (const field of POST_RESOLVE_DEP_ORDER_FIELDS) {
    const map = pkg[field];
    if (!isPlainJsonObject(map)) {
      continue;
    }
    const keys = Object.keys(map);
    if (keys.length === 0) {
      continue;
    }
    order[field] = keys;
    for (let i = 1; i < keys.length && !differs; i++) {
      differs = compareKeys(keys[i - 1], keys[i]) > 0;
    }
  }
  return differs ? order : null;
}

function handOffQuickAudit(AuditReport, tree, audit) {
  const load = AuditReport.load;
  AuditReport.load = function loadOnce(auditTree, options) {
    if (auditTree !== tree || (options && options.filterSet)) {
      return load.apply(this, arguments);
    }
    AuditReport.load = load;
    return audit;
  };
}

function postResolveNormalizeBins(result, tree, normalize) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  let changed = false;
  for (const key of ['added', 'uncounted', 'changed']) {
    const locations = Array.isArray(lists[key]) ? lists[key] : [];
    for (const location of locations) {
      const node = typeof location === 'string' ? tree.inventory.get(location) : null;
      if (!node || node.isLink || node.isTop || !node.package || !node.package.bin) {
        continue;
      }
      const before = JSON.stringify(node.package.bin);
      normalize(node.package);
      if (JSON.stringify(node.package.bin) !== before) {
        changed = true;
      }
    }
  }
  return changed;
}

function saveLockfileText(meta, options, text) {
  if (typeof text !== 'string' || Object.hasOwn(meta, 'toString')) {
    return meta.save(options);
  }
  Object.defineProperty(meta, 'toString', {
    configurable: true,
    writable: true,
    value(opts) {
      delete meta.toString;
      return opts === options ? text : meta.toString(opts);
    },
  });
  try {
    return meta.save(options);
  } finally {
    if (Object.hasOwn(meta, 'toString')) {
      delete meta.toString;
    }
  }
}

function postResolveGrant({ timeout, grant, refuse, timers = { setTimeout, clearTimeout } }) {
  let granted = false;
  let withdrawn = false;
  let timedOut = false;
  const timer = timers.setTimeout(() => {
    timedOut = true;
    if (!granted && !withdrawn) {
      withdrawn = true;
      refuse();
    }
  }, timeout);
  return {
    get granted() {
      return granted;
    },
    get timedOut() {
      return timedOut;
    },
    ask() {
      if (!granted && !withdrawn) {
        timers.clearTimeout(timer);
        granted = true;
        grant();
      }
      return granted;
    },
    withdraw() {
      timers.clearTimeout(timer);
      if (!granted) {
        withdrawn = true;
      }
      return withdrawn;
    },
  };
}

function postResolveDiff(result, tree) {
  const lists = result && isPlainJsonObject(result.diff) ? result.diff : {};
  const list = (key) =>
    Array.isArray(lists[key]) ? lists[key].filter((loc) => typeof loc === 'string') : [];
  const nameOf = (loc) => {
    const at = loc.lastIndexOf('node_modules/');
    return at === -1 ? loc : loc.slice(at + 'node_modules/'.length);
  };
  let byName = null;
  const nodeFor = (loc) => {
    const node = tree.inventory.get(loc);
    if (node) {
      return node;
    }
    const name = nameOf(loc);
    if (!byName) {
      byName = new Map();
      for (const candidate of tree.inventory.values()) {
        if (!candidate.isProjectRoot && !candidate.isLink && candidate.packageName) {
          const same = byName.get(candidate.packageName);
          if (same) {
            same.push(candidate);
          } else {
            byName.set(candidate.packageName, [candidate]);
          }
        }
      }
    }
    const store = /(?:^|\/)node_modules\/\.store\/([^/]+)\/node_modules\//.exec(loc);
    const key = store ? store[1] : '';
    const same = byName.get(name) || [];
    const exact = same.find((candidate) => key.startsWith(`${name}@${candidate.version}-`));
    return (
      exact ||
      same[0] || {
        name,
        packageName: name,
        location: loc,
        path: `${tree.path}/${loc}`,
        isLink: false,
        isInStore: true,
        package: {},
      }
    );
  };
  const left = (loc) => ({
    name: nameOf(loc),
    location: loc,
    path: `${tree.path}/${loc}`,
    package: {},
  });
  const entry = (action, ideal, actual) => ({ action, ideal, actual, children: [] });
  const children = [
    ...list('added').map((loc) => entry('ADD', nodeFor(loc), null)),
    ...[...list('changed'), ...list('changedThenRemoved')].map((loc) =>
      entry('CHANGE', nodeFor(loc), left(loc)),
    ),
    ...list('removed').map((loc) => entry('REMOVE', null, left(loc))),
  ];
  return {
    action: null,
    ideal: tree,
    actual: tree,
    children,
    leaves: children.slice(),
    unchanged: [],
    removed: children.filter((d) => d.action === 'REMOVE').map((d) => d.actual),
    filterSet: new Set(),
  };
}
