#!/usr/bin/env node
'use strict';

// Compares two tree-manifest.cjs outputs: the vanilla npm tree (expected) and the hooked tree
// (actual). Paths, entry types, directory modes, file sizes, content hashes, and symlink
// targets must match exactly. File modes must match exactly with one exception:
//
//   On the hardlink backend (for example ext4), Materialization hardlinks files from the
//   read-only Package Store, so a hardlinked file (links > 1) keeps the Store Entry's mode,
//   which is npm's mode with the write bits cleared (0644 -> 0444, 0755 -> 0555). That exact
//   difference is counted and reported as `hardlink-readonly`, not as a failure.
//
// Prints one line per difference (`- <expected>` / `+ <actual>` / `~ <path>: <detail>`) and a
// final `summary:` line. Exits 0 when the trees match, 1 when they differ, 2 on bad input.
//
// Usage: node scripts/e2e/compare-trees.cjs <vanilla.tree> <hook.tree>

const fs = require('node:fs');

function parse(file) {
  const entries = new Map();
  const text = fs.readFileSync(file, 'utf8');
  for (const line of text.split('\n')) {
    if (line === '') continue;
    const type = line[0];
    const rest = line.slice(2);
    let entry;
    if (type === 'l') {
      const idx = rest.lastIndexOf(' -> ');
      entry = { type, path: rest.slice(0, idx), target: rest.slice(idx + 4) };
    } else if (type === 'f') {
      const parts = rest.split(' ');
      const links = Number.parseInt(parts.pop().replace('links=', ''), 10);
      const hash = parts.pop();
      const size = parts.pop();
      const mode = parts.pop();
      entry = { type, path: parts.join(' '), mode, size, hash, links };
    } else {
      const parts = rest.split(' ');
      const mode = parts.pop();
      entry = { type, path: parts.join(' '), mode };
    }
    entry.line = line;
    entries.set(entry.path, entry);
  }
  return entries;
}

function main() {
  const [expectedFile, actualFile] = process.argv.slice(2);
  if (!expectedFile || !actualFile) {
    process.stderr.write('usage: compare-trees.cjs <vanilla.tree> <hook.tree>\n');
    process.exit(2);
  }
  const expected = parse(expectedFile);
  const actual = parse(actualFile);
  const paths = [...new Set([...expected.keys(), ...actual.keys()])].sort();
  const out = [];
  let differences = 0;
  let hardlinkReadonly = 0;

  for (const p of paths) {
    const a = expected.get(p);
    const b = actual.get(p);
    if (!a || !b || a.type !== b.type) {
      if (a) out.push(`- ${a.line}`);
      if (b) out.push(`+ ${b.line}`);
      differences += 1;
      continue;
    }
    if (a.type === 'l') {
      if (a.target !== b.target) {
        out.push(`~ ${p}: symlink target ${a.target} -> ${b.target}`);
        differences += 1;
      }
      continue;
    }
    if (a.type === 'f' && (a.size !== b.size || a.hash !== b.hash)) {
      out.push(`~ ${p}: contents differ (${a.size} ${a.hash} -> ${b.size} ${b.hash})`);
      differences += 1;
    }
    if (a.mode !== b.mode) {
      const am = Number.parseInt(a.mode, 8);
      const bm = Number.parseInt(b.mode, 8);
      if (a.type === 'f' && b.links > 1 && bm === (am & ~0o222)) {
        hardlinkReadonly += 1;
      } else {
        out.push(`~ ${p}: mode ${a.mode} -> ${b.mode}`);
        differences += 1;
      }
    }
  }

  out.push(
    `summary: entries=${paths.length} differences=${differences} hardlink-readonly=${hardlinkReadonly}`,
  );
  process.stdout.write(`${out.join('\n')}\n`);
  process.exit(differences === 0 ? 0 : 1);
}

main();
