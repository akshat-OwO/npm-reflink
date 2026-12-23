import fs from 'node:fs'; import path from 'node:path'; import { spawnSync } from 'node:child_process';
const [W, rounds, ...versions] = process.argv.slice(2); const SRC = path.resolve('scripts/seed-check/timing');
const RUN = { stdio: ['ignore', 'pipe', 'pipe'] };
const med = (a) => [...a].sort((x, y) => x - y)[Math.floor(a.length / 2)];
for (const v of versions) {
  const sides = ['npm', 'v060', 'main', 'fix'].map((label) => {
    const root = `${W}/t-${v}-${label}`; fs.mkdirSync(`${root}/home`, { recursive: true }); fs.mkdirSync(`${root}/p`);
    for (const f of ['package.json', 'package-lock.json']) fs.copyFileSync(`${SRC}/${f}`, `${root}/p/${f}`);
    fs.copyFileSync(`${SRC}/npmrc`, `${root}/p/.npmrc`);
    const env = { PATH: `${W}/npm-${v}/node_modules/.bin:${path.dirname(process.execPath)}:/usr/bin:/bin`, HOME: `${root}/home`, LANG: 'C.UTF-8', npm_config_cache: `${root}/cache`, npm_config_update_notifier: 'false', NPM_REFLINK_DIR: `${root}/store`, NPM_REFLINK_UNTESTED_NPM: '1' };
    if (label !== 'npm') env.NODE_OPTIONS = `--require ${spawnSync(`${W}/bin/${label}`, ['hook', 'path'], { ...RUN, env }).stdout.toString().trim()}`;
    return { label, root, env, ms: { nothing: [], add: [] } };
  });
  const go = (s, cmd, debug) => { const t = process.hrtime.bigint(); const r = spawnSync('npm', [cmd, '--ignore-scripts', '--no-audit', '--no-fund'], { ...RUN, cwd: `${s.root}/p`, env: { ...s.env, ...(debug && { NPM_REFLINK_DEBUG: '1' }) } }); const ms = Number(process.hrtime.bigint() - t) / 1e6;
    if (r.status !== 0) throw new Error(`${s.label} ${cmd}: ${r.stderr.toString().slice(-800)}`);
    if (debug) console.log(v, s.label, cmd, /fast-path status=\w+/.exec(r.stderr.toString())?.[0]); return ms; };
  for (const s of sides) { go(s, 'ci'); go(s, 'ci', 1); go(s, 'install', 1); go(s, 'install', 1); s.pkg = fs.readFileSync(`${s.root}/p/package.json`); s.lock = fs.readFileSync(`${s.root}/p/package-lock.json`); }
  for (let i = 0; i < +rounds; i++) for (const s of sides.map((_, k) => sides[(k + i) % sides.length])) {
    s.ms.nothing.push(go(s, 'install'));
    if (i % 3 === 0) { const p = JSON.parse(s.pkg); p.dependencies = { ...p.dependencies, dayjs: '1.11.13' }; fs.writeFileSync(`${s.root}/p/package.json`, JSON.stringify(p, null, 2) + '\n'); s.ms.add.push(go(s, 'install'));
      fs.writeFileSync(`${s.root}/p/package.json`, s.pkg); fs.writeFileSync(`${s.root}/p/package-lock.json`, s.lock); go(s, 'install'); go(s, 'install'); }
  }
  for (const row of ['nothing', 'add']) for (const s of sides) { const a = [...s.ms[row]].sort((x, y) => x - y); console.log(`TIME npm ${v} ${row} ${s.label}: min ${a[0].toFixed(0)} median ${med(a).toFixed(0)} p75 ${a[Math.floor(a.length * .75)].toFixed(0)} ms (${a.length} rounds)`); }
}
