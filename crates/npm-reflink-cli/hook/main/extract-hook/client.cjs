function attachExtractClient(x) {
  const {
    npmConfig,
    fs,
    path,
    npmDir,
    pacote,
    getFetcher,
    extractedIntegrity,
    stats,
    pendingResolutions,
    spawn,
    bin,
    packumentIndex,
  } = x;
  function scriptsIgnored(opts) {
    if (opts && opts.ignoreScripts === true) {
      return true;
    }
    const cfg = npmConfig && npmConfig.config;
    return Boolean(cfg && typeof cfg.get === 'function' && cfg.get('ignore-scripts'));
  }
  let scriptGate;
  x.scriptGate = () => {
    if (scriptGate === undefined) {
      scriptGate = x.arboristLib ? arboristScriptGate(fs, path, x.arboristLib) : null;
    }
    return scriptGate;
  };
  const nodesByPath = new WeakMap();
  function scriptsSkipped(dest, opts) {
    if (scriptsIgnored(opts)) {
      return true;
    }
    const arb = x.activeArborist;
    if (!arb || !arb.idealTree || !arb.idealTree.inventory || typeof dest !== 'string') {
      return false;
    }
    const gate = x.scriptGate();
    if (!gate) {
      return false;
    }
    let byPath = nodesByPath.get(arb.idealTree);
    if (!byPath) {
      byPath = new Map();
      for (const node of arb.idealTree.inventory.values()) {
        if (node && typeof node.path === 'string') {
          byPath.set(path.resolve(node.path), node);
        }
      }
      nodesByPath.set(arb.idealTree, byPath);
    }
    const node = byPath.get(path.resolve(dest));
    if (!node || node.isProjectRoot || node.isWorkspace || node.inBundle || node.isLink) {
      return false;
    }
    try {
      return gate(node, arb.options || {}) === false;
    } catch {
      return false;
    }
  }
  async function needsMutableForProjectScripts(opts) {
    if (scriptsIgnored(opts)) {
      return x.runsLinkScripts(true);
    }
    return (await projectRunsScripts()) || x.runsLinkScripts(false);
  }
  function projectRunsScripts() {
    if (x.projectMutablePromise) {
      return x.projectMutablePromise;
    }
    x.projectMutablePromise = (async () => {
      const cfg = npmConfig && npmConfig.config;
      const prefix =
        (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) || process.cwd();
      const hasInstallScript = (dir, pkg, events) => {
        const scripts = pkg && typeof pkg.scripts === 'object' && pkg.scripts ? pkg.scripts : null;
        if (
          scripts &&
          events.some((ev) => typeof scripts[ev] === 'string' && scripts[ev].length > 0)
        ) {
          return true;
        }
        return Boolean(
          pkg && pkg.gypfile !== false && fs.existsSync(path.join(dir, 'binding.gyp')),
        );
      };
      let rootPkg;
      try {
        rootPkg = JSON.parse(fs.readFileSync(path.join(prefix, 'package.json'), 'utf8'));
      } catch {
        return !cfg;
      }
      if (
        hasInstallScript(prefix, rootPkg, [
          ...ROOT_LIFECYCLE_EVENTS,
          'predependencies',
          'dependencies',
          'postdependencies',
        ])
      ) {
        return true;
      }
      if (rootPkg && rootPkg.workspaces) {
        try {
          const mapWorkspaces = require(
            require.resolve('@npmcli/map-workspaces', { paths: [npmDir] }),
          );
          const workspaces = await mapWorkspaces({ cwd: prefix, pkg: rootPkg });
          for (const wsDir of workspaces.values()) {
            try {
              const wsPkg = JSON.parse(fs.readFileSync(path.join(wsDir, 'package.json'), 'utf8'));
              if (hasInstallScript(wsDir, wsPkg, LINK_LIFECYCLE_EVENTS)) {
                return true;
              }
            } catch {
              return true;
            }
          }
        } catch {
          return true;
        }
      }
      return false;
    })();
    return x.projectMutablePromise;
  }

  function integrityMemoKey(fetcher, opts) {
    if (opts.integrity) {
      const sha1 = sha1OnlyIntegrity(String(opts.integrity));
      return sha1 ? { sha1 } : null;
    }
    if (typeof opts.resolved === 'string') {
      if (!(fetcher instanceof pacote.RemoteFetcher) || typeof fetcher.resolved !== 'string') {
        return null;
      }
      const url = requestCacheUrl(fetcher.resolved);
      return url ? { tarball: url } : null;
    }
    if (
      !(fetcher instanceof pacote.RegistryFetcher) ||
      typeof fetcher.packumentUrl !== 'string' ||
      !fetcher.spec ||
      fetcher.spec.type !== 'version' ||
      typeof fetcher.spec.fetchSpec !== 'string'
    ) {
      return null;
    }
    const url = requestCacheUrl(fetcher.packumentUrl);
    return url ? { packument: url, version: fetcher.spec.fetchSpec } : null;
  }

  function requestCacheUrl(raw) {
    try {
      const url = new URL(raw);
      if (url.protocol !== 'https:' && url.protocol !== 'http:') {
        return null;
      }
      url.username = '';
      url.password = '';
      url.hash = '';
      return url.href;
    } catch {
      return null;
    }
  }

  function bridgeableFetcher(spec, dest, opts) {
    if (
      typeof dest !== 'string' ||
      !path.isAbsolute(dest) ||
      !opts ||
      typeof opts !== 'object' ||
      (opts.integrity && !sha1OnlyIntegrity(String(opts.integrity))) ||
      (x.client && x.client.dead)
    ) {
      return null;
    }
    let fetcher;
    try {
      fetcher = getFetcher(spec, opts);
    } catch {
      return null;
    }
    return fetcher instanceof pacote.RegistryFetcher || fetcher instanceof pacote.RemoteFetcher
      ? fetcher
      : null;
  }

  function bridgeExtracted(fetcher, dest, result, opts) {
    const reported = result && result.integrity ? String(result.integrity) : '';
    const sha512 = pickSha512(reported);
    if (!sha512 && !/(?:^|\s)sha1-/.test(reported)) {
      return;
    }
    const folder = path.resolve(dest);
    if (sha512) {
      extractedIntegrity.set(folder, sha512);
    }
    if (ensureClient(opts).dead) {
      return;
    }
    const key = integrityMemoKey(fetcher, opts);
    if (key) {
      stats.memo += 1;
    }
    stats.bridge += 1;
    const url = typeof fetcher.resolved === 'string' ? requestCacheUrl(fetcher.resolved) : null;
    const manifestFields =
      fetcher instanceof pacote.RegistryFetcher &&
      fetcher.package &&
      typeof fetcher.packumentUrl === 'string' &&
      typeof fetcher.package.version === 'string' &&
      fetcher.package.version.length > 0
        ? {
            manifestKey: {
              packument: requestCacheUrl(fetcher.packumentUrl),
              version: fetcher.package.version,
            },
            manifestBins: packageBinTargets(fetcher.package),
          }
        : {};
    const pending = x.client
      .request(
        { op: 'bridge', integrity: reported, key, url, ...manifestFields },
        { background: true },
      )
      .then((res) => {
        if (!res || !res.ok) {
          debugLog(`bridge failed: ${res ? res.error : 'worker unavailable'} ${dest}`);
          return;
        }
        const learned = pickSha512(res.integrity);
        if (learned && !sha512) {
          extractedIntegrity.set(folder, learned);
        }
        const memo = res.memo === true ? '' : res.memo ? ` (memo not written: ${res.memo})` : '';
        debugLog(`bridge ${res.ingested}${memo} ${dest}`);
      })
      .catch((err) => debugLog(`bridge failed: ${err && err.message} ${dest}`))
      .finally(() => pendingResolutions.delete(pending));
    if (!sha512) {
      pendingResolutions.add(pending);
    }
  }

  async function settleAll(pending) {
    while (pending.size > 0) {
      await Promise.allSettled([...pending]);
    }
  }

  function ensureClient(opts) {
    if (!x.client) {
      x.client = createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof opts.cache === 'string' ? opts.cache : null,
      });
    }
    return x.client;
  }
  function attachIndex() {
    attachPackumentIndexRuntime(
      packumentIndex,
      (sha512, cachePath, force) => {
        const worker = ensureClient({ cache: cachePath });
        if (worker && !worker.dead) {
          worker
            .request(
              { op: 'packument-index', integrity: sha512, cachePath, force },
              { background: true },
            )
            .catch(() => {});
        }
      },
      (src, encoding, cachePath) => {
        const worker = ensureClient({ cache: cachePath });
        if (!worker || worker.dead) {
          return Promise.resolve(null);
        }
        return worker.request({
          op: 'ingest-packument',
          src,
          encoding,
          cachePath,
          deleteSrc: true,
        });
      },
    );
  }
  x.attachIndex = attachIndex;
  Object.assign(x, {
    needsMutableForProjectScripts,
    scriptsIgnored,
    scriptsSkipped,
    ensureClient,
    settleAll,
    bridgeableFetcher,
    bridgeExtracted,
    requestCacheUrl,
  });
}
