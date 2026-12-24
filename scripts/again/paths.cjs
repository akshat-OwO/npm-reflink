'use strict';
(() => {
  const PACK = process.env.PACK;
  const fs = require('node:fs');
  let entry;
  try { entry = fs.realpathSync(process.argv[1] || ''); } catch { return; }
  if (!PACK || !entry.endsWith('/npm/bin/npm-cli.js')) return;
  const Module = require('node:module');
  const search = Module._findPath;
  if (typeof search !== 'function') return;
  const root = entry.slice(0, -'bin/npm-cli.js'.length);
  const none = { throwIfNoEntry: false };
  const seenAt = (rel) => { const s = fs.statSync(root + rel, none); return s ? s.ctimeMs : 0; };
  const started = performance.now();
  let index = null;
  try {
    index = JSON.parse(fs.readFileSync(PACK, 'latin1'));
    if (index.node !== process.version || index.root !== root) index = null;
    else {
      const { places, times } = index;
      for (let i = 0; i < places.length; i++) if (seenAt(places[i]) !== times[i]) { index = null; break; }
    }
  } catch { index = null; }
  if (index) {
    const { found } = index;
    let hits = 0;
    Module._findPath = function (request, paths, isMain) {
      const first = paths && paths[0];
      if (!isMain && first && first.startsWith(root)) {
        const here = found[first.slice(root.length)];
        const file = here && here[request];
        if (file) { hits++; return root + file; }
      }
      return search.apply(this, arguments);
    };
    if (process.env.PACK_DEBUG) { const ms = performance.now() - started; process.once('exit', () => console.error(`paths: ${index.places.length} places checked, ${ms.toFixed(2)} ms, ${hits} searches saved`)); }
    return;
  }
  const seen = [];
  Module._findPath = function (request, paths, isMain) {
    const file = search.apply(this, arguments);
    if (!isMain && file && paths && paths[0] && paths[0].startsWith(root) && file.startsWith(root)) seen.push(request, paths, file);
    return file;
  };
  process.once('exit', () => {
    const t = performance.now();
    const found = Object.create(null), places = new Set(['', 'package.json']);
    const known = new Map(), placed = new Set();
    const exists = (p) => { let e = known.get(p); if (e === undefined) { const up = p.slice(0, p.lastIndexOf('/')); e = (!up.startsWith(root) || exists(up)) && fs.statSync(p, none) !== undefined; known.set(p, e); } return e; };
    const place = (p) => { if (placed.has(p)) return; placed.add(p); while (p.startsWith(root) && !exists(p)) p = p.slice(0, p.lastIndexOf('/')); if (p.startsWith(root)) places.add(p.slice(root.length)); };
    const up = (p) => p.slice(0, p.lastIndexOf('/'));
    for (let i = 0; i < seen.length; i += 3) {
      const request = seen[i], paths = seen[i + 1], file = seen[i + 2];
      const bare = !/^[./]/.test(request);
      const at = paths.findIndex((dir) => file.startsWith(`${dir}/`));
      if (bare && (at === -1 || paths.slice(0, at + 1).some((dir) => !dir.startsWith(root)))) continue;
      if (!bare && paths.length > 1) continue;
      const rel = paths[0].slice(root.length);
      (found[rel] ??= Object.create(null))[request] = file.slice(root.length);
      place(up(file));
      if (bare) {
        const name = request.split('/').slice(0, request[0] === '@' ? 2 : 1).join('/');
        for (const dir of paths.slice(0, at + 1)) { const p = `${dir}/${name}`; place(up(p)); if (exists(p)) { place(p); place(`${p}/package.json`); } }
      } else {
        const p = require('node:path').resolve(paths[0], request);
        place(up(p));
        if (exists(p) && fs.statSync(p).isDirectory()) { place(p); place(`${p}/package.json`); }
      }
    }
    const list = [...places];
    const text = JSON.stringify({ node: process.version, root, places: list, times: list.map(seenAt), found });
    fs.writeFileSync(PACK, text);
    if (process.env.PACK_DEBUG) console.error(`paths: ${text.length} bytes, ${seen.length / 3} searches, ${list.length} places, written in ${(performance.now() - t).toFixed(1)} ms`);
  });
})();
