const { performance } = require('node:perf_hooks');
const out = process.env.PARTS_OUT;
if (out && /npm-cli\.js$|npm$/.test(process.argv[1] || '')) {
  let load = 0, depth = 0, loads = 0;
  const Module = require('node:module'); const realLoad = Module._load;
  Module._load = function (request, parent, isMain) {
    if (isMain || depth > 0) { if (!isMain) loads++; return realLoad.apply(this, arguments); }
    depth++; loads++; const t = performance.now();
    try { return realLoad.apply(this, arguments); } finally { depth--; load += performance.now() - t; }
  };
  const marks = [];
  const mark = (name) => marks.push([name, performance.now(), load, loads]);
  mark('probe');
  globalThis.__partsMark = mark;
  const cp = require('node:child_process');
  let n = 0;
  for (const kind of ['spawnSync', 'execFileSync']) {
    const real = cp[kind];
    cp[kind] = function (...a) { const id = ++n; mark(`sync${id}:start`); try { return real.apply(this, a); } finally { mark(`sync${id}:end`); } };
  }
  const real = cp.spawn;
  cp.spawn = function (...a) { const id = ++n; mark(`spawn${id}:start`); const c = real.apply(this, a); mark(`spawn${id}:back`); c.on('close', () => mark(`spawn${id}:close`)); return c; };
  process.on('time', (status, name) => mark(`${status} ${name}`));
  process.on('exit', () => {
    mark('exit');
    const cpu = process.cpuUsage();
    require('node:fs').writeFileSync(out, JSON.stringify({ origin: performance.timeOrigin, marks, cpu }));
  });
}
