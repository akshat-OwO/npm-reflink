#!/usr/bin/env node
'use strict';

// Prints a deterministic manifest of a project tree for parity checks: one line per entry,
// sorted by path, recording the type, permission bits, and either the size and SHA-256 of a
// file's contents or a symlink's target. Files also carry their hardlink count (`links=N`) so
// compare-trees.cjs can recognize files hardlinked from the Package Store. Timestamps and inode
// numbers are left out on purpose.
//
// Line formats:
//   d <path> <mode>
//   f <path> <mode> <size> <sha256> links=<n>
//   l <path> -> <target>
//
// Usage: node scripts/e2e/tree-manifest.cjs <dir>

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

function walk(root, rel, out) {
  const abs = rel === '' ? root : path.join(root, rel);
  for (const name of fs.readdirSync(abs)) {
    const childRel = rel === '' ? name : `${rel}/${name}`;
    const childAbs = path.join(root, childRel);
    const st = fs.lstatSync(childAbs);
    const mode = (st.mode & 0o7777).toString(8).padStart(4, '0');
    if (st.isSymbolicLink()) {
      out.push(`l ${childRel} -> ${fs.readlinkSync(childAbs)}`);
    } else if (st.isDirectory()) {
      out.push(`d ${childRel} ${mode}`);
      walk(root, childRel, out);
    } else if (st.isFile()) {
      const hash = crypto.createHash('sha256').update(fs.readFileSync(childAbs)).digest('hex');
      out.push(`f ${childRel} ${mode} ${st.size} ${hash} links=${st.nlink}`);
    } else {
      out.push(`? ${childRel} ${mode}`);
    }
  }
}

function main() {
  const root = process.argv[2];
  if (!root) {
    process.stderr.write('usage: tree-manifest.cjs <dir>\n');
    process.exit(2);
  }
  const out = [];
  walk(path.resolve(root), '', out);
  // Sort by path as a flat list so the order does not depend on directory iteration order.
  out.sort((a, b) => {
    const pa = a.slice(2);
    const pb = b.slice(2);
    return pa < pb ? -1 : pa > pb ? 1 : 0;
  });
  process.stdout.write(out.length ? `${out.join('\n')}\n` : '');
}

main();
