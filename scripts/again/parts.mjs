// parts.mjs <npm> <rounds> <arm>... : where `npm install added` spends its time; arm = label or label=<folder in bin>[,ENV=value]
import { spawnSync } from 'node:child_process'; import { Worker } from 'node:worker_threads'; import fs from 'node:fs'; import path from 'node:path'; import { fileURLToPath } from 'node:url';
const here = path.dirname(fileURLToPath(import.meta.url)), { WORK, BINS } = process.env;
const [v, rounds, ...specs] = process.argv.slice(2);
const project = JSON.parse(fs.readFileSync(`${here}/${process.env.PROJ || 'fast'}.json`)); project.packages.added = { '1.0.0': {} };
const { writeProject } = await import(new URL('../generated-parity/project.mjs', import.meta.url).href);
const W = fs.mkdtempSync(`${WORK}/parts.`);
const worker = new Worker(`const {workerData:w,parentPort}=require('node:worker_threads');import(w.r).then(async({Registry})=>{const r=await new Registry().start();r.serve(w.project);parentPort.postMessage(r.url)})`, { eval: true, workerData: { r: `${here}/../generated-parity/registry.mjs`, project } });
const registry = await new Promise((k) => worker.once('message', k));
const SAVED = ['package.json', 'package-lock.json', 'node_modules/.package-lock.json'];
const arms = specs.map((s) => { const [label, what] = s.split('='.length ? /=(.*)/s : ''); const [bin, ...env] = (what || '').split(','); return { label, bin, env: Object.fromEntries(env.map((e) => e.split(/=(.*)/s).slice(0, 2))), root: `${W}/${label}`, runs: [] }; });
const npm = (a, args, extra = {}) => {
  const env = { PATH: `${process.env.PATH}`, HOME: `${a.root}/home`, TMPDIR: `${a.root}/tmp`, npm_config_cache: `${a.root}/cache`, npm_config_registry: registry, npm_config_audit: 'false', npm_config_fund: 'false', npm_config_update_notifier: 'false',
    ...(a.bin ? { NPM_REFLINK_DIR: `${a.root}/store` } : {}), NODE_OPTIONS: `${extra.PARTS_OUT ? `--require ${here}/probe.cjs ` : ''}${a.hook ? `--require ${a.hook}` : ''}${extra.PARTS_OUT ? ` --require ${here}/after.cjs` : ''}`, ...a.env, ...extra };
  const start = performance.timeOrigin + performance.now(); const r = spawnSync('npm', args, { cwd: `${a.root}/app`, env, encoding: 'utf8' }); const end = performance.timeOrigin + performance.now();
  if (r.status !== 0) throw new Error(`${a.label}: ${r.stderr}`); return { start, end, ...r };
};
const takeOut = (a) => { fs.rmSync(`${a.root}/app/node_modules/added`, { recursive: true }); for (const f of SAVED) { fs.rmSync(`${a.root}/app/${f}`); fs.copyFileSync(`${a.root}/${path.basename(f)}`, `${a.root}/app/${f}`); } };
for (const a of arms) {
  for (const d of ['home', 'app', 'tmp']) fs.mkdirSync(`${a.root}/${d}`, { recursive: true });
  if (a.bin) a.hook = spawnSync(`${BINS}/${a.bin}/npm-reflink`, ['hook', 'path'], { env: { ...process.env, HOME: `${a.root}/home` }, encoding: 'utf8' }).stdout.trim();
  if (a.bin && !a.hook.startsWith(a.root)) throw new Error(`hook at ${a.hook}`);
  if (a.env.PATCH) { const dir = path.dirname(a.hook); const main = `${dir}/${fs.readdirSync(dir).find((f) => /^hook-main-.*\.cjs$/.test(f))}`; let s = fs.readFileSync(main, 'utf8');
    const P = { norun: ['  const first = runFastPath(prefetchArgs);\n', "  const first = { result: { status: 'fallback', reason: 'new package' } };\n"], noextract: ['  installPacoteExtract(x);\n', ''], noisolated: ['  if (!rulesOutLinked) {\n    preloadIsolatedReifier(fs, path, npmDir);\n  }\n', ''], nosearch: ['  findNpmModulesFaster(npmDir);\n', ''] };
    for (const n of a.env.PATCH.split('+')) { const [x, y] = P[n]; if (s.split(x).length !== 2) throw new Error(`${s.split(x).length - 1} times: ${n}`); s = s.replace(x, () => y); } fs.chmodSync(main, 0o644); fs.writeFileSync(main, s); }
  if (a.bin && process.env.INNER) { const dir = path.dirname(a.hook); const main = `${dir}/${fs.readdirSync(dir).find((f) => /^hook-main-.*\.cjs$/.test(f))}`; let s = fs.readFileSync(main, 'utf8');
    const M = (n) => `globalThis.__partsMark&&globalThis.__partsMark('h:${n}');`;
    const rep = (at, n, before) => { if (s.split(at).length !== 2) throw new Error(`${s.split(at).length - 1} times: ${at}`); s = s.replace(at, () => (before ? M(n) + at : at + M(n))); };
    rep('(function npmReflinkHook() {', 'main-start'); rep('    attachFastPathRun(h);\n', 'context', true); rep("  const first = runFastPath(prefetchArgs);\n", 'before-run', true); rep("  const first = runFastPath(prefetchArgs);\n", 'after-run');
    rep('  fillNpmCompileCache(npmDir);\n  findNpmModulesFaster(npmDir);\n', 'fill+search'); rep('  const packumentIndex = installPackumentIndexHook(fs, path, npmDir);\n', 'packument-index'); rep('  installResolutionWrappers(path, npmDir);\n  let pacote;\n', 'resolution-wrappers');
    rep("  const { spawn } = require('node:child_process');\n  const originalExtract", 'pacote', true); rep('  const npmConfig = captureNpmConfig(path, npmDir);\n', 'npm-config'); rep('  attachExtractClient(x);\n', 'client');
    rep('  patchBinLinksFixBin(x);\n', 'run-script+bin-links'); rep('  patchCreateIsolatedTree(npmDir, linkedIntegrity);\n', 'isolated'); rep('  patchArboristReify(x);\n', 'reify'); rep('  patchArboristRebuild(x);\n  x.attachIndex();\n', 'ideal+rebuild+index'); rep('  installPacoteExtract(x);\n', 'extract');
    rep('    installNpmPathUi({ fs, path, npmDir, npmVersion, note, stats, startedAt });\n', 'ui'); fs.chmodSync(main, 0o644); fs.writeFileSync(main, s); }
  writeProject(`${a.root}/app`, project);
  for (let i = 0; i < 3; i++) npm(a, ['install']);
  for (const f of SAVED) fs.copyFileSync(`${a.root}/app/${f}`, `${a.root}/${path.basename(f)}`);
  for (let i = 0; i < 2; i++) { npm(a, ['install', 'added']); takeOut(a); }
  if (process.env.SHOW) { const r = npm(a, ['install', 'added'], { NPM_REFLINK_DEBUG: '1', PARTS_OUT: `${W}/show.json` }); console.log(a.label, r.stderr); const m = JSON.parse(fs.readFileSync(`${W}/show.json`)); console.log(m.marks.map(([n, t, l, c]) => `${t.toFixed(1)} load ${l.toFixed(1)} (${c}) ${n}`).join('\n')); takeOut(a); }
}
for (let i = 0; i < +rounds; i++) for (const a of [...arms].sort(() => Math.random() - 0.5)) {
  const o = `${W}/${a.label}.json`; const probe = !process.env.BARE; const r = npm(a, ['install', 'added'], probe ? { PARTS_OUT: o } : {}); takeOut(a);
  const p = probe ? JSON.parse(fs.readFileSync(o)) : null;
  a.runs.push({ wall: r.end - r.start, ...(p ? { boot: p.origin - r.start, marks: p.marks, after: r.end - p.origin - p.marks.at(-1)[1], cpu: p.cpu } : {}) });
}
fs.writeFileSync(process.env.OUT || `${here}/out.json`, JSON.stringify(arms.map(({ label, runs }) => ({ label, runs }))));
await worker.terminate(); spawnSync('chmod', ['-R', 'u+rwX', W]); fs.rmSync(W, { recursive: true });
