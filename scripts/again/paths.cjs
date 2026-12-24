'use strict';
(() => {
  const PACK = process.env.PACK;
  const fs = require('node:fs');
  let entry;
  try { entry = fs.realpathSync(process.argv[1] || ''); } catch { return; }
  if (!PACK || !entry.endsWith('/npm/bin/npm-cli.js')) return;
  const Module = require('node:module');
  const root = entry.slice(0, -'bin/npm-cli.js'.length);
  const st = fs.statSync(`${root}package.json`);
  const stamp = `${process.version} ${root} ${st.mtimeMs} ${st.ctimeMs} ${st.size}`;
  let index = null;
  try {
    index = JSON.parse(fs.readFileSync(PACK, 'latin1'));
    if (index.stamp !== stamp) index = null;
  } catch { index = null; }
  if (index) {
    const pc = Module._pathCache;
    const { paths, keys } = index;
    for (let i = 0; i < keys.length; i += 3) pc[`${keys[i]}\0${paths[keys[i + 1]]}`] = root + keys[i + 2];
    return;
  }
  process.once('exit', () => {
    const t = performance.now();
    const out = { stamp, paths: [], keys: [] };
    const seen = new Map();
    for (const [key, file] of Object.entries(Module._pathCache)) {
      if (!file.startsWith(root)) continue;
      const cut = key.indexOf('\0'); const p = key.slice(cut + 1);
      if (!seen.has(p)) { seen.set(p, out.paths.length); out.paths.push(p); }
      out.keys.push(key.slice(0, cut), seen.get(p), file.slice(root.length));
    }
    const text = JSON.stringify(out);
    fs.writeFileSync(PACK, text);
    if (process.env.PACK_DEBUG) console.error(`paths: ${text.length} bytes, ${out.keys.length / 3} resolutions, ${(performance.now() - t).toFixed(1)} ms`);
  });
})();
