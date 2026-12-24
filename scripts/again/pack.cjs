'use strict';
(() => {
  const PACK = process.env.PACK;
  const fs = require('node:fs');
  let entry;
  try { entry = fs.realpathSync(process.argv[1] || ''); } catch { return; }
  if (!PACK || !entry.endsWith('/npm/bin/npm-cli.js')) return;
  const Module = require('node:module');
  const vm = require('node:vm');
  const root = entry.slice(0, -'bin/npm-cli.js'.length);
  const HEAD = '(function (exports, require, module, __filename, __dirname) { ';
  const TAIL = '\n})';
  let index = null, blob = null, base = 0;
  try {
    blob = fs.readFileSync(PACK);
    const n = blob.readUInt32LE(0);
    index = JSON.parse(blob.latin1Slice(4, 4 + n));
    base = 4 + n;
    if (index.v !== process.version || index.root !== root) index = null;
  } catch { index = null; }
  const files = index ? index.files : {};
  const extra = process.env.PACK_RESOLVE !== '0';
  if (index && extra) {
    const pc = Module._pathCache;
    const { paths, keys } = index;
    for (let i = 0; i < keys.length; i += 3) pc[`${keys[i]}\0${paths[keys[i + 1]]}`] = root + keys[i + 2];
  }
  const loaded = [];
  let missed = 0;
  const main = () => process.mainModule;
  const js = Module._extensions['.js'];
  Module._extensions['.js'] = function (mod, filename) {
    if (!filename.startsWith(root)) return js(mod, filename);
    const rel = filename.slice(root.length);
    const e = files[rel];
    let source, cachedData;
    let st = null;
    if (e) {
      st = fs.statSync(filename);
      if (st.mtimeMs === e[0] && st.size === e[1]) {
        source = e[6] ? blob.latin1Slice(base + e[2], base + e[2] + e[3]) : blob.utf8Slice(base + e[2], base + e[2] + e[3]);
        cachedData = blob.subarray(base + e[4], base + e[4] + e[5]);
      }
    }
    if (source === undefined) {
      missed++;
      if (index === null) {
        st = fs.statSync(filename);
        source = fs.readFileSync(filename, 'utf8');
        const scope = Module.findPackageJSON ? null : null;
      } else return js(mod, filename);
    }
    let script;
    try {
      script = new vm.Script(HEAD + source + TAIL, { filename, cachedData, columnOffset: -HEAD.length, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER });
    } catch (err) { return js(mod, filename); }
    if (index === null) loaded.push([rel, st, source, script]);
    const req = function require(id) { return mod.require(id); };
    req.resolve = (request, options) => Module._resolveFilename(request, mod, false, options);
    req.resolve.paths = (request) => Module._resolveLookupPaths(request, mod);
    req.main = main();
    req.extensions = Module._extensions;
    req.cache = Module._cache;
    script.runInThisContext().call(mod.exports, mod.exports, req, mod, filename, filename.slice(0, filename.lastIndexOf('/')));
  };
  if (index === null) process.once('exit', () => {
    const t = performance.now();
    const out = { v: process.version, root, files: {}, paths: [], keys: [] };
    const parts = []; let at = 0;
    for (const [rel, st, source, script] of loaded) {
      const ascii = /^[\x00-\x7f]*$/.test(source);
      const s = Buffer.from(source, ascii ? 'latin1' : 'utf8'), c = script.createCachedData();
      out.files[rel] = [st.mtimeMs, st.size, at, s.length, at + s.length, c.length, ascii ? 1 : 0];
      parts.push(s, c); at += s.length + c.length;
    }
    const seen = new Map();
    for (const [key, file] of Object.entries(Module._pathCache)) {
      if (!file.startsWith(root)) continue;
      const cut = key.indexOf('\0'); const p = key.slice(cut + 1);
      if (!seen.has(p)) { seen.set(p, out.paths.length); out.paths.push(p); }
      out.keys.push(key.slice(0, cut), seen.get(p), file.slice(root.length));
    }
    const head = Buffer.from(JSON.stringify(out), 'latin1'); const n = Buffer.alloc(4); n.writeUInt32LE(head.length);
    fs.writeFileSync(PACK, Buffer.concat([n, head, ...parts]));
    if (process.env.PACK_DEBUG) console.error(`pack: ${loaded.length} files, ${at} bytes, index ${head.length}, ${out.keys.length / 3} resolutions, ${(performance.now() - t).toFixed(1)} ms`);
  });
  if (process.env.PACK_DEBUG && index) process.once('exit', () => console.error(`pack: missed ${missed}`));
})();
