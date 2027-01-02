function attachPrefetchWalk(p) {
  const {
    opts,
    deps,
    registrySpec,
    packumentFor,
    pick,
    platform,
    local,
    legacyPeerDeps,
  } = p;
  p.locked = null;
  p.overrides = new Map();
  p.urlOverrides = { names: new Set(), urls: new Set() };
  p.workspaceNames = new Set();
  const updateAll = opts.update === true || Boolean(opts.update && opts.update.all);
  const updateNames = new Set(
    Array.isArray(opts.update)
      ? opts.update
      : opts.update && Array.isArray(opts.update.names)
        ? opts.update.names
        : [],
  );

  function lockedSatisfies(location, name, spec) {
    if (!p.locked || updateAll || updateNames.has(name)) {
      return false;
    }
    const prefix = location ? `${location}/` : '';
    const entry = p.locked[`${prefix}node_modules/${name}`] || p.locked[`node_modules/${name}`];
    if (!entry || entry.link || typeof entry.version !== 'string') {
      return false;
    }
    if (spec.type === 'tag') {
      return true;
    }
    try {
      return deps.semver.satisfies(entry.version, spec.fetchSpec, true);
    } catch {
      return false;
    }
  }

  const versions = new Map();

  function overrideFor(name, mani) {
    const list = p.overrides.get(name);
    if (!list) {
      return null;
    }
    for (const { range, value } of list) {
      if (!range) {
        return value;
      }
      if (mani && deps.semver.satisfies(mani.version, range, true)) {
        return value;
      }
    }
    return null;
  }

  async function resolveEdge(name, raw, flags, location) {
    if (p.settled || typeof raw !== 'string' || p.workspaceNames.has(name)) {
      return;
    }
    let spec = registrySpec(name, raw);
    if (!spec || lockedSatisfies(location, name, spec)) {
      return;
    }
    const direct = p.overrides.get(name);
    if (direct && direct.some((o) => !o.range)) {
      spec = registrySpec(name, overrideFor(name, null));
      if (!spec) {
        return;
      }
    }
    let packument = await packumentFor(spec);
    if (!packument || p.settled) {
      return;
    }
    let mani = pick(packument, spec);
    if (mani && direct) {
      const value = overrideFor(name, mani);
      const overridden = value ? registrySpec(name, value) : null;
      if (overridden && overridden.raw !== spec.raw) {
        spec = overridden;
        packument = await packumentFor(spec);
        if (!packument || p.settled) {
          return;
        }
        mani = pick(packument, spec);
      }
    }
    if (mani) {
      visit(
        mani,
        location !== null,
        name !== mani.name && !p.sameRegistry(name, mani.name)
          ? flags | DEP_CROSS_REGISTRY
          : flags,
      );
    }
  }

  function installable(mani) {
    if (!mani.os && !mani.cpu && !mani.libc) {
      return true;
    }
    try {
      deps.checkPlatform(mani, false, platform);
      return true;
    } catch {
      return false;
    }
  }

  function visit(mani, directEdge, flags) {
    const id = `${mani.name}@${mani.version}`;
    let node = versions.get(id);
    if (!installable(mani)) {
      flags &= ~DEP_INSTALLABLE;
    }
    if (node) {
      const merged = node.flags | flags;
      if (merged === node.flags) {
        if (directEdge && !node.tarball) {
          p.considerTarball(node, true);
        }
        return;
      }
      node.flags = merged;
    } else {
      node = { flags, mani, tarball: false };
      versions.set(id, node);
      local.versions += 1;
    }
    walk(mani, node.flags & ~DEP_CROSS_REGISTRY, null, false);
    p.considerTarball(node, directEdge);
  }

  function walk(mani, flags, location, isRoot) {
    const edges = new Map();
    const add = (field, edgeFlags) => {
      const map = mani[field];
      if (!map || typeof map !== 'object') {
        return;
      }
      for (const [name, raw] of Object.entries(map)) {
        edges.set(name, [raw, edgeFlags]);
      }
    };
    if (!legacyPeerDeps) {
      const meta = mani.peerDependenciesMeta || {};
      const peers = mani.peerDependencies;
      if (peers && typeof peers === 'object') {
        for (const [name, raw] of Object.entries(peers)) {
          if (!(meta[name] && meta[name].optional)) {
            edges.set(name, [raw, flags & ~DEP_NOT_PEER]);
          }
        }
      }
    }
    if (isRoot) {
      add('devDependencies', flags & ~DEP_PROD);
    }
    add('dependencies', flags);
    add('optionalDependencies', flags & ~DEP_REQUIRED);
    const bundled = mani.bundleDependencies || mani.bundledDependencies;
    const bundledNames = isRoot
      ? new Set()
      : new Set(
          Array.isArray(bundled)
            ? bundled
            : bundled === true
              ? Object.keys(mani.dependencies || {})
              : [],
        );
    for (const [name, [raw, edgeFlags]] of edges) {
      if (!bundledNames.has(name)) {
        resolveEdge(name, raw, edgeFlags, location).catch(() => {});
      }
    }
  }
  Object.assign(p, { updateAll, installable, updateNames, walk, resolveEdge });
}
