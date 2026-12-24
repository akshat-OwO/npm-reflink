// Times harness projects: `npm ci` and a repeated `npm install`, warm, builds taking turns.
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { writeProject } from '../generated-parity/project.mjs';
import { Registry } from '../generated-parity/registry.mjs';

const [W, rounds, files, ...versions] = process.argv.slice(2);
const registry = await new Registry().start();
const run = (args, cwd, env) =>
  new Promise((resolve) => {
    const started = process.hrtime.bigint();
    const child = spawn('npm', args, { cwd, env, stdio: ['ignore', 'pipe', 'pipe'] });
    let err = '';
    child.stderr.on('data', (chunk) => (err += chunk));
    child.stdout.resume();
    child.on('close', (code) => resolve({ code, err, ms: Number(process.hrtime.bigint() - started) / 1e6 }));
  });
const flags = ['--ignore-scripts', '--no-audit', '--no-fund'];
for (const file of files.split(',')) for (const v of versions) {
  const testCase = JSON.parse(fs.readFileSync(file, 'utf8'));
  const name = path.basename(file, '.json');
  registry.serve(testCase);
  const base = `${W}/tc-${name}-${v}`;
  let lock;
  const sides = [];
  for (const label of ['npm', 'v060', 'main', 'fix']) {
    const root = `${base}-${label}`;
    fs.mkdirSync(`${root}/home`, { recursive: true });
    writeProject(`${root}/p`, testCase);
    fs.appendFileSync(`${root}/p/.npmrc`, `\nregistry=${registry.url}\n`);
    const env = { PATH: `${W}/npm-${v}/node_modules/.bin:${path.dirname(process.execPath)}:/usr/bin:/bin`, HOME: `${root}/home`, LANG: 'C.UTF-8', npm_config_cache: `${root}/cache`, npm_config_update_notifier: 'false', NPM_REFLINK_DIR: `${root}/store`, NPM_REFLINK_UNTESTED_NPM: '1' };
    if (label === 'npm') { await run(['install', ...flags], `${root}/p`, env); lock = fs.readFileSync(`${root}/p/package-lock.json`); }
    else {
      fs.writeFileSync(`${root}/p/package-lock.json`, lock);
      env.NODE_OPTIONS = `--require ${spawnSync(`${W}/bin/${label}`, ['hook', 'path'], { env }).stdout.toString().trim()}`;
    }
    sides.push({ label, cwd: `${root}/p`, env, ms: { ci: [], nothing: [] } });
  }
  for (const s of sides) for (const [i, cmd] of ['ci', 'ci', 'install', 'install'].entries()) {
    const { code, err } = await run([cmd, ...flags], s.cwd, { ...s.env, NPM_REFLINK_DEBUG: '1' });
    if (i % 2) console.log(name, v, s.label, cmd, code, /fast-path status=\w+(?: reason=.{0,90})?/.exec(err)?.[0] ?? '');
  }
  for (let i = 0; i < +rounds; i++) for (const s of sides.map((_, k) => sides[(k + i) % sides.length])) {
    s.ms.ci.push((await run(['ci', ...flags], s.cwd, s.env)).ms);
    await run(['install', ...flags], s.cwd, s.env);
    s.ms.nothing.push((await run(['install', ...flags], s.cwd, s.env)).ms);
  }
  for (const row of ['ci', 'nothing']) for (const s of sides) {
    const a = s.ms[row].sort((x, y) => x - y);
    console.log(`TIME ${name} npm ${v} ${row} ${s.label}: min ${a[0].toFixed(0)} median ${a[a.length >> 1].toFixed(0)} p75 ${a[Math.floor(a.length * 0.75)].toFixed(0)} ms (${a.length} rounds)`);
  }
}
await registry.stop();
