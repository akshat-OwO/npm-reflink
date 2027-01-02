const BUILD_CONFIG_LAYERS = ['default', 'builtin', 'global', 'user', 'project', 'env', 'cli'];
const ISOLATE_SCRIPTS_TIMEOUT_MS = 30 * 60_000;

function pendingDepScriptDirs(path, where, scriptPlan, isBuilt) {
  const dirs = new Set();
  for (const item of scriptPlan) {
    if (!item.isWorkspace && !isBuilt(item)) {
      dirs.add(path.resolve(where, item.cwdRel));
    }
  }
  return [...dirs];
}

function buildCacheConfig(config, env = process.env) {
  if (!config || !config.loaded || !(config.data instanceof Map)) {
    return null;
  }
  try {
    const out = {};
    for (const where of BUILD_CONFIG_LAYERS) {
      const layer = config.data.get(where);
      if (!layer || !layer.data) {
        throw new Error(`no ${where} config layer`);
      }
      out[where] = encodeConfigLayer(layer.data);
    }
    const rawEnv = Object.create(null);
    for (const [envKey, envVal] of Object.entries(env)) {
      if (/^npm_config_/i.test(envKey)) {
        rawEnv[envKey] = String(envVal);
      }
    }
    const nodeGyp = scriptNodeGyp(config);
    if (nodeGyp !== null) {
      rawEnv.npm_config_node_gyp = nodeGyp;
    }
    out.rawEnv = rawEnv;
    return out;
  } catch (err) {
    debugLog(`build cache off: npm config unreadable: ${err && err.message}`);
    return null;
  }
}

function scriptNodeGyp(config) {
  if (!config.defaults || Object.prototype.hasOwnProperty.call(config.defaults, 'node-gyp')) {
    return null;
  }
  const path = require('node:path');
  const runScript = require.resolve('@npmcli/run-script', { paths: [config.npmPath] });
  return require.resolve('node-gyp/bin/node-gyp.js', { paths: [path.dirname(runScript)] });
}

function createBuildCache({
  spawn,
  fs,
  path,
  bin,
  loadConfig,
  flat,
  env,
  npmVersion,
  candidates,
  where,
}) {
  if (process.env.NPM_REFLINK_BUILD_CACHE === '0' || candidates.length === 0) {
    return null;
  }
  const config = loadConfig();
  if (!config) {
    return null;
  }
  const umask = typeof flat.umask === 'number' ? flat.umask : undefined;
  const worker = createWorkerClient({
    spawn,
    fs,
    path,
    bin,
    cacheDir: typeof flat.cache === 'string' ? flat.cache : null,
  });
  const keyOf = (candidate, toolchain, cfg) => ({
    ...toolchain,
    ...candidate.key,
    config: cfg,
  });
  const toolchain = keyToolchain(npmVersion, env);
  const entries = candidates
    .filter((c) => c && typeof c.location === 'string' && c.key && typeof c.key === 'object')
    .map((c) => ({
      candidate: c,
      location: c.location,
      dir: path.resolve(where, c.location),
      key: keyOf(c, toolchain, config),
      nodeModules: Array.isArray(c.nodeModules) ? c.nodeModules : [],
      dependencies: (Array.isArray(c.dependencies) ? c.dependencies : []).map((d) => ({
        name: d.name,
        dir: path.resolve(where, d.location),
        integrity: d.integrity,
        bundlePath: d.bundlePath,
        bins: d.bins,
      })),
      bins: Array.isArray(c.bins) ? c.bins.map((t) => path.resolve(where, c.location, t)) : [],
    }));
  const hits = new Set();
  const requests = buildCacheRequests(fs, path, worker, umask);
  let saving = true;
  return {
    hits,
    where,
    get dead() {
      return worker.dead;
    },
    async serve() {
      const done = new Map();
      const restore = async (entry) => {
        if (await requests.restore(entry)) {
          hits.add(entry.location);
        }
      };
      const sorted = [...entries].sort((a, b) =>
        a.location < b.location ? -1 : a.location > b.location ? 1 : 0,
      );
      for (const entry of sorted) {
        let ancestor = null;
        for (const [location, promise] of done) {
          if (
            entry.location.startsWith(`${location}/node_modules/`) &&
            (!ancestor || location.length > ancestor.location.length)
          ) {
            ancestor = { location, promise };
          }
        }
        const started = ancestor ? ancestor.promise.then(() => restore(entry)) : restore(entry);
        done.set(entry.location, started);
      }
      await Promise.all(done.values());
    },
    rekey(npmConfig, npmEnv) {
      if (!npmConfig) {
        saving = false;
        debugLog("build cache: saving off: npm's loaded config is unreadable");
        return;
      }
      const npmToolchain = keyToolchain(npmVersion, npmEnv);
      if (
        canonicalJson({ ...npmToolchain, config: npmConfig }) !==
        canonicalJson({ ...toolchain, config })
      ) {
        debugLog(
          'build cache: npm loaded another config than the hook served' +
            " with; saving under npm's",
        );
      }
      for (const entry of entries) {
        entry.key = keyOf(entry.candidate, npmToolchain, npmConfig);
      }
    },
    async save(skip) {
      if (!saving) {
        return;
      }
      await Promise.all(
        entries
          .filter((entry) => !hits.has(entry.location) && !skip.has(entry.location))
          .map((entry) => requests.save(entry)),
      );
    },
    async isolateForScripts(dirs) {
      const res = await worker.request(
        { op: 'isolate-for-scripts', cwd: where, dirs, umask },
        { timeoutMs: ISOLATE_SCRIPTS_TIMEOUT_MS },
      );
      if (!res || !res.ok) {
        throw new Error((res && res.error) || 'the npm-reflink worker stopped');
      }
      return res;
    },
    async renewOwnFiles(trees) {
      if (!trees || trees.length === 0) {
        return;
      }
      try {
        await worker.request({ op: 'own-files', step: 'renew', cwd: where, trees, umask });
      } catch (err) {
        debugLog(`own files: not recorded: ${err && err.message}`);
      }
    },
    published: requests.published,
    report: requests.report,
  };
}

function canonicalJson(value) {
  return JSON.stringify(value, (_key, v) =>
    v && typeof v === 'object' && !Array.isArray(v)
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, v[k]]))
      : v,
  );
}

function buildCacheRequests(fs, path, worker, umask) {
  const stats = { hit: 0, miss: 0, saved: 0, skipped: 0 };
  const publishing = [];
  const reason = (res) => (res ? res.reason || res.error : 'worker unavailable');
  return {
    async restore(entry) {
      debugLog(`build restore start ${entry.location}`);
      const res = await worker.request({
        op: 'build-extract',
        key: entry.key,
        dest: entry.dir,
        linkedBins: (entry.bins || []).map((file) => path.relative(entry.dir, file)),
        dependencies: entry.dependencies,
        keptDependencies: entry.keptDependencies,
        umask,
      });
      if (res && res.ok && res.hit) {
        stats.hit += 1;
        debugLog(`build hit ${entry.location}`);
        return true;
      }
      stats.miss += 1;
      debugLog(`build miss (${reason(res)}) ${entry.location}`);
      return false;
    },
    async save(entry) {
      const execMode = 0o777 & ~process.umask();
      const changed = (entry.bins || []).find((file) => {
        try {
          const { mode, nlink } = fs.statSync(file);
          const linkedToStore = (mode & 0o777) === 0o555 && nlink > 1;
          return (mode & 0o777) !== execMode && !linkedToStore;
        } catch {
          return true;
        }
      });
      if (changed) {
        stats.skipped += 1;
        debugLog(`build save skipped (a script changed bin target ${changed}) ${entry.location}`);
        return;
      }
      let onProjectRead;
      const projectRead = new Promise((resolve) => {
        onProjectRead = resolve;
      });
      const saved = worker
        .request(
          {
            op: 'build-ingest',
            key: entry.key,
            src: entry.dir,
            nodeModules: entry.nodeModules,
            dependencies: entry.dependencies,
            keptDependencies: entry.keptDependencies,
            umask,
          },
          { onProjectRead },
        )
        .then((res) => {
          if (res && res.ok && res.saved !== 'skipped') {
            stats.saved += 1;
            debugLog(`build save ${res.saved} ${entry.location}`);
          } else {
            stats.skipped += 1;
            debugLog(`build save skipped (${reason(res)}) ${entry.location}`);
          }
        });
      publishing.push(saved);
      await Promise.race([projectRead, saved]);
    },
    async published() {
      await Promise.all(publishing);
    },
    report() {
      debugLog(
        `build cache: hits=${stats.hit} misses=${stats.miss}` +
          ` saved=${stats.saved} skipped=${stats.skipped}`,
      );
    },
  };
}

const BUILD_SCRIPT_EVENTS = ['preinstall', 'install', 'postinstall'];

function utf8Compare(a, b) {
  return Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'));
}

function subtreeDigest(crypto, root, graph) {
  const order = [root];
  const index = new Map([[root, 0]]);
  const listed = [];
  const direct = [];
  for (let next = 0; next < order.length; next += 1) {
    const node = order[next];
    const content = graph.contentId(node);
    if (content === null || content === undefined) {
      return null;
    }
    const declared = new Set(graph.depNames(node));
    const metaPeers = new Set(graph.metaPeerNames(node).filter((name) => !declared.has(name)));
    const names = [...new Set([...declared, ...metaPeers])].sort(utf8Compare);
    const edges = [];
    for (const name of names) {
      const target = graph.resolve(node, name);
      if (target === undefined) {
        return null;
      }
      if (target === null) {
        if (!metaPeers.has(name)) {
          edges.push([name, null]);
        }
        continue;
      }
      if (next === 0) {
        direct.push([name, target]);
      }
      let number = index.get(target);
      if (number === undefined) {
        number = order.length;
        order.push(target);
        index.set(target, number);
      }
      edges.push([name, number]);
    }
    const runs = Boolean(graph.runs(node));
    const gyp = runs ? graph.gypDecision(node) : null;
    listed.push(gyp === null ? [content, runs, edges] : [content, runs, edges, gyp]);
  }
  const digest = crypto.createHash('sha256').update(JSON.stringify(listed)).digest('hex');
  return { digest, nodes: order, direct };
}

function arboristScriptGate(fs, path, arboristLib) {
  let source;
  let isScriptAllowed = null;
  try {
    source = fs.readFileSync(path.join(arboristLib, 'arborist', 'rebuild.js'), 'utf8');
    if (source.includes('isScriptAllowed')) {
      ({ isScriptAllowed } = require(path.join(arboristLib, 'script-allowed.js')));
    }
  } catch (err) {
    debugLog(`build cache off: cannot read Arborist's script gate (${err && err.message})`);
    return null;
  }
  if (!source.includes('isScriptAllowed')) {
    return () => true;
  }
  if (typeof isScriptAllowed !== 'function') {
    return null;
  }
  if (source.includes('isScriptAllowed(node.target, this.options.allowScripts) === true')) {
    return (node, options) =>
      Boolean(options.dangerouslyAllowAllScripts) ||
      Boolean(node.isWorkspace) ||
      isScriptAllowed(node.target || node, options.allowScripts) === true;
  }
  if (source.includes('isScriptAllowed(node, this.options.allowScripts) === false')) {
    return (node, options) =>
      Boolean(options.dangerouslyAllowAllScripts) ||
      isScriptAllowed(node, options.allowScripts) !== false;
  }
  debugLog("build cache off: unknown Script Policy gate in Arborist's rebuild.js");
  return null;
}

function nestedNodeModules(fs, path, dir) {
  const entries = [];
  let names;
  try {
    names = fs.readdirSync(path.join(dir, 'node_modules'), { withFileTypes: true });
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return entries;
    }
    throw err;
  }
  for (const dirent of names) {
    if (dirent.name.startsWith('@') && dirent.isDirectory()) {
      const children = fs.readdirSync(path.join(dir, 'node_modules', dirent.name));
      if (children.length === 0) {
        entries.push(`${dirent.name}/`);
      }
      for (const child of children) {
        entries.push(`${dirent.name}/${child}`);
      }
    } else {
      entries.push(dirent.name);
    }
  }
  return entries.sort(utf8Compare);
}

function buildCacheOff(arb) {
  const options = (arb && arb.options) || {};
  return Boolean(
    options.ignoreScripts || options.global || options.dryRun || options.packageLockOnly,
  );
}
