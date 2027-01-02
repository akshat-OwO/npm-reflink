function patchArboristBuildIdealTree(x) {
  const {
    arboristLib,
    npmDir,
    pacote,
    path,
    fs,
    stats,
    ensureClient,
    spawn,
    bin,
    resolveInflight,
    resolvePrefetched,
    resolveDownloading,
    resolveLookups,
  } = x;
  const off = resolutionPrefetchOff();
  if (off) {
    debugLog(`resolution prefetch off: ${off}`);
    return;
  }
  if (!arboristLib) {
    return;
  }
  let Arborist;
  try {
    Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  } catch {
    return;
  }
  const proto = Arborist && Arborist.prototype;
  const originalBuild = proto && proto.buildIdealTree;
  if (typeof originalBuild !== 'function' || originalBuild.npmReflinkResolvePrefetch) {
    return;
  }
  const fetcherProto = pacote.RegistryFetcher.prototype;
  const originalPackument = fetcherProto.packument;
  if (typeof originalPackument === 'function' && !originalPackument.npmReflinkShare) {
    fetcherProto.packument = function npmReflinkPackument(...args) {
      const cache = this.packumentCache;
      if (cache && typeof cache.npmReflinkShare === 'function') {
        return cache.npmReflinkShare(this, () => originalPackument.apply(this, args));
      }
      return originalPackument.apply(this, args);
    };
    fetcherProto.packument.npmReflinkShare = true;
  }
  let deps = null;
  const wrappedBuild = function npmReflinkBuildIdealTree(options = {}) {
    let session = null;
    if (!this.idealTree) {
      try {
        deps = deps || loadResolutionDeps(fs, path, npmDir, arboristLib);
        session = startResolutionPrefetch(
          {
            fs,
            path,
            pacote,
            deps,
            arboristLib,
            stats,
            ensureClient,
            spawn,
            bin,
            inflight: resolveInflight,
            prefetched: resolvePrefetched,
            downloading: resolveDownloading,
            lookups: resolveLookups,
          },
          this,
          options,
        );
      } catch (err) {
        debugLog(`resolution prefetch off: ${err && err.message}`);
        session = null;
      }
    }
    if (!session) {
      return originalBuild.call(this, options);
    }
    return session.run(() => originalBuild.call(this, options));
  };
  wrappedBuild.npmReflinkResolvePrefetch = true;
  proto.buildIdealTree = wrappedBuild;
}
