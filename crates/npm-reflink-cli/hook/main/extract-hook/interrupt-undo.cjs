const INTERRUPT_CLEANER = [
  'setTimeout(() => {',
  "const fs = require('fs');",
  "const path = require('path');",
  'const [trash, pid, ...dirs] = process.argv.slice(1);',
  'fs.rmSync(trash, { recursive: true, force: true });',
  'try { fs.rmdirSync(path.dirname(trash)); } catch {}',
  'for (const dir of dirs) {',
  'let names = [];',
  'try { names = fs.readdirSync(dir); } catch {}',
  'for (const name of names) {',
  "if (name.startsWith('.npm-reflink-x-' + pid + '-')) {",
  'fs.rmSync(path.join(dir, name), { recursive: true, force: true });',
  '}',
  '}',
  '}',
  '}, 500);',
].join('\n');

function undoInterruptedReify(fs, path, arb, moves, worker) {
  const root = typeof arb.path === 'string' ? path.resolve(arb.path) : null;
  const diff = arb.diff;
  if (!root || !diff || !Array.isArray(diff.children)) {
    return null;
  }
  const inTree = (p) => {
    const rel = typeof p === 'string' ? path.relative(root, p) : '';
    return (
      rel !== '' &&
      !rel.startsWith('..') &&
      !path.isAbsolute(rel) &&
      rel.split(path.sep).includes('node_modules')
    );
  };
  const exists = (p) => {
    try {
      fs.lstatSync(p);
      return true;
    } catch {
      return false;
    }
  };
  const trash = path.join(root, 'node_modules', `.npm-reflink-interrupted-${process.pid}`);
  let parked = 0;
  const park = (p) => {
    if (!inTree(p) || !exists(p)) {
      return;
    }
    try {
      fs.mkdirSync(trash, { recursive: true });
      fs.renameSync(p, path.join(trash, String(parked)));
      parked += 1;
    } catch {
      fs.rmSync(p, { recursive: true, force: true });
    }
  };
  const added = [];
  const walk = (d) => {
    for (const child of d.children || []) {
      if ((child.action === 'ADD' || child.action === 'CHANGE') && child.ideal) {
        added.push(child.ideal.path);
      } else {
        walk(child);
      }
    }
  };
  walk(diff);
  for (const p of added) {
    park(p);
    for (let dir = path.dirname(p); inTree(dir); dir = path.dirname(dir)) {
      try {
        fs.rmdirSync(dir);
      } catch {
        break;
      }
    }
  }
  let restored = true;
  for (const [from, to] of [...moves].reverse()) {
    if (!inTree(from) || !inTree(to) || !exists(to)) {
      continue;
    }
    try {
      fs.rmdirSync(from);
    } catch {
      park(from);
    }
    try {
      fs.renameSync(to, from);
    } catch (err) {
      restored = false;
      debugLog(`interrupt: cannot restore ${from}: ${err && err.message}`);
    }
  }
  const stagingDirs = worker ? worker.stagingDirs.filter(inTree) : [];
  if (parked > 0 || stagingDirs.length > 0) {
    const env = { ...process.env };
    delete env.NODE_OPTIONS;
    try {
      const { spawn } = require('node:child_process');
      spawn(
        process.execPath,
        ['-e', INTERRUPT_CLEANER, trash, String(worker ? worker.pid : 0), ...stagingDirs],
        { detached: true, stdio: 'ignore', env, windowsHide: true },
      ).unref();
    } catch {
      fs.rmSync(trash, { recursive: true, force: true });
    }
  }
  return restored;
}
