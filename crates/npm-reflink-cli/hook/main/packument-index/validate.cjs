function sha512HexOf(sri) {
  if (typeof sri !== 'string' || !sri.startsWith('sha512-')) {
    return null;
  }
  try {
    const buf = Buffer.from(sri.slice(7), 'base64');
    if (buf.length !== 64) {
      return null;
    }
    return buf.toString('hex');
  } catch {
    return null;
  }
}

function isValidSliceRef(ref, bodySize) {
  return (
    Array.isArray(ref) &&
    ref.length === 3 &&
    Number.isInteger(ref[0]) &&
    Number.isInteger(ref[1]) &&
    ref[0] >= 0 &&
    ref[1] > 0 &&
    ref[0] + ref[1] <= bodySize &&
    typeof ref[2] === 'string'
  );
}

function isValidVersionTuple(entry, bodySize, enginesLen) {
  if (!Array.isArray(entry) || entry.length < 4 || entry.length > 7) {
    return false;
  }
  if (typeof entry[0] !== 'string') {
    return false;
  }
  if (
    !Number.isInteger(entry[1]) ||
    !Number.isInteger(entry[2]) ||
    entry[1] < 0 ||
    entry[2] <= 0 ||
    entry[1] + entry[2] > bodySize ||
    typeof entry[3] !== 'string'
  ) {
    return false;
  }
  if (entry.length >= 5 && entry[4] !== 0 && entry[4] !== 1) {
    return false;
  }
  if (
    entry.length >= 6 &&
    (!Number.isInteger(entry[5]) || entry[5] < -1 || entry[5] >= enginesLen)
  ) {
    return false;
  }
  if (entry.length >= 7 && (!Array.isArray(entry[6]) || entry[6].length > 1)) {
    return false;
  }
  return true;
}

function isValidOtherMap(other, bodySize) {
  if (other === undefined) {
    return true;
  }
  if (!other || typeof other !== 'object' || Array.isArray(other)) {
    return false;
  }
  for (const key of Object.keys(other)) {
    if (!isValidSliceRef(other[key], bodySize)) {
      return false;
    }
  }
  return true;
}

function isValidSubVersions(sub, bodySize, enginesLen) {
  if (sub === undefined) {
    return true;
  }
  if (!sub || typeof sub !== 'object' || Array.isArray(sub)) {
    return false;
  }
  if (!Array.isArray(sub.keys) || !sub.keys.every((k) => typeof k === 'string')) {
    return false;
  }
  if (sub.versions !== undefined) {
    if (!Array.isArray(sub.versions)) {
      return false;
    }
    for (const entry of sub.versions) {
      if (!isValidVersionTuple(entry, bodySize, enginesLen)) {
        return false;
      }
    }
  }
  if (!isValidOtherMap(sub.other, bodySize)) {
    return false;
  }
  return true;
}

function validatePackumentIndex(data, sha512, bodySize) {
  if (!data || typeof data !== 'object' || Array.isArray(data)) {
    return false;
  }
  if (data.v !== PACKUMENT_INDEX_VERSION) {
    return false;
  }
  if (data.integrity !== sha512) {
    return false;
  }
  if (!Number.isInteger(data.bodySize) || data.bodySize !== bodySize) {
    return false;
  }
  if (!Array.isArray(data.keys) || !data.keys.every((k) => typeof k === 'string')) {
    return false;
  }
  if (data.engines !== undefined && !Array.isArray(data.engines)) {
    return false;
  }
  const enginesLen = Array.isArray(data.engines) ? data.engines.length : 0;
  if (data.versions !== undefined) {
    if (!Array.isArray(data.versions)) {
      return false;
    }
    for (const entry of data.versions) {
      if (!isValidVersionTuple(entry, bodySize, enginesLen)) {
        return false;
      }
    }
  }
  if (!isValidOtherMap(data.other, bodySize)) {
    return false;
  }
  if (!isValidSubVersions(data.stagedVersions, bodySize, enginesLen)) {
    return false;
  }
  if (!isValidSubVersions(data.policyRestrictions, bodySize, enginesLen)) {
    return false;
  }
  return true;
}

async function readPackumentIndexFile(fs, indexPath) {
  let handle;
  try {
    handle = await fs.promises.open(indexPath, 'r');
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return { kind: 'missing' };
    }
    return { kind: 'corrupt' };
  }
  try {
    const [stat, raw] = await Promise.all([handle.stat(), handle.readFile('utf8')]);
    if (!stat.isFile()) {
      return { kind: 'corrupt' };
    }
    return { kind: 'ok', data: JSON.parse(raw), mtimeMs: stat.mtimeMs };
  } catch {
    return { kind: 'corrupt' };
  } finally {
    await handle.close().catch(() => {});
  }
}

function readSliceSync(fs, bodyPath, bodySize, start, len, expectedHash) {
  if (
    !Number.isInteger(start) ||
    !Number.isInteger(len) ||
    start < 0 ||
    len <= 0 ||
    start + len > bodySize ||
    typeof expectedHash !== 'string'
  ) {
    return { ok: false };
  }
  let fd;
  try {
    fd = fs.openSync(bodyPath, 'r');
    const buf = Buffer.allocUnsafe(len);
    let offset = 0;
    while (offset < len) {
      const n = fs.readSync(fd, buf, offset, len - offset, start + offset);
      if (n <= 0) {
        return { ok: false };
      }
      offset += n;
    }
    if (blake3Base64(buf) !== expectedHash) {
      return { ok: false };
    }
    return { ok: true, value: JSON.parse(buf.toString('utf8')) };
  } catch {
    return { ok: false };
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {
      }
    }
  }
}

function buildVersionMapLookup(entries) {
  const map = new Map();
  if (Array.isArray(entries)) {
    for (const entry of entries) {
      if (Array.isArray(entry) && typeof entry[0] === 'string') {
        map.set(entry[0], entry);
      }
    }
  }
  return map;
}
