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
//
// `require` it for `compareTrees(<vanilla text>, <hook text>)`, which returns the same differences
// with the path each one is about.

const fs = require('node:fs');

function parse(text) {
  const entries = new Map();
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

function compareTrees(expectedText, actualText) {
  const expected = parse(expectedText);
  const actual = parse(actualText);
  const paths = [...new Set([...expected.keys(), ...actual.keys()])].sort();
  const differences = [];
  let hardlinkReadonly = 0;

  for (const p of paths) {
    const a = expected.get(p);
    const b = actual.get(p);
    if (!a || !b || a.type !== b.type) {
      const lines = [];
      if (a) lines.push(`- ${a.line}`);
      if (b) lines.push(`+ ${b.line}`);
      differences.push({ path: p, lines });
      continue;
    }
    if (a.type === 'l') {
      if (a.target !== b.target) {
        differences.push({ path: p, lines: [`~ ${p}: symlink target ${a.target} -> ${b.target}`] });
      }
      continue;
    }
    if (a.type === 'f' && (a.size !== b.size || a.hash !== b.hash)) {
      const line = `~ ${p}: contents differ (${a.size} ${a.hash} -> ${b.size} ${b.hash})`;
      differences.push({ path: p, lines: [line] });
    }
    if (a.mode !== b.mode) {
      const am = Number.parseInt(a.mode, 8);
      const bm = Number.parseInt(b.mode, 8);
      if (a.type === 'f' && b.links > 1 && bm === (am & ~0o222)) {
        hardlinkReadonly += 1;
      } else {
        differences.push({ path: p, lines: [`~ ${p}: mode ${a.mode} -> ${b.mode}`] });
      }
    }
  }
  return { entries: paths.length, differences, hardlinkReadonly };
}

function main() {
  const [expectedFile, actualFile] = process.argv.slice(2);
  if (!expectedFile || !actualFile) {
    process.stderr.write('usage: compare-trees.cjs <vanilla.tree> <hook.tree>\n');
    process.exit(2);
  }
  const { entries, differences, hardlinkReadonly } = compareTrees(
    fs.readFileSync(expectedFile, 'utf8'),
    fs.readFileSync(actualFile, 'utf8'),
  );
  const out = differences.flatMap((d) => d.lines);
  out.push(
    `summary: entries=${entries} differences=${differences.length} hardlink-readonly=${hardlinkReadonly}`,
  );
  process.stdout.write(`${out.join('\n')}\n`);
  process.exit(differences.length === 0 ? 0 : 1);
}

module.exports = { compareTrees };

if (require.main === module) {
  main();
}
