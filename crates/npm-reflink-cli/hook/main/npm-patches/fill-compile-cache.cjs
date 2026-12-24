const FILL_AGAIN_AFTER_MS = 24 * 60 * 60 * 1000;

const COMPILE_CACHE_FILLER = `
const fs = require('node:fs');
const Module = require('node:module');
const task = process.argv[1];
const { modules, cached } = JSON.parse(fs.readFileSync(task, 'utf8'));
try {
  require('node:os').setPriority(19);
} catch {}
Module.enableCompileCache();
for (const file of modules) {
  try {
    require(file);
  } catch {}
}
if (Module.flushCompileCache) {
  Module.flushCompileCache();
  try {
    fs.utimesSync(cached, new Date(), new Date());
    fs.rmSync(task, { force: true });
  } catch {}
}
process.exit(0);
`;

const V8_OPTION = /^--(?:max|huge-max|stack|jitless|expose-gc|disallow-code|interpreted-frames)/;

function onlyV8Options(options) {
  return options.filter((option) => V8_OPTION.test(option.replace(/_/g, '-')));
}

function compileCacheIsNpms() {
  const { enableCompileCache, getCompileCacheDir } = require('node:module');
  return (
    typeof enableCompileCache === 'function' &&
    typeof getCompileCacheDir === 'function' &&
    !getCompileCacheDir() &&
    !process.env.NODE_COMPILE_CACHE &&
    !process.env.NODE_DISABLE_COMPILE_CACHE &&
    !process.env.NODE_COMPILE_CACHE_PORTABLE
  );
}

function claimFill(fs, task, text) {
  const before = fs.statSync(task, { throwIfNoEntry: false });
  if (before) {
    if (Date.now() - before.mtimeMs < FILL_AGAIN_AFTER_MS) {
      return false;
    }
    fs.rmSync(task, { force: true });
  }
  fs.mkdirSync(require('node:path').dirname(task), { recursive: true });
  try {
    fs.writeFileSync(task, text, { flag: 'wx', mode: 0o600 });
    return true;
  } catch (err) {
    if (err && err.code === 'EEXIST') {
      return false;
    }
    throw err;
  }
}

function startCompileCacheFiller(fs, path, npmDir, store) {
  const { installer, file: cached } = cachedInstaller(npmDir);
  if (!path.isAbsolute(cached)) {
    return;
  }
  const task = path.join(store, 'v2', 'compile-cache', `${compileCacheEntry(cached)}.json`);
  const own = ['lib', 'node_modules'].map((name) => path.join(npmDir, name) + path.sep);
  const loaded = Object.keys(require.cache).filter(
    (file) => file.endsWith('.js') && own.some((folder) => file.startsWith(folder)),
  );
  const modules = [...new Set([...loaded, installer])];
  if (installerIsInCompileCache(npmDir) || !npmTurnsOnCompileCache(npmDir)) {
    return;
  }
  if (!claimFill(fs, task, JSON.stringify({ modules, cached }))) {
    return;
  }
  const { spawn } = require('node:child_process');
  const options = (process.env.NODE_OPTIONS || '').split(/\s+/);
  const env = { ...process.env, NODE_OPTIONS: onlyV8Options(options).join(' ') };
  const args = [...onlyV8Options(process.execArgv), '-e', COMPILE_CACHE_FILLER, task];
  const filler = spawn(process.execPath, args, {
    cwd: store,
    detached: true,
    stdio: 'ignore',
    env,
    windowsHide: true,
  });
  filler.on('error', () => {});
  filler.unref();
  debugLog(`filling npm's compile cache with ${modules.length} modules after this install`);
}

function fillNpmCompileCacheAfterwards(fs, path, npmDir) {
  const store = storeRootOf(path);
  if (!store || !compileCacheIsNpms()) {
    return;
  }
  process.once('exit', () => {
    try {
      startCompileCacheFiller(fs, path, npmDir, store);
    } catch (err) {
      debugLog(`npm's compile cache not filled: ${err && err.message}`);
    }
  });
}
