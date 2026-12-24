import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { Worker } from "node:worker_threads";
import { writeProject } from "../generated-parity/project.mjs";

const [work, bins, scenario, out, setupsText = "4", roundsText = "15"] = process.argv.slice(2);
const [name, timed] = scenario.split(":");
const noLock = name.startsWith("nolock");
const project = JSON.parse(fs.readFileSync(new URL(`${name.replace("nolock", "fast")}.json`, import.meta.url)));
if (noLock) project.npmrc["package-lock"] = "false";
project.packages.added = { "1.0.0": {} };
const adds = timed === "add";
const edits = timed === "edit";
const stale = timed === "stale";
if (stale) {
  project.packages.core = { "1.0.0": {}, "1.0.1": {} };
  project.packages.needs = { "1.0.0": { peerDependencies: { core: "^1.0.1" } } };
  Object.assign(project.files["package.json"].dependencies, { core: "1.0.0", needs: "1.0.0" });
}
const LEGACY = stale ? " --legacy-peer-deps" : "";
const command = adds ? "install added" : edits || stale ? "install" : timed;
const direct = project.files["package.json"].dependencies;
const promoted = Object.keys(project.packages).find((one) => one !== "added" && !direct[one]);
const BINARY = { plain: null, "plain-again": null, ...Object.fromEntries(fs.readdirSync(bins).sort().map((label) => [label, label])) };
const PACKED = new Map();
for (const kind of (process.env.PACK_KINDS || "pack").split(" ")) {
  if (!process.env.PACK_ARM) break;
  const arm = `${process.env.PACK_ARM}-${kind}`;
  BINARY[arm] = process.env.PACK_ARM;
  PACKED.set(arm, new URL(`${kind}.cjs`, import.meta.url).pathname);
}
const ARMS = Object.keys(BINARY);
const result = { name: scenario, installs: [], states: {} };
const root = path.join(work, name);
const at = (arm, folder) => path.join(root, arm, folder);
const sleep = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

const worker = new Worker(
  `const { workerData, parentPort } = require('node:worker_threads');
   import(workerData.registry).then(async ({ Registry }) => {
     const r = await new Registry().start();
     r.serve(workerData.project);
     parentPort.postMessage(r.url);
   });`,
  { eval: true, workerData: { registry: new URL("../generated-parity/registry.mjs", import.meta.url).href, project } },
);
const registry = await new Promise((resolve, reject) => { worker.once("message", resolve); worker.once("error", reject); });

const hooks = {};
function childCpu() {
  if (process.platform !== "linux") return 0;
  const own = fs.readFileSync("/proc/self/stat", "utf8").split(") ")[1].split(" ");
  return (Number(own[13]) + Number(own[14])) * 10;
}
function npm(arm, command, extra = {}) {
  const env = {
    PATH: process.env.PATH,
    HOME: at(arm, "home"),
    TMPDIR: at(arm, "tmp"),
    npm_config_cache: at(arm, "cache"),
    npm_config_registry: registry,
    npm_config_audit: "false",
    npm_config_fund: "false",
    npm_config_update_notifier: "false",
    ...(BINARY[arm] ? { NODE_OPTIONS: `${PACKED.has(arm) ? `--require "${PACKED.get(arm)}" ` : ""}--require "${hooks[arm]}"`, ...(PACKED.has(arm) ? { PACK: at(arm, "npm.pack") } : {}), NPM_REFLINK_DIR: at(arm, "store") } : {}),
    ...extra,
  };
  const before = childCpu();
  const start = process.hrtime.bigint();
  const [program, ...first] = process.env.ONE_CORE ? ["taskset", "-c", "1", "npm"] : ["npm"];
  const res = spawnSync(program, [...first, ...command.split(" ")], { cwd: at(arm, "app"), env, encoding: "utf8" });
  const ms = Number(process.hrtime.bigint() - start) / 1e6;
  if (res.status !== 0) throw new Error(`npm ${command} (${arm}): ${res.stderr.slice(-3000)}`);
  return { ms, cpu: childCpu() - before, stdout: res.stdout, stderr: res.stderr };
}
function shuffled(list) {
  const o = [...list];
  for (let i = o.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [o[i], o[j]] = [o[j], o[i]];
  }
  return o;
}
const SAVED = ["package.json", "package-lock.json", "node_modules/.package-lock.json"];
const wasAdded = (arm) => fs.existsSync(path.join(at(arm, "app"), "node_modules/added"));
function save(arm) {
  for (const file of SAVED) fs.copyFileSync(path.join(at(arm, "app"), file), at(arm, path.basename(file)));
}
function edit(arm) {
  const file = path.join(at(arm, "app"), "package.json");
  const manifest = JSON.parse(fs.readFileSync(file, "utf8"));
  manifest.dependencies[promoted] = "^1.0.0";
  fs.writeFileSync(file, `${JSON.stringify(manifest, null, 2)}\n`);
}
function takeBack(arm) {
  const lock = JSON.parse(fs.readFileSync(path.join(at(arm, "app"), "package-lock.json"), "utf8"));
  if (lock.packages[""].dependencies[promoted] !== "^1.0.0") throw new Error(`${arm}: the edit isn't in the lockfile`);
  putBack(arm);
}
function widen(folder) {
  for (const [name, at] of [["package.json", (json) => json], ["package-lock.json", (json) => json.packages[""]]]) {
    const file = path.join(folder, name);
    const json = JSON.parse(fs.readFileSync(file, "utf8"));
    at(json).dependencies.core = "^1.0.0";
    fs.writeFileSync(file, `${JSON.stringify(json, null, 2)}\n`);
  }
}
const coreOf = (arm) => path.join(at(arm, "app"), "node_modules/core");
function downgrade(arm) {
  const { version } = JSON.parse(fs.readFileSync(path.join(coreOf(arm), "package.json"), "utf8"));
  if (version !== "1.0.1") throw new Error(`${arm}: core is still ${version}`);
  fs.rmSync(coreOf(arm), { recursive: true });
  fs.cpSync(at(arm, "core"), coreOf(arm), { recursive: true });
  putBack(arm);
}
function takeOut(arm) {
  if (!wasAdded(arm)) throw new Error(`${arm}: nothing was added`);
  fs.rmSync(path.join(at(arm, "app"), "node_modules/added"), { recursive: true });
  putBack(arm);
}
function putBack(arm) {
  for (const file of SAVED) {
    const target = path.join(at(arm, "app"), file);
    fs.rmSync(target);
    fs.copyFileSync(at(arm, path.basename(file)), target);
  }
}
const tree = (arm) => spawnSync("find", ["node_modules", "-name", "package.json"], { cwd: at(arm, "app"), encoding: "utf8" }).stdout.trim().split("\n").sort().join(" ");

function setUp(number) {
  spawnSync("chmod", ["-R", "u+rwX", root]);
  fs.rmSync(root, { recursive: true, force: true });
  for (const arm of shuffled(ARMS)) {
    for (const folder of ["home", "app", "tmp"]) fs.mkdirSync(at(arm, folder), { recursive: true });
    if (BINARY[arm]) {
      hooks[arm] = spawnSync(path.join(bins, BINARY[arm], "npm-reflink"), ["hook", "path"], { env: { ...process.env, HOME: at(arm, "home") }, encoding: "utf8" }).stdout.trim();
      if (!hooks[arm].startsWith(at(arm, "home"))) throw new Error(`hook at ${hooks[arm]}`);
    }
    writeProject(at(arm, "app"), project);
    const lock = path.join(root, "package-lock.json");
    if (!noLock && !fs.existsSync(lock)) {
      const real = BINARY[arm];
      BINARY[arm] = null;
      npm(arm, `install${LEGACY}`);
      BINARY[arm] = real;
      fs.copyFileSync(path.join(at(arm, "app"), "package-lock.json"), lock);
      fs.rmSync(at(arm, "app"), { recursive: true });
      fs.mkdirSync(at(arm, "app"));
      writeProject(at(arm, "app"), project);
    }
    if (!noLock) fs.copyFileSync(lock, path.join(at(arm, "app"), "package-lock.json"));
    npm(arm, `${noLock ? "install" : "ci"}${LEGACY}`);
    npm(arm, `install${LEGACY}`);
    npm(arm, `install${LEGACY}`);
    if (adds) {
      save(arm);
      npm(arm, command);
      takeOut(arm);
    }
    if (stale) {
      widen(at(arm, "app"));
      save(arm);
      fs.cpSync(coreOf(arm), at(arm, "core"), { recursive: true });
      npm(arm, command);
      downgrade(arm);
    }
    if (edits) {
      save(arm);
      edit(arm);
      npm(arm, command);
      takeBack(arm);
      edit(arm);
    }
    if (number === 0) {
      const last = npm(arm, command, { NPM_REFLINK_DEBUG: "1" });
      result.states[arm] = { tree: tree(arm), said: last.stdout.trim(), log: last.stderr.split("\n").filter((l) => l.includes("[npm-reflink]")).slice(-14) };
      console.log(arm, JSON.stringify({ ...result.states[arm], tree: result.states[arm].tree.length }, null, 1));
      if (adds) takeOut(arm);
      if (edits) takeBack(arm);
      if (stale) downgrade(arm);
    } else if (edits) putBack(arm);
  }
  spawnSync("sync", ["-f", work]);
  sleep(3000);
}

const FRESH = (arm) => `${arm}/fresh`;
function setUpFresh(arm) {
  const fresh = FRESH(arm);
  spawnSync("chmod", ["-R", "u+rwX", at(arm, "fresh")]);
  fs.rmSync(at(arm, "fresh"), { recursive: true, force: true });
  for (const folder of ["home", "app", "tmp"]) fs.mkdirSync(at(fresh, folder), { recursive: true });
  BINARY[fresh] = BINARY[arm];
  if (BINARY[arm]) {
    hooks[fresh] = spawnSync(path.join(bins, BINARY[arm], "npm-reflink"), ["hook", "path"], { env: { ...process.env, HOME: at(fresh, "home") }, encoding: "utf8" }).stdout.trim();
    if (!hooks[fresh].startsWith(at(fresh, "home"))) throw new Error(`hook at ${hooks[fresh]}`);
  }
  writeProject(at(fresh, "app"), project);
  if (!noLock) fs.copyFileSync(path.join(root, "package-lock.json"), path.join(at(fresh, "app"), "package-lock.json"));
}
function filled(arm) {
  const cache = at(arm, "tmp/node-compile-cache");
  if (!fs.existsSync(cache)) return 0;
  return fs.readdirSync(cache, { recursive: true }).length;
}
const record = (setup, round, arm, kind, from = arm) => {
  const { ms, cpu } = npm(from, command);
  result.installs.push({ setup, round, arm, kind, ms, cpu, filled: filled(from) });
};
const afterwards = (arm) => sleep(arm.startsWith("detached") ? 4500 : 500);

for (let setup = 0; setup < Number(setupsText); setup++) {
  setUp(setup);
  for (let round = 0; round < Number(roundsText); round++) {
    for (const arm of shuffled(ARMS)) {
      setUpFresh(arm);
      sleep(500);
      record(setup, round, arm, "fresh", FRESH(arm));
      if (adds && !fs.existsSync(path.join(at(FRESH(arm), "app"), "node_modules/added"))) throw new Error(`${arm}: nothing was added`);
      afterwards(arm);
    }
    for (const arm of shuffled(ARMS)) {
      fs.rmSync(at(arm, "tmp/node-compile-cache"), { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
      sleep(500);
      for (const kind of ["first", "second"]) {
        record(setup, round, arm, kind);
        if (adds) takeOut(arm);
      }
      afterwards(arm);
    }
    for (const arm of shuffled(ARMS)) {
      sleep(500);
      record(setup, round, arm, "later");
      if (adds) takeOut(arm);
    }
  }
  fs.writeFileSync(out, JSON.stringify(result));
}
await worker.terminate();
