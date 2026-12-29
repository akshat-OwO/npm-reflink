let toolchainInputs = null;
function keyToolchain(npmVersion, env = process.env) {
  if (!toolchainInputs) {
    toolchainInputs = {
      npmVersion,
      nodeVersion: process.versions.node,
      nodeAbi: process.versions.modules,
      platform: process.platform,
      arch: process.arch,
      libc: linuxLibc(),
    };
  }
  const nodeEnv = typeof env.NODE_ENV === 'string' ? env.NODE_ENV : null;
  return { ...toolchainInputs, nodeEnv };
}

function trackGitClones(path, pacotePath, clonedSpecs) {
  try {
    const git = require(require.resolve('@npmcli/git', { paths: [path.dirname(pacotePath)] }));
    if (!git || typeof git.clone !== 'function') {
      return false;
    }
    const original = git.clone;
    const wrapped = function npmReflinkGitClone(repo, ref, target, opts) {
      if (opts && typeof opts.spec === 'object' && opts.spec !== null) {
        clonedSpecs.add(opts.spec);
      }
      return original.apply(this, arguments);
    };
    git.clone = wrapped;
    return git.clone === wrapped;
  } catch (err) {
    debugLog(`git clone tracking unavailable: ${err && err.message}`);
    return false;
  }
}

function captureNpmConfig(path, npmDir) {
  try {
    const main = require.resolve('@npmcli/config', { paths: [npmDir] });
    const Config = require(main);
    const parseField = require(path.join(path.dirname(main), 'parse-field.js'));
    const envReplace = require(path.join(path.dirname(main), 'env-replace.js'));
    if (
      typeof Config !== 'function' ||
      typeof Config.prototype.load !== 'function' ||
      typeof parseField !== 'function' ||
      typeof envReplace !== 'function'
    ) {
      return null;
    }
    const captured = { config: null, parseField, envReplace, onLoad: null };
    const original = Config.prototype.load;
    Config.prototype.load = function npmReflinkConfigLoad(...args) {
      if (!captured.config) {
        captured.config = this;
      }
      const loading = original.apply(this, args);
      if (captured.onLoad && loading && typeof loading.then === 'function') {
        loading.then(captured.onLoad, () => {});
      }
      return loading;
    };
    return captured;
  } catch (err) {
    debugLog(`npm config capture unavailable: ${err && err.message}`);
    return null;
  }
}

function encodeConfigValue(value, depth = 0) {
  if (depth > 64) {
    throw new Error('config value nested too deeply');
  }
  if (value === undefined) {
    return ['undefined'];
  }
  if (value === null) {
    return ['null'];
  }
  switch (typeof value) {
    case 'boolean':
      return ['boolean', value];
    case 'string':
      return ['string', value];
    case 'number':
      return ['number', Object.is(value, -0) ? '-0' : String(value)];
    case 'object':
      break;
    default:
      throw new Error(`cannot encode a ${typeof value} config value`);
  }
  const proto = Object.getPrototypeOf(value);
  if (proto === Date.prototype) {
    return ['date', String(Date.prototype.getTime.call(value))];
  }
  if (proto === Array.prototype && Array.isArray(value)) {
    return ['array', Array.from(value, (item) => encodeConfigValue(item, depth + 1))];
  }
  if (proto === Object.prototype || proto === null) {
    return ['object', encodeConfigLayer(value, depth + 1)];
  }
  throw new Error(`cannot encode a ${Object.prototype.toString.call(value)} config value`);
}

function encodeConfigLayer(layer, depth = 0) {
  const out = Object.create(null);
  for (const key of Object.getOwnPropertyNames(layer || {}).sort()) {
    out[key] = encodeConfigValue(layer[key], depth);
  }
  return out;
}

function gitTarballFallbackRule(fs, path, pacotePath) {
  let source;
  try {
    source = fs.readFileSync(path.join(path.dirname(pacotePath), 'git.js'), 'utf8');
  } catch {
    return null;
  }
  if (
    source.includes("typeof er.statusCode === 'number' && er.statusCode >= 400") &&
    source.includes('/^TAR_/.test(er.code)')
  ) {
    return (er) =>
      Boolean(er) &&
      ((typeof er.statusCode === 'number' && er.statusCode >= 400) || /^TAR_/.test(er.code));
  }
  if (source.includes('er.constructor.name.match(/^Http/)')) {
    return (er) =>
      Boolean(er && er.constructor) && /^Http/.test(String(er.constructor.name));
  }
  return null;
}

function gitChildConfig(captured, fetcher, baseEnv) {
  const config = captured && captured.config;
  if (!config || !config.loaded || !(config.data instanceof Map)) {
    return null;
  }
  try {
    const { parseField, envReplace } = captured;
    const skipped = (baseEnv._PACOTE_NO_PREPARE_ || '').split('\n').filter(Boolean);
    const env = {
      ...baseEnv,
      _PACOTE_NO_PREPARE_: skipped.concat(fetcher.resolved).join('\n'),
    };
    const opts = { platform: config.platform, types: config.types, home: config.home, env };
    const resolve = (raw) => {
      const out = Object.create(null);
      for (const [key, value] of Object.entries(raw || {})) {
        const k = envReplace(key, env);
        out[k] = parseField(value, k, opts);
      }
      return out;
    };
    const fileLayer = (where) => {
      const layer = config.data.get(where);
      if (!layer) {
        throw new Error(`no ${where} config layer`);
      }
      return resolve(layer.loadError ? null : layer.raw);
    };
    const fromEnv = Object.create(null);
    const rawEnv = Object.create(null);
    for (const [envKey, envVal] of Object.entries(env)) {
      if (!/^npm_config_/i.test(envKey)) {
        continue;
      }
      rawEnv[envKey] = String(envVal);
      if (envVal === '') {
        continue;
      }
      let key = envKey.slice('npm_config_'.length);
      if (!key.startsWith('//')) {
        key = key.replace(/(?!^)_/g, '-').toLowerCase();
      }
      fromEnv[key] = envVal;
    }
    const defaults = config.data.get('default');
    if (!defaults || !defaults.data) {
      return null;
    }
    return {
      default: encodeConfigLayer(defaults.data),
      builtin: encodeConfigLayer(fileLayer('builtin')),
      global: encodeConfigLayer(fileLayer('global')),
      user: encodeConfigLayer(fileLayer('user')),
      env: encodeConfigLayer(resolve(fromEnv)),
      rawEnv,
      cli: [].concat(fetcher.npmInstallCmd).concat(fetcher.npmCliConfig).map(String),
    };
  } catch (err) {
    debugLog(`npm config unreadable: ${err && err.message}`);
    return null;
  }
}

function hostedTarballEligible(pacote, fetcher) {
  const h = fetcher.spec && fetcher.spec.hosted;
  return Boolean(
    h &&
      typeof pacote.GitFetcher.repoUrl === 'function' &&
      fetcher.resolved === pacote.GitFetcher.repoUrl(h, { noCommittish: false }) &&
      h.tarball,
  );
}

async function probeHostedTarball({ fs, path, pacote, fallsBack }, fetcher, tarballUrl) {
  const os = require('node:os');
  let tmp = null;
  try {
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-git-probe-'));
    const nameat = fetcher.spec.name ? `${fetcher.spec.name}@` : '';
    await new pacote.RemoteFetcher(tarballUrl, {
      ...fetcher.opts,
      allowGitIgnore: true,
      pkgid: `git:${nameat}${fetcher.resolved}`,
      resolved: fetcher.resolved,
      integrity: null,
    }).extract(tmp);
    return 'tarball';
  } catch (er) {
    const source = tmp && fallsBack(er) ? 'clone' : null;
    debugLog(`git probe ${source ? 'fell back' : 'failed'}: ${er && (er.code || er.message)}`);
    return source;
  } finally {
    if (tmp) {
      try {
        fs.rmSync(tmp, { recursive: true, force: true });
      } catch {
      }
    }
  }
}

function gitFetchFacts(pacote, fetcher, baseEnv, canTellSource) {
  const sha = fetcher && fetcher.spec && fetcher.spec.gitCommittish;
  const pinned =
    fetcher instanceof pacote.GitFetcher &&
    typeof sha === 'string' &&
    /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(sha) &&
    fetcher.resolvedSha === sha;
  const prepareSkipped = (baseEnv._PACOTE_NO_PREPARE_ || '')
    .split('\n')
    .includes(fetcher && fetcher.resolved);
  const hosted = pinned && hostedTarballEligible(pacote, fetcher);
  const tarballUrl = hosted ? fetcher.spec.hosted.tarball({ noCommittish: false }) : null;
  const sourceUnknown = hosted && (!canTellSource || typeof tarballUrl !== 'string');
  return { cacheable: pinned && !prepareSkipped && !sourceUnknown, hosted, tarballUrl };
}

function createNpmConfig(path, npmDir, env) {
  const configMain = require.resolve('@npmcli/config', { paths: [npmDir] });
  const Config = require(configMain);
  const defs = require(require.resolve('@npmcli/config/lib/definitions', { paths: [npmDir] }));
  const libDir = path.dirname(configMain);
  const parseField = require(path.join(libDir, 'parse-field.js'));
  const envReplace = require(path.join(libDir, 'env-replace.js'));
  if (
    typeof Config !== 'function' ||
    !defs ||
    typeof defs.flatten !== 'function' ||
    typeof parseField !== 'function' ||
    typeof envReplace !== 'function'
  ) {
    throw new Error('unsupported npm config API');
  }
  const config = new Config({
    npmPath: npmDir,
    definitions: defs.definitions,
    flatten: defs.flatten,
    nerfDarts: defs.nerfDarts,
    shorthands: defs.shorthands,
    argv: [...process.argv],
    excludeNpmCwd: false,
    warn: false,
    env,
  });
  return { config, parseField, envReplace };
}

async function loadNpmConfig({ path, npmDir, npmVersion, command }) {
  readNpmCompileCache(npmDir);
  const env = { ...process.env };
  const captured = createNpmConfig(path, npmDir, env);
  const { config } = captured;
  await config.load();
  const scope = config.get('scope');
  if (scope && !/^@/.test(scope)) {
    config.set('scope', `@${scope}`, config.find('scope'));
  }
  const written = ['NODE_ENV', 'npm_config_user_agent'];
  const before = written.map((name) => [name, Object.hasOwn(process.env, name), process.env[name]]);
  let flatConfig;
  try {
    flatConfig = config.flat;
  } finally {
    for (const [name, had, value] of before) {
      if (process.env[name] !== value || Object.hasOwn(process.env, name) !== had) {
        env[name] = process.env[name];
      }
      if (had) {
        process.env[name] = value;
      } else {
        delete process.env[name];
      }
    }
  }
  const flat = { ...flatConfig, nodeVersion: process.version, npmVersion, npmCommand: command };
  env.COLOR = flat.color ? '1' : '0';
  env.npm_command = command;
  return { captured, env, flat };
}

async function loadNpmContext({ fs, path, npmDir, npmVersion, command }) {
  readNpmCompileCache(npmDir);
  laterPart().findNpmModulesFaster(npmDir);
  laterPart().loadRareModulesWhenUsed(npmDir);
  laterPart().installPackumentIndexHook(fs, path, npmDir);
  laterPart().installResolutionWrappers(path, npmDir);
  const pacotePath = require.resolve('pacote', { paths: [npmDir] });
  const pacote = require(pacotePath);
  const getFetcher = require(path.join(path.dirname(pacotePath), 'fetcher.js')).get;
  if (
    typeof getFetcher !== 'function' ||
    typeof pacote.GitFetcher !== 'function' ||
    typeof pacote.RemoteFetcher !== 'function'
  ) {
    throw new Error('unsupported npm config or pacote API');
  }
  const { captured, env, flat } = await loadNpmConfig({ path, npmDir, npmVersion, command });
  const opts = {
    nodeVersion: process.version,
    ...flat,
    cache: flat.cache || path.join(require('node:os').homedir(), '.npm/_cacache'),
  };
  const fallsBack = gitTarballFallbackRule(fs, path, pacotePath);
  let clonesTrackable = null;
  const canTrackClones = () => {
    if (clonesTrackable === null) {
      clonesTrackable = false;
      try {
        const git = require(require.resolve('@npmcli/git', { paths: [path.dirname(pacotePath)] }));
        clonesTrackable = Boolean(git) && typeof git.clone === 'function';
      } catch {
      }
    }
    return clonesTrackable;
  };
  let preparing = null;
  return {
    command,
    npmDir,
    captured,
    env,
    flat,
    opts,
    pacote,
    getFetcher,
    fallsBack,
    get canTellSource() {
      return Boolean(fallsBack) && canTrackClones();
    },
    gitPreparation() {
      if (!preparing) {
        const Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
        if (typeof Arborist !== 'function') {
          throw new Error('unsupported Arborist API');
        }
        const clonedSpecs = new Set();
        if (!trackGitClones(path, pacotePath, clonedSpecs)) {
          throw new Error('Git clones can not be tracked');
        }
        preparing = { getFetcher, Arborist, clonedSpecs };
      }
      return preparing;
    },
  };
}
