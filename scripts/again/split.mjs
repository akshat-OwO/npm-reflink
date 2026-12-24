// usage: split.mjs <work> <npm folder to patch> <binary> <case.json> [rounds]
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { Worker } from "node:worker_threads";
import { writeProject } from "../generated-parity/project.mjs";

const [work, npmDir, binary, name, roundsText = "60"] = process.argv.slice(2);
const project = JSON.parse(fs.readFileSync(new URL(`${name}.json`, import.meta.url)));
fs.mkdirSync(work, { recursive: true });
const mark = new URL("mark.cjs", import.meta.url).pathname;
const patch = (file, pairs) => {
  let text = fs.readFileSync(file, "utf8");
  if (text.includes("__m(")) return;
  for (const [from, to] of pairs) {
    if (text.split(from).length !== 2) throw new Error(`${file}: ${from}`);
    text = text.replace(from, () => to);
  }
  fs.writeFileSync(file, text);
};
const arb = path.join(npmDir, "node_modules/@npmcli/arborist/lib/arborist");
patch(path.join(npmDir, "lib/cli.js"), [["try {\n", "__m('hook, all of it');\ntry {\n"]]);
patch(path.join(npmDir, "lib/cli/entry.js"), [
  ["    const { exec, command, args } = await npm.load()\n", "    __m('npm: cli modules'); const { exec, command, args } = await npm.load(); __m('npm: load')\n"],
  ["    await execPromise\n", "    await execPromise; __m('npm: finish')\n"],
]);
patch(path.join(npmDir, "lib/commands/install.js"), [
  ["    const arb = new Arborist(opts)\n", "    __m('npm: load Arborist'); const arb = new Arborist(opts)\n"],
  ["    await arb.reify(opts)\n", "    await arb.reify(opts); __m('reify: after the tree')\n"],
]);
patch(path.join(arb, "build-ideal-tree.js"), [
  ["      await this.#initTree()\n", "      __m('before buildIdealTree'); await this.#initTree()\n"],
  ["      await this.#checkEngineAndPlatform()\n", "      await this.#checkEngineAndPlatform(); __m('buildIdealTree')\n"],
]);

const worker = new Worker(
  `const { workerData, parentPort } = require('node:worker_threads');
   import(workerData.registry).then(async ({ Registry }) => {
     const r = await new Registry().start(); r.serve(workerData.project); parentPort.postMessage(r.url);
   });`,
  { eval: true, workerData: { registry: new URL("../generated-parity/registry.mjs", import.meta.url).href, project } },
);
const registry = await new Promise((resolve) => worker.once("message", resolve));
const dirs = {};
for (const arm of ["plain", "hook"]) {
  const at = path.join(work, `split-${name}`, arm);
  for (const folder of ["home", "app", "tmp"]) fs.mkdirSync(path.join(at, folder), { recursive: true });
  dirs[arm] = at;
  writeProject(path.join(at, "app"), project);
}
const hook = spawnSync(binary, ["hook", "path"], { env: { ...process.env, HOME: path.join(dirs.hook, "home") }, encoding: "utf8" }).stdout.trim();
const main = path.join(path.dirname(hook), fs.readdirSync(path.dirname(hook)).find((file) => /^hook-main-.*\.cjs$/.test(file)));
const mainText = fs.readFileSync(main, "utf8");
patch(main, [
  ["    const h = hookContext();", "    __m('hook: read and compile'); const h = hookContext(); __m('hook: checks');"],
  ["  const first = runFastPath(prefetchArgs);", "  __m('hook: before the binary'); const first = runFastPath(prefetchArgs); __m('hook: first run of the binary');"],
  ["      const answering = startFastPath(prefetchArgs);", "      __m('hook: before the binary'); const answering = startFastPath(prefetchArgs); __m('hook: start the binary');"],
  ["      preloadPacote(fs, path, npmDir);\n      const { result, error, spawnError } = await answering;", "      preloadPacote(fs, path, npmDir); __m('hook: load pacote meanwhile');\n      const { result, error, spawnError } = await answering; __m('hook: wait for the binary');"],
  ["  useNpmCompileCache(npmDir);\n  const packumentIndex = installPackumentIndexHook(fs, path, npmDir);", "  useNpmCompileCache(npmDir); __m('hook: turn on the cache');\n  const packumentIndex = installPackumentIndexHook(fs, path, npmDir);"],
  ["  const packumentIndex = prepareToLoadPacote(fs, path, npmDir);\n  let pacote;", "  __m('hook: take the answer'); const packumentIndex = prepareToLoadPacote(fs, path, npmDir); __m('hook: turn on the cache');\n  let pacote;"],
  ["  const npmConfig = captureNpmConfig(path, npmDir);", "  __m('hook: load pacote and its fetch'); const npmConfig = captureNpmConfig(path, npmDir);"],
  ["\n  preloadIsolatedReifier(fs, path, npmDir);\n  patchCreateIsolatedTree(npmDir, linkedIntegrity);\n", "\n  __m('hook: load config, run-script, bin-links'); preloadIsolatedReifier(fs, path, npmDir); __m('hook: preload isolated-reifier');\n  patchCreateIsolatedTree(npmDir, linkedIntegrity); __m('hook: load Arborist');\n"],
  ["\n  if (!rulesOutLinked) {\n    preloadIsolatedReifier(fs, path, npmDir);\n  }\n  patchCreateIsolatedTree(npmDir, linkedIntegrity);\n", "\n  __m('hook: load config, run-script, bin-links'); if (!rulesOutLinked) {\n    preloadIsolatedReifier(fs, path, npmDir);\n  } __m('hook: preload isolated-reifier');\n  patchCreateIsolatedTree(npmDir, linkedIntegrity); __m('hook: load Arborist');\n"],
  ["  const early = postResolveOptionsDecline(arb, options);", "  __m('hook: before post-resolve'); const early = postResolveOptionsDecline(arb, options);"],
  ["  const answer = await runPostResolve(x, r, lockText, pending);", "  __m('hook: prepare the lockfile'); const answer = await runPostResolve(x, r, lockText, pending); __m('hook: second run of the binary');"],
  ["  const foretold = postResolveForetold(x, { root: arb.path, lockJson, facts });", "  __m('hook: prepare the lockfile'); const foretold = postResolveForetold(x, { root: arb.path, lockJson, facts }); __m('hook: compare with the first answer');"],
].filter(([from]) => mainText.includes(from)));
function install(arm, command, marks) {
  const at = dirs[arm];
  const env = {
    PATH: process.env.PATH, HOME: path.join(at, "home"), TMPDIR: path.join(at, "tmp"), npm_config_cache: path.join(at, "cache"), npm_config_registry: registry,
    npm_config_audit: "false", npm_config_fund: "false", npm_config_update_notifier: "false",
    NODE_OPTIONS: `--require "${mark}"${arm === "hook" ? ` --require "${hook}"` : ""}`,
    ...(arm === "hook" ? { NPM_REFLINK_DIR: path.join(at, "store") } : {}),
    ...(marks ? { MARKS: marks } : {}),
  };
  const start = performance.timeOrigin + performance.now();
  const res = spawnSync("node", [path.join(npmDir, "bin/npm-cli.js"), command], { cwd: path.join(at, "app"), env, encoding: "utf8" });
  const end = performance.timeOrigin + performance.now();
  if (res.status !== 0) throw new Error(`${arm} ${command}: ${res.stderr.slice(-2000)}`);
  return { start, end };
}
for (const arm of ["plain", "hook"]) for (const command of ["install", "install", "install"]) install(arm, command);
const KINDS = ["empty cache", "second run", "filled cache"];
const steps = {};
for (const kind of KINDS) steps[kind] = { plain: new Map(), hook: new Map() };
for (let round = 0; round < Number(roundsText); round++) {
  for (const arm of round % 2 ? ["plain", "hook"] : ["hook", "plain"]) {
    for (const kind of KINDS) {
      if (kind === "empty cache") fs.rmSync(path.join(dirs[arm], "tmp/node-compile-cache"), { recursive: true, force: true });
      if (kind === "filled cache") install(arm, "ls");
      const file = path.join(work, "marks.json");
      const { start, end } = install(arm, "install", file);
      let last = start;
      const into = steps[kind][arm];
      const add = (step, ms) => into.set(step, [...(into.get(step) ?? []), ms]);
      for (const [step, at] of [...JSON.parse(fs.readFileSync(file)), ["exit", end]]) {
        add(step, at - last);
        last = at;
      }
      add("all", end - start);
    }
  }
}
const median = (list) => [...list].sort((a, b) => a - b)[list.length >> 1];
for (const arm of ["plain", "hook"]) {
  console.log(`\n${name}, ${arm}, median ms per step of ${roundsText} runs: ${KINDS.join(", ")}`);
  for (const step of steps[KINDS[2]][arm].keys()) console.log(`${KINDS.map((kind) => median(steps[kind][arm].get(step) ?? [NaN]).toFixed(2).padStart(9)).join("")}  ${step}`);
}
for (const file of fs.readdirSync(path.dirname(hook))) console.log(fs.statSync(path.join(path.dirname(hook), file)).size, file);
await worker.terminate();
