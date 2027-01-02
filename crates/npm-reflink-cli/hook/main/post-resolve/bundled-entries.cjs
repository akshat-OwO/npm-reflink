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

function postResolveLeftBundle(bundler, installed) {
  const nodes = [];
  const pending = [bundler];
  while (pending.length > 0) {
    for (const child of pending.pop().children.values()) {
      const entry = installed[postResolveLocation(child)];
      if (entry && entry.inBundle) {
        pending.push(child);
        if (!child.inBundle) {
          nodes.push(child);
        }
      }
    }
  }
  return nodes;
}

function installedChildrenByParent(installed) {
  const byParent = new Map();
  if (!isPlainJsonObject(installed)) {
    return byParent;
  }
  const push = (map, key, loc) => {
    let list = map.get(key);
    if (!list) {
      list = [];
      map.set(key, list);
    }
    list.push(loc);
  };
  const wsChildren = new Map();
  for (const raw of Object.keys(installed)) {
    const loc = raw.replace(/\\/g, '/');
    if (!loc) {
      continue;
    }
    const sep = loc.lastIndexOf('/node_modules/');
    if (sep !== -1) {
      const parent = loc.slice(0, sep);
      if (parent.startsWith('node_modules/') || parent.includes('/node_modules/')) {
        push(byParent, parent, loc);
      } else {
        push(wsChildren, parent, loc);
      }
    } else if (loc.startsWith('node_modules/')) {
      push(byParent, '', loc);
    }
  }
  for (const list of wsChildren.values()) {
    for (const loc of list) {
      push(byParent, '', loc);
    }
  }
  return byParent;
}

function postResolveBundleOrder(tree, actual, installed = null) {
  const allKids = (node) => {
    const kids = new Map();
    if (!node) {
      return kids;
    }
    const target = node.isRoot && node.isLink ? node.target : node;
    for (const n of [target, ...(target.fsChildren || [])]) {
      if (!n || !n.children) {
        continue;
      }
      for (const kid of n.children.values()) {
        kids.set(postResolveLocation(kid), kid);
      }
    }
    return kids;
  };
  const installedByParent = actual ? null : installedChildrenByParent(installed);
  const order = [];
  const stack = [[actual || null, tree]];
  while (stack.length > 0) {
    const [act, ideal] = stack.pop();
    if (ideal && !ideal.isProjectRoot) {
      const bundled = ideal.package && ideal.package.bundleDependencies;
      if (bundled && bundled.length) {
        order.push(postResolveLocation(ideal));
      }
    }
    const actualKids = act ? allKids(act) : null;
    const idealKids = allKids(ideal);
    const actualKeys = actualKids
      ? actualKids.keys()
      : installedByParent
        ? installedByParent.get(ideal ? postResolveLocation(ideal) : '') || []
        : [];
    const paths = new Set([...actualKeys, ...idealKids.keys()]);
    for (const loc of paths) {
      const nextIdeal = idealKids.get(loc);
      if (nextIdeal) {
        stack.push([actualKids ? actualKids.get(loc) || null : null, nextIdeal]);
      }
    }
  }
  return order;
}

function postResolveIsNew(node) {
  return Boolean(node.package && node.package._from);
}

function postResolveIsUnchanged(node, installed) {
  const current = installed[postResolveLocation(node)];
  return Boolean(current) && current.integrity === (node.integrity || undefined);
}

function postResolvePackagesBelow(node) {
  const below = [...node.children.values()];
  for (const child of below) {
    below.push(...child.children.values());
  }
  return below;
}

function postResolveBelowBundled(bundlers, { installed, options }) {
  const omits = omitsPackages(options);
  const isUnpacked = (bundler) =>
    !bundler.isTop &&
    (!omits || !isOmittedPackage(bundler, options) || postResolveIsUnchanged(bundler, installed));
  const above = new Map();
  for (const bundler of Object.values(bundlers).flat().filter(isUnpacked)) {
    for (const child of bundler.children.values()) {
      for (const node of postResolvePackagesBelow(child)) {
        if (postResolveIsNew(node) && !installed[postResolveLocation(node)]) {
          above.set(node, [...(above.get(node) || []), { bundler, child }]);
        }
      }
    }
  }
  return [...above].map(([node, found]) => ({ node, above: found }));
}

function postResolveKeepInstalledBundles(bundlers, { tree, installed }) {
  const locations = Object.keys(installed).filter((location) => installed[location].inBundle);
  let kept = false;
  for (const bundler of [...bundlers.unloaded, ...bundlers.loaded]) {
    const below = `${postResolveLocation(bundler)}/node_modules/`;
    const missing = locations.filter(
      (location) => location.startsWith(below) && !tree.inventory.get(location),
    );
    if (
      bundler.hasShrinkwrap ||
      !postResolveIsUnchanged(bundler, installed) ||
      missing.some((location) => installed[location].link || !installed[location].extraneous)
    ) {
      continue;
    }
    for (const location of missing) {
      const entry = installed[location];
      const path = `${tree.path}/${location}`;
      new bundler.constructor({
        path,
        realpath: path,
        root: tree,
        pkg: { name: location.slice(location.lastIndexOf('node_modules/') + 13), ...entry },
        resolved: entry.resolved,
        integrity: entry.integrity,
        legacyPeerDeps: bundler.legacyPeerDeps,
        installLinks: bundler.installLinks,
      });
      kept = true;
    }
  }
  if (kept) {
    unsupportedByTree.delete(tree);
  }
  return kept;
}

function postResolveFitsRange(version, name, spec, { npa, semver }) {
  const fits = (range) => range === '*' || semver.satisfies(version, range, true);
  const range = spec || '*';
  if (semver.validRange(range, true) !== null) {
    return fits(range);
  }
  try {
    const { type, subSpec } = npa.resolve(name, range);
    const isRange = type === 'alias' && ['range', 'version'].includes(subSpec.type);
    return isRange && fits(subSpec.fetchSpec);
  } catch {
    return false;
  }
}

function postResolveRejectedInBundle({ loaded }, context) {
  const { tree, installed, isDownloaded, legacyPeerDeps, npmVersion, npa, semver } = context;
  if (!semver.lt(npmVersion, '11.6.2')) {
    return null;
  }
  const bundlers = loaded.map(postResolveLocation).filter((bundler) => installed[bundler]);
  const folders = bundlers.map((bundler) => `${bundler}/node_modules/`);
  const isShipped = (entry) => Boolean(entry) && !entry.link && !entry.resolved && !entry.integrity;
  const isKept = (location, name, shipped) => {
    const node = tree.inventory.get(location);
    const edge = node && node.edgesOut.get(name);
    if (!edge || !edge.to || !tree.inventory.get(shipped)) {
      return false;
    }
    return !postResolveIsNew(edge.to) || !isDownloaded(edge.to);
  };
  for (const location of Object.keys(installed)) {
    const entry = installed[location];
    if (entry.inBundle || !isShipped(entry)) {
      continue;
    }
    const bundler = bundlers[folders.findIndex((folder) => location.startsWith(folder))];
    if (!bundler) {
      continue;
    }
    const wanted = {
      ...(legacyPeerDeps ? {} : entry.peerDependencies),
      ...entry.dependencies,
      ...entry.optionalDependencies,
    };
    for (const [name, spec] of Object.entries(wanted)) {
      let folder = location;
      while (folder.length > bundler.length && !installed[`${folder}/node_modules/${name}`]) {
        folder = folder.slice(0, folder.lastIndexOf('/node_modules/'));
      }
      const found = `${folder}/node_modules/${name}`;
      const other = installed[found];
      if (
        isShipped(other) &&
        !postResolveFitsRange(other.version, name, spec, { npa, semver }) &&
        !isKept(location, name, found)
      ) {
        return `${found} doesn't fit ${location}`;
      }
    }
  }
  return null;
}

async function postResolveInstalledInBundles(arb, belowBundled, installed) {
  const isInstalled = ({ child }) => Boolean(installed[postResolveLocation(child)]);
  if (!belowBundled.some(({ above }) => above.some(isInstalled))) {
    return new Set();
  }
  const actual = await new arb.constructor({ ...arb.options }).loadActual();
  return new Set(
    [...actual.inventory.values()].filter((node) => node.inBundle).map(postResolveLocation),
  );
}

function postResolveDropBelowBundled({ belowBundled, installed, installedInBundles, result }) {
  const placed = postResolvePlaced(result);
  const staysInstalled = (location) => Boolean(installed[location]) && !placed.has(location);
  const isReplaced = ({ bundler, child }) =>
    staysInstalled(postResolveLocation(bundler))
      ? installedInBundles.has(postResolveLocation(child))
      : !postResolveIsNew(child) && !(child.resolved && !child.inBundle);
  const dropped = belowBundled.filter(
    ({ node, above }) => !placed.has(postResolveLocation(node)) && above.some(isReplaced),
  );
  for (const { node } of dropped) {
    node.parent = null;
  }
  return dropped.length > 0;
}

function postResolveShadowed(bundlers) {
  const shadowed = new Set();
  for (const bundler of bundlers) {
    for (const name of bundler.children.keys()) {
      const shadow = bundler.parent && bundler.parent.resolve(name);
      if (shadow) {
        shadowed.add(shadow);
      }
    }
  }
  for (const node of shadowed) {
    for (const { to } of node.edgesOut.values()) {
      if (to) {
        shadowed.add(to);
      }
    }
  }
  const needed = new Set();
  let before;
  do {
    before = shadowed.size;
    for (const node of shadowed) {
      if ([...node.edgesIn].some(({ from }) => !shadowed.has(from))) {
        shadowed.delete(node);
        needed.add(node);
      }
    }
  } while (shadowed.size < before);
  return { shadowed, needed };
}

function postResolveDropShadowed({ unloaded, loaded }, skipped, result) {
  const placed = postResolvePlaced(result);
  const isPlaced = (node) => placed.has(postResolveLocation(node));
  const isSkipped = (node) => Boolean(skipped[postResolveLocation(node)]);
  const unpacked = [
    ...unloaded.filter((node) => isPlaced(node) || isSkipped(node)),
    ...loaded.filter(isSkipped),
  ];
  const { shadowed, needed } = postResolveShadowed(unpacked);
  const dropped = [...shadowed].filter((node) => !isPlaced(node));
  for (const node of dropped) {
    node.parent = null;
  }
  const kept = [...needed].filter((node) => node.extraneous);
  for (const node of kept) {
    node.extraneous = false;
  }
  return dropped.length > 0 || kept.length > 0;
}

function postResolveFetchedBundled(bundlers, result) {
  const placed = postResolvePlaced(result);
  return bundlers
    .flatMap(postResolveBundledNodes)
    .filter((node) => postResolveIsNew(node) && !placed.has(postResolveLocation(node)));
}

function postResolveUseInstalledManifests(fetched, installed) {
  let changed = false;
  for (const node of fetched) {
    const entry = installed && installed[postResolveLocation(node)];
    if (entry && !entry.link) {
      node.package = { name: node.name, ...entry };
      changed = true;
    }
  }
  return changed;
}

async function fetchBundleCopies(x, opts, specs) {
  const { pacote, spawn, bin } = x;
  const worker = x.ensureClient(opts);
  const fetch = async (spec) => {
    const fetcher = x.getFetcher(spec, { ...opts, resolved: null, integrity: null });
    if (!(fetcher instanceof pacote.RegistryFetcher) || fetcher.spec.type !== 'version') {
      throw new Error(`expected an exact registry version for ${spec}`);
    }
    const manifest = await fetcher.manifest();
    const integrity = pickSha512(manifest._integrity);
    if (!integrity) {
      throw new Error(`missing registry integrity for ${spec}`);
    }
    const found = await worker.request({ op: 'ingest-cached', integrity });
    if (!found || !found.ok || !['present', 'cacache'].includes(found.ingested)) {
      await downloadIntoStore({ spawn, bin, worker, fetcher, integrity });
    }
    return [spec, integrity];
  };
  const results = await settleBounded(specs, prefetchLimit(opts), () => 'registry', fetch);
  const failed = results.find((result) => result.status === 'rejected');
  if (failed) {
    throw failed.reason;
  }
  return Object.fromEntries(results.map((result) => result.value));
}
