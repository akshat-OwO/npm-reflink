const STORE_PROBE_MISS_LIMIT = 64;
const STORE_PROBE_ENTRY_DIRS = ['writable-packages', 'packages'];

function realDirAt(fs, at) {
  try {
    const st = fs.lstatSync(at, { throwIfNoEntry: false });
    return Boolean(st && st.isDirectory());
  } catch {
    return false;
  }
}

function createStoreProbe(fs, path, storeRoot) {
  const dirs = [];
  const versionDir = storeRoot ? path.join(storeRoot, 'v2') : null;
  if (versionDir && realDirAt(fs, versionDir)) {
    for (const name of STORE_PROBE_ENTRY_DIRS) {
      const dir = path.join(versionDir, name);
      if (realDirAt(fs, dir)) {
        dirs.push(dir);
      }
    }
  }
  let misses = 0;
  return function storeHolds(integrity) {
    if (dirs.length === 0 || misses >= STORE_PROBE_MISS_LIMIT) {
      return false;
    }
    const hex = sha512HexOf(integrity);
    if (!hex) {
      return false;
    }
    for (const dir of dirs) {
      if (realDirAt(fs, path.join(dir, hex.slice(0, 2), hex.slice(2)))) {
        misses = 0;
        return true;
      }
    }
    misses += 1;
    return false;
  };
}
