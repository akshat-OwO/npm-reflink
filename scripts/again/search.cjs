'use strict';
(() => {
  const fs = require('node:fs');
  let entry;
  try { entry = fs.realpathSync(process.argv[1] || ''); } catch { return; }
  if (!entry.endsWith('/npm/bin/npm-cli.js')) return;
  const Module = require('node:module');
  const search = Module._findPath;
  if (typeof search !== 'function') return;
  const root = entry.slice(0, -'/bin/npm-cli.js'.length);
  const inside = `${root}/`;
  const folders = new Map();
  const list = (dir) => {
    let entries = folders.get(dir);
    if (entries !== undefined) return entries;
    entries = null;
    if (dir === root || kind(dir) === 2) {
      try { entries = new Map(); for (const e of fs.readdirSync(dir, { withFileTypes: true })) entries.set(e.name, e.isFile() ? 1 : e.isDirectory() ? 2 : 3); } catch { entries = null; }
    }
    folders.set(dir, entries);
    return entries;
  };
  function kind(file) {
    const cut = file.lastIndexOf('/');
    const entries = list(file.slice(0, cut));
    return entries === null ? 0 : entries.get(file.slice(cut + 1)) || 0;
  }
  const found = new Map();
  let usual;
  const EXTENSIONS = ['.js', '.json', '.node'];
  let hits = 0, all = 0;
  const near = (request, dir) => {
    let at = dir, rest = request;
    for (;;) {
      if (rest.startsWith('./')) rest = rest.slice(2);
      else if (rest.startsWith('../')) { rest = rest.slice(3); at = at.slice(0, at.lastIndexOf('/')); }
      else break;
    }
    if (!rest || rest.endsWith('/') || rest.endsWith('.') || rest.includes('./') || rest.includes('//') || !at.startsWith(root) || (at.length > root.length && at[root.length] !== '/')) return null;
    const base = `${at}/${rest}`;
    const own = kind(base);
    if (own === 1) return base;
    if (own === 3) return null;
    if (list(base.slice(0, base.lastIndexOf('/'))) === null) return null;
    for (const ext of EXTENSIONS) { const k = kind(base + ext); if (k === 1) return base + ext; if (k !== 0) return null; }
    return null;
  };
  const far = (self, request, paths, isMain, conditions) => {
    const slash = request.indexOf('/', request[0] === '@' ? request.indexOf('/') + 1 : 0);
    const name = slash === -1 ? request : request.slice(0, slash);
    for (const dir of paths) {
      if (!dir.startsWith(inside)) return null;
      if (kind(dir) === 0) { if (list(dir.slice(0, dir.lastIndexOf('/'))) === null) return null; continue; }
      const key = `${dir}\0${request}`;
      const known = found.get(key);
      if (known !== undefined) return known;
      const entries = list(dir);
      if (entries === null) return null;
      let has;
      if (name[0] === '@') { const scope = name.slice(0, name.indexOf('/')); has = entries.has(scope) && (list(`${dir}/${scope}`) === null || kind(`${dir}/${name}`) !== 0 || EXTENSIONS.some((e) => kind(`${dir}/${name}${e}`) !== 0)); }
      else has = entries.has(name) || EXTENSIONS.some((e) => entries.has(name + e));
      if (!has) continue;
      const file = search.call(self, request, [dir], isMain, conditions);
      if (!file) return null;
      found.set(key, file);
      return file;
    }
    return null;
  };
  Module._findPath = function (request, paths, isMain, conditions) {
    all++;
    if (!isMain && paths && paths.length > 0 && request && Object.keys(Module._extensions).length === 3) {
      if (usual === undefined) usual = conditions;
      if (conditions === usual) {
        const file = request[0] === '.' ? (paths.length === 1 ? near(request, paths[0]) : null) : request[0] === '/' ? null : far(this, request, paths, isMain, conditions);
        if (file) { hits++; if (process.env.SEARCH_CHECK) { const real = search.apply(this, arguments); if (real !== file) console.error(`WRONG ${request} from ${paths[0]}: ${file} not ${real}`); } return file; }
      }
    }
    if (process.env.SEARCH_CHECK) console.error(`node searches ${request} from ${paths && paths[0]}`);
    return search.apply(this, arguments);
  };
  if (process.env.PACK_DEBUG) process.once('exit', () => console.error(`search: ${hits} of ${all}, ${folders.size} folders listed`));
})();
