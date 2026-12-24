let npmCompileCacheOn = false;

function turnsOnCompileCache(cliSource) {
  const code = stripJsComments(cliSource);
  return code !== null && /\benableCompileCache\(\s*\)/.test(code);
}

function crc32(bytes) {
  let crc = ~0;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) {
      crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
    }
  }
  return ~crc >>> 0;
}

function compileCacheEntry(file) {
  const commonJs = Buffer.from([0]);
  const key = crc32(Buffer.concat([commonJs, Buffer.from(file)]));
  return key.toString(16).padStart(8, '0');
}

function npmsCompileCache() {
  return require('node:path').join(require('node:os').tmpdir(), 'node-compile-cache');
}

function storeCompileCache(store) {
  return require('node:path').join(store, 'v2', 'compile-cache');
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

function cachedInstaller(npmDir, cache) {
  const fs = require('node:fs');
  const path = require('node:path');
  const installer = fs.realpathSync.native(
    path.join(npmDir, 'node_modules', '@npmcli', 'arborist', 'lib', 'index.js'),
  );
  const tag = require('node:v8').cachedDataVersionTag().toString(16).padStart(8, '0');
  const user = process.getuid ? `-${process.getuid()}` : '';
  const folder = `${process.version}-${process.arch}-${tag}${user}`;
  return { installer, file: path.join(cache, folder, compileCacheEntry(installer)) };
}

function installerIsInCompileCache(npmDir, cache) {
  const fs = require('node:fs');
  const { installer, file } = cachedInstaller(npmDir, cache);
  const cached = fs.statSync(file, { throwIfNoEntry: false });
  return cached !== undefined && cached.mtimeMs >= fs.statSync(installer).ctimeMs;
}

function filledCompileCache(npmDir, store) {
  const caches = [npmsCompileCache()];
  if (store && compileCacheIsNpms()) {
    caches.push(storeCompileCache(store));
  }
  return caches.find((cache) => installerIsInCompileCache(npmDir, cache));
}

function npmTurnsOnCompileCache(npmDir) {
  const cli = require('node:path').join(npmDir, 'lib', 'cli.js');
  return turnsOnCompileCache(require('node:fs').readFileSync(cli, 'utf8'));
}

function readNpmCompileCache(npmDir) {
  if (npmCompileCacheOn) {
    return true;
  }
  try {
    const { enableCompileCache } = require('node:module');
    if (typeof enableCompileCache !== 'function') {
      return false;
    }
    const cache = filledCompileCache(npmDir, storeRootOf(require('node:path')));
    if (!cache) {
      return false;
    }
    if (npmTurnsOnCompileCache(npmDir)) {
      enableCompileCache(cache === npmsCompileCache() ? undefined : cache);
    }
    npmCompileCacheOn = true;
  } catch (err) {
    debugLog(`npm's compile cache not turned on: ${err && err.message}`);
  }
  return npmCompileCacheOn;
}
