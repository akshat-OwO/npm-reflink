#!/usr/bin/env node
'use strict';

// Removes one registry package from both the Package Store and npm's cache, so the next hooked
// `npm ci` has a partial cache: the package is in neither place, and every other one still is.
// Picks the first lockfile entry (by location) with a SHA-512 `integrity`, an HTTP(S)
// `resolved`, and a Store Entry, removes that entry and the `_cacache` content with its digest,
// and the `_cacache` index bucket for its `resolved` URL. Prints the evicted location.
//
// Usage: node scripts/e2e/evict-package.cjs <package-lock.json> <store-dir> <npm-cache-dir>

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const [lockPath, storeDir, cacheDir] = process.argv.slice(2);
if (!lockPath || !storeDir || !cacheDir) {
  console.error('usage: evict-package.cjs <package-lock.json> <store-dir> <npm-cache-dir>');
  process.exit(2);
}

// Store Entries can be read-only. Unlinking needs write permission on the directories only; file
// modes stay untouched because a project tree can hardlink the same inodes.
function removeTree(target) {
  if (!fs.existsSync(target)) {
    return;
  }
  const makeDirsWritable = (p) => {
    const st = fs.lstatSync(p);
    if (!st.isDirectory()) {
      return;
    }
    fs.chmodSync(p, (st.mode & 0o7777) | 0o700);
    for (const name of fs.readdirSync(p)) {
      makeDirsWritable(path.join(p, name));
    }
  };
  makeDirsWritable(target);
  fs.rmSync(target, { recursive: true, force: true });
}

const lock = JSON.parse(fs.readFileSync(lockPath, 'utf8'));
const entries = Object.entries(lock.packages || {})
  .filter(
    ([loc, e]) =>
      loc &&
      typeof e.integrity === 'string' &&
      e.integrity.startsWith('sha512-') &&
      /^https?:\/\//.test(e.resolved || ''),
  )
  .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));

for (const [loc, entry] of entries) {
  const hex = Buffer.from(entry.integrity.slice('sha512-'.length), 'base64').toString('hex');
  const storeEntries = ['packages', 'writable-packages'].map((dir) =>
    path.join(storeDir, 'v2', dir, hex.slice(0, 2), hex.slice(2)),
  );
  if (!storeEntries.some((p) => fs.existsSync(p))) {
    continue;
  }
  for (const p of storeEntries) {
    removeTree(p);
  }
  const cacache = path.join(cacheDir, '_cacache');
  fs.rmSync(path.join(cacache, 'content-v2', 'sha512', hex.slice(0, 2), hex.slice(2, 4), hex.slice(4)), {
    force: true,
  });
  const key = crypto
    .createHash('sha256')
    .update(`make-fetch-happen:request-cache:${entry.resolved}`)
    .digest('hex');
  fs.rmSync(path.join(cacache, 'index-v5', key.slice(0, 2), key.slice(2, 4), key.slice(4)), {
    force: true,
  });
  console.log(loc);
  process.exit(0);
}
console.error(`no lockfile entry of ${lockPath} has a Store Entry in ${storeDir}`);
process.exit(1);
