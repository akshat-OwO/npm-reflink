function planExtractHookBuild(arb, nodes, ctx) {
  const { fs, path, crypto } = ctx;
  const options = (arb && arb.options) || {};
  if (buildCacheOff(arb)) {
    return null;
  }
  const first = [];
  for (const node of nodes) {
    if (mayRunBuildScripts(node)) {
      first.push(node);
    }
  }
  if (first.length === 0) {
    return null;
  }

  const config = ctx.config();
  if (!config) {
    return null;
  }
  const npmUmask = typeof options.umask === 'number' ? options.umask : 0;
  if (npmUmask & ~process.umask() & 0o777) {
    debugLog("build cache off: npm's umask config clears bits the process umask keeps");
    return null;
  }
  const gate = ctx.scriptGate();
  if (!gate) {
    return null;
  }
  const trash =
    arb[Symbol.for('trashList')] instanceof Set ? arb[Symbol.for('trashList')] : new Set();
  const omit = new Set(Array.isArray(options.omit) ? options.omit : []);
  const rootMeta = first[0].root && first[0].root.meta;
  const oldMeta = Boolean(
    rootMeta && rootMeta.loadedFromDisk && !(rootMeta.originalLockfileVersion >= 2),
  );
  const installed = (node) =>
    !node.inert &&
    !(omit.size > 0 && typeof node.shouldOmit === 'function' && node.shouldOmit(omit)) &&
    !trash.has(node.path);

  const eventsMemo = new Map();
  const scriptInfo = (node) => {
    if (eventsMemo.has(node)) {
      return eventsMemo.get(node);
    }
    const pkg = node.package || {};
    let scripts = pkg.scripts || {};
    let diskPkg = null;
    const readDisk = () => {
      try {
        diskPkg ??= JSON.parse(fs.readFileSync(path.join(node.path, 'package.json'), 'utf8'));
      } catch {
        diskPkg = {};
      }
      return diskPkg || {};
    };
    const any = (s) => ['preinstall', 'install', 'postinstall', 'prepare'].some((ev) => s[ev]);
    if (!any(scripts) && (node.hasInstallScript || oldMeta)) {
      scripts = readDisk().scripts || {};
    }
    const events = BUILD_SCRIPT_EVENTS.filter((ev) => scripts[ev]);
    let gypDecision = null;
    if (!scripts.install && !scripts.preinstall) {
      try {
        if (fs.statSync(path.join(node.path, 'binding.gyp')).isFile()) {
          const npmBuilds = pkg.gypfile !== false;
          if (npmBuilds) {
            events.push('install');
          }
          const { scripts: own = {}, gypfile } = readDisk();
          if (!own.install && !own.preinstall && npmBuilds !== (gypfile !== false)) {
            gypDecision = npmBuilds;
          }
        }
      } catch {
      }
    }
    const info = {
      events: BUILD_SCRIPT_EVENTS.filter((ev) => events.includes(ev)),
      gypDecision,
    };
    eventsMemo.set(node, info);
    return info;
  };
  const scriptEvents = (node) => scriptInfo(node).events;
  const runs = (node) =>
    !node.isLink &&
    !node.isWorkspace &&
    !node.isProjectRoot &&
    (!node.inBundle || options.rebuildBundle !== false) &&
    scriptEvents(node).length > 0 &&
    gate(node, options);

  const isGit = (node) =>
    typeof node.resolved === 'string' && /^git(?:\+[a-z]+)?:\/\//.test(node.resolved);
  const bundlerOf = (node) => {
    let cur = node.parent;
    while (cur && cur.inBundle) {
      cur = cur.parent;
    }
    return cur;
  };
  const linkedIntegrity = ctx.linkedIntegrity instanceof Map ? ctx.linkedIntegrity : new Map();
  const extracted = ctx.extractedIntegrity instanceof Map ? ctx.extractedIntegrity : new Map();
  const extractedIntegrity = (node) => extracted.get(path.resolve(node.path)) || null;
  const packageIntegrity = (node) => {
    if (
      node.isLink ||
      node.patched ||
      node.isProjectRoot ||
      node.isRoot ||
      node.isWorkspace ||
      isGit(node)
    ) {
      return null;
    }
    if (node.isInStore) {
      return (
        (typeof node.resolved === 'string' && pickSha512(linkedIntegrity.get(node.resolved))) ||
        extractedIntegrity(node)
      );
    }
    return pickSha512(node.integrity) || extractedIntegrity(node);
  };
  const lockfileIntegrity = (node, integrity) => {
    if (node.isInStore || pickSha512(node.integrity)) {
      return integrity;
    }
    return typeof node.integrity === 'string' && node.integrity !== '' ? node.integrity : null;
  };

  const building = new Set(nodes);
  const isBuilt = (node) => {
    if (building.has(node)) {
      return true;
    }
    if (!node.inBundle || options.rebuildBundle === false) {
      return false;
    }
    const bundler = bundlerOf(node);
    const bd = bundler && bundler.package && bundler.package.bundleDependencies;
    return Boolean(bundler && building.has(bundler) && bd && bd.length);
  };
  const isKept = (node) => !building.has(node) && !building.has(node.inBundle && bundlerOf(node));
  const unknownBuild = (node) =>
    !isBuilt(node) &&
    !node.isLink &&
    !node.isWorkspace &&
    !node.isProjectRoot &&
    !node.isRoot &&
    scriptEvents(node).length > 0;

  const nestedMemo = new Map();
  const storeBundles = (node) => {
    if (!nestedMemo.has(node)) {
      let has;
      try {
        has = nestedNodeModules(fs, path, node.path).length > 0;
      } catch {
        has = true;
      }
      nestedMemo.set(node, has);
    }
    return nestedMemo.get(node);
  };

  let byLocation = null;
  const linkedResolve = (node, name) => {
    if (!byLocation) {
      byLocation = new Map();
      const root = node.root;
      for (const list of [root && root.inventory, root && root.children]) {
        for (const n of list && typeof list.values === 'function' ? list.values() : []) {
          if (n && typeof n.location === 'string') {
            byLocation.set(n.location.split(/[\\/]+/).filter(Boolean).join('/'), n);
          }
        }
      }
    }
    const parts = node.location.split(/[\\/]+/).filter(Boolean);
    for (let i = parts.length; i >= 0; i -= 1) {
      if (i > 0 && parts[i - 1] === 'node_modules') {
        continue;
      }
      const found = byLocation.get([...parts.slice(0, i), 'node_modules', name].join('/'));
      if (!found || !installed(found)) {
        continue;
      }
      if (!found.isLink) {
        return found;
      }
      const target = found.target;
      if (!found.isStoreLink || !target || !target.isInStore) {
        return undefined;
      }
      if (installed(target)) {
        return target;
      }
    }
    return null;
  };

  const graph = {
    contentId(node) {
      if (unknownBuild(node) || (node.isInStore && storeBundles(node))) {
        return null;
      }
      if (!node.inBundle) {
        return packageIntegrity(node);
      }
      const bundler = bundlerOf(node);
      const integrity = bundler && !bundler.isProjectRoot ? packageIntegrity(bundler) : null;
      const prefix = bundler ? `${bundler.location}/` : null;
      if (!integrity || node.patched || !node.location.startsWith(prefix)) {
        return null;
      }
      return ['bundled', integrity, node.location.slice(prefix.length)];
    },
    runs,
    gypDecision: (node) => scriptInfo(node).gypDecision,
    depNames(node) {
      const pkg = node.package || {};
      return ['dependencies', 'optionalDependencies', 'peerDependencies'].flatMap((field) =>
        pkg[field] && typeof pkg[field] === 'object' ? Object.keys(pkg[field]) : [],
      );
    },
    metaPeerNames(node) {
      const meta = node.isInStore && node.package && node.package.peerDependenciesMeta;
      if (!meta || typeof meta !== 'object') {
        return [];
      }
      return Object.keys(meta).filter((name) => meta[name] && meta[name].optional === true);
    },
    resolve(node, name) {
      if (node.isInStore) {
        return linkedResolve(node, name);
      }
      for (let cur = node; cur; cur = cur.parent || cur.fsParent) {
        const child = cur.children && cur.children.get(name);
        if (child && installed(child)) {
          return child.isLink ? undefined : child;
        }
      }
      return null;
    },
  };
  const isBundler = (node) => {
    const bd =
      node.package && (node.package.bundleDependencies || node.package.bundledDependencies);
    if (bd === true || (Array.isArray(bd) && bd.length > 0)) {
      return true;
    }
    return [...(node.children ? node.children.values() : [])].some((child) => child.inBundle);
  };
  const binMap = (pkg) => {
    let bin = pkg && pkg.bin;
    try {
      const normalized = ctx.normalizeBin && ctx.normalizeBin({ name: pkg.name, bin });
      if (normalized && normalized.bin !== undefined) {
        bin = normalized.bin;
      }
    } catch {
    }
    if (typeof bin === 'string') {
      return { [String(pkg.name).split('/').at(-1)]: bin };
    }
    return bin && typeof bin === 'object'
      ? Object.fromEntries(Object.entries(bin).filter(([, t]) => typeof t === 'string'))
      : {};
  };
  const binTargets = (pkg) => Object.values(binMap(pkg));
  const hasBins = (node) => binTargets(node.package).length > 0;
  const relinks = (node) => installed(node) && isBuilt(node);
  const madeExecutable = commandsMadeExecutable({ fs, path, binMap, relinks });
  const linkedBins = (node) => {
    if (options.binLinks === false) {
      return [];
    }
    const bins = binMap(node.package);
    return [
      ...new Set(
        Object.entries(bins)
          .filter(([name, target]) => madeExecutable(node, name, target))
          .map(([, target]) => target),
      ),
    ];
  };
  const unlinkedBins = (node, owner) => {
    if (options.binLinks === false) {
      return [];
    }
    const linked = linkedBins(node);
    return [...new Set(binTargets(node.package))]
      .filter((target) => !linked.includes(target))
      .map((target) => `${owner}:${target}`);
  };

  const candidates = [];
  for (const node of first) {
    if (!installed(node) || isBundler(node) || !runs(node)) {
      continue;
    }
    const integrity = packageIntegrity(node);
    if (!integrity) {
      continue;
    }
    const bins = binTargets(node.package).map((target) => path.resolve(node.path, target));
    const missingBin = bins.some((target) => {
      try {
        fs.statSync(target);
        return false;
      } catch {
        return true;
      }
    });
    if (missingBin) {
      debugLog(`build skip ${node.location}: a bin target isn't in its tarball`);
      continue;
    }
    const sub = subtreeDigest(crypto, node, graph);
    if (!sub) {
      debugLog(`build skip ${node.location}: its dependency graph isn't fully known`);
      continue;
    }
    let nodeModules;
    try {
      nodeModules = nestedNodeModules(fs, path, node.path);
    } catch (err) {
      debugLog(`build skip ${node.location}: ${err && err.message}`);
      continue;
    }
    if (
      options.binLinks !== false &&
      !nodeModules.includes('.bin') &&
      [...node.children.values()].some(
        (child) => installed(child) && !child.isLink && hasBins(child),
      )
    ) {
      nodeModules = [...nodeModules, '.bin'].sort(utf8Compare);
    }
    const toDependency = (name, dep) => {
      const [, bundlerIntegrity, bundlePath] = dep.inBundle ? graph.contentId(dep) : [];
      return {
        name,
        dir: path.resolve(dep.path),
        integrity: dep.inBundle ? bundlerIntegrity : packageIntegrity(dep),
        bundlePath,
        bins: linkedBins(dep),
        ...(isKept(dep) ? { kept: true } : {}),
      };
    };
    const direct = sub.direct.filter(([, dep]) => !runs(dep));
    const keptDependencies = sub.nodes
      .slice(1)
      .filter((dep) => isKept(dep) && !direct.some(([, listed]) => listed === dep))
      .map((dep) => toDependency(dep.location, dep));
    candidates.push({
      location: node.location,
      dir: path.resolve(node.path),
      key: {
        ...ctx.toolchain(),
        integrity,
        lockfileIntegrity: lockfileIntegrity(node, integrity),
        resolved: typeof node.resolved === 'string' ? node.resolved : null,
        optional: Boolean(node.optional),
        dev: Boolean(node.dev),
        peer: Boolean(node.peer),
        devOptional: Boolean(node.devOptional && !node.dev && !node.optional),
        unlinkedBins: [
          ...unlinkedBins(node, ''),
          ...sub.direct.flatMap(([name, dep]) => unlinkedBins(dep, name)),
        ].sort(utf8Compare),
        manifest: scriptManifest(node.package),
        subtree: sub.digest,
        config,
      },
      nodeModules,
      dependencies: direct.map(([name, dep]) => toDependency(name, dep)),
      keptDependencies,
      events: scriptEvents(node),
      graph: sub.nodes.map((n) => n.path),
      bins: linkedBins(node).map((target) => path.resolve(node.path, target)),
    });
  }
  return candidates.length > 0 ? candidates : null;
}

function scriptManifest({ name, version, config, engines, bin }) {
  return { name, version, config, engines, bin };
}

function commandsMadeExecutable({ fs, path, binMap, relinks }) {
  const winnersOf = new Map();
  const winners = (parent) => {
    if (!winnersOf.has(parent)) {
      const byName = new Map();
      const siblings = [...parent.children.values()]
        .filter((node) => !node.isLink && node.package && node.package.bin && relinks(node))
        .sort((a, b) => a.path.localeCompare(b.path, 'en'));
      for (const node of siblings) {
        for (const name of Object.keys(binMap(node.package))) {
          if (!byName.has(name)) {
            byName.set(name, node);
          }
        }
      }
      winnersOf.set(parent, byName);
    }
    return winnersOf.get(parent);
  };
  return (node, name, target) => {
    if (node.isInStore || !node.parent || !node.parent.children) {
      return true;
    }
    const link = path.join(node.parent.path, 'node_modules', '.bin', name);
    let linked = null;
    try {
      linked = path.resolve(path.dirname(link), fs.readlinkSync(link));
    } catch {
    }
    if (!relinks(node)) {
      return linked !== null && linked.startsWith(`${node.path}${path.sep}`);
    }
    return winners(node.parent).get(name) === node && linked !== path.resolve(node.path, target);
  };
}

function extractHookBuildSession({ fs, path, candidates, worker, umask, trash, linkDirs }) {
  const requests = buildCacheRequests(fs, path, worker, umask);
  const byDir = new Map(candidates.map((entry) => [entry.dir, entry]));
  const isAtOrBelow = (inner, outer) => inner === outer || inner.startsWith(`${outer}${path.sep}`);
  const isRemoved = (entry) => [...trash].some((removed) => isAtOrBelow(entry.dir, removed));
  const hitDirs = new Set();
  const ran = new Map();
  let saved = null;
  return {
    hitDirs,
    linkDirs,
    async serve() {
      const started = [];
      const sorted = [...candidates].sort((a, b) => utf8Compare(a.dir, b.dir));
      for (const entry of sorted) {
        const waits = started
          .filter(([dir]) => entry.dir.startsWith(`${dir}${path.sep}`))
          .map(([, promise]) => promise);
        const promise = Promise.all(waits)
          .then(() => requests.restore(entry))
          .then((hit) => {
            if (hit) {
              hitDirs.add(entry.dir);
            }
          });
        started.push([entry.dir, promise]);
      }
      await Promise.all(started.map(([, promise]) => promise));
    },
    ran(dir, event) {
      if (byDir.has(dir)) {
        if (!ran.has(dir)) {
          ran.set(dir, new Set());
        }
        ran.get(dir).add(event);
      }
    },
    save() {
      if (!saved) {
        saved = Promise.all(
          candidates
            .filter(
              (entry) =>
                !hitDirs.has(entry.dir) &&
                entry.events.every(
                  (event) => ran.has(entry.dir) && ran.get(entry.dir).has(event),
                ) &&
                !entry.graph.some((p) => trash.has(p)) &&
                !isRemoved(entry),
            )
            .map((entry) => requests.save(entry)),
        );
      }
      return saved;
    },
    checkHits() {
      for (const entry of candidates) {
        const asked = ran.get(entry.dir);
        if (hitDirs.has(entry.dir) && !entry.events.every((event) => asked && asked.has(event))) {
          debugLog(`build hit ${entry.location} without its scripts in npm's rebuild`);
        }
      }
    },
    overlaps(paths) {
      return [...paths].some((other) =>
        candidates.some(({ dir }) => isAtOrBelow(other, dir) || isAtOrBelow(dir, other)),
      );
    },
    published: requests.published,
    report: requests.report,
  };
}
