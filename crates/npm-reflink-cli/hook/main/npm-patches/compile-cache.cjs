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

function installerIsInCompileCache(npmDir) {
  const fs = require('node:fs');
  const path = require('node:path');
  const cache = path.join(require('node:os').tmpdir(), 'node-compile-cache');
  if (!fs.existsSync(cache)) {
    return false;
  }
  const thisNode = `${process.version}-${process.arch}-`;
  const thisUser = process.getuid ? `-${process.getuid()}` : '';
  const folders = fs
    .readdirSync(cache)
    .filter((folder) => folder.startsWith(thisNode) && folder.endsWith(thisUser));
  if (folders.length === 0) {
    return false;
  }
  const installer = fs.realpathSync.native(
    path.join(npmDir, 'node_modules', '@npmcli', 'arborist', 'lib', 'index.js')
  );
  const entry = compileCacheEntry(installer);
  return folders.some((folder) => {
    const cached = fs.statSync(path.join(cache, folder, entry), { throwIfNoEntry: false });
    return cached !== undefined && cached.mtimeMs >= fs.statSync(installer).ctimeMs;
  });
}

function turnOnNpmCompileCache(npmDir, isWorthIt) {
  if (npmCompileCacheOn) {
    return;
  }
  try {
    const { enableCompileCache } = require('node:module');
    if (typeof enableCompileCache !== 'function' || !isWorthIt()) {
      return;
    }
    const cli = require('node:path').join(npmDir, 'lib', 'cli.js');
    if (turnsOnCompileCache(require('node:fs').readFileSync(cli, 'utf8'))) {
      enableCompileCache();
    }
    npmCompileCacheOn = true;
  } catch (err) {
    debugLog(`npm's compile cache not turned on: ${err && err.message}`);
  }
}

function readNpmCompileCache(npmDir) {
  turnOnNpmCompileCache(npmDir, () => installerIsInCompileCache(npmDir));
}

function fillNpmCompileCache(npmDir) {
  const createsFilesSlowly = process.platform === 'darwin';
  turnOnNpmCompileCache(npmDir, () => !createsFilesSlowly || installerIsInCompileCache(npmDir));
}
