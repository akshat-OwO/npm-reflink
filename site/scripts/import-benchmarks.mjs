#!/usr/bin/env node
// Turns the `benchmark-report` artifact of .github/workflows/benchmark.yml into the data the
// landing page renders, src/data/benchmarks.json.
//
//   node scripts/import-benchmarks.mjs --report <dir> [--run-url <url>] [--out <file>]
//
// <dir> holds the report's benchmark_<date>.json (the newest one is used). The page shows the
// build the benchmark run judged: `main` for a run without a commit, which is the commit a
// stable release publishes. npm-reflink is timed as `npm install` with the hook, the one form
// that runs in every scenario, and npm as plain `npm install`.
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const opts = { out: join(here, "../src/data/benchmarks.json") };
for (let i = 0; i < args.length; i++) {
  const flag = args[i];
  const value = args[++i];
  if (value === undefined) fail(`${flag} needs a value`);
  if (flag === "--report") opts.report = value;
  else if (flag === "--run-url") opts.runUrl = value;
  else if (flag === "--out") opts.out = value;
  else fail(`unknown option ${flag}`);
}
if (!opts.report) fail("--report <dir> is required");

const files = readdirSync(opts.report)
  .filter((f) => /^benchmark(_.*)?\.json$/.test(f))
  .sort();
if (files.length === 0) fail(`no benchmark_*.json in ${opts.report}`);
const report = JSON.parse(readFileSync(join(opts.report, files.at(-1)), "utf8"));

// Report tool name -> page tool name.
const TOOLS = {
  "npm-reflink-install": "npm-reflink",
  "npm-install": "npm",
  pnpm: "pnpm",
  bun: "bun",
};
const FS_ORDER = ["apfs", "ext4", "btrfs", "xfs"];

const filesystems = report.environments
  .map((env) => {
    const { meta } = env;
    const projects = {};
    for (const [repo, scenarios] of Object.entries(env.timings ?? {})) {
      for (const [scenario, tools] of Object.entries(scenarios)) {
        const row = {};
        for (const [from, to] of Object.entries(TOOLS)) {
          const t = tools[from];
          if (t && Number.isFinite(t.mean)) row[to] = { mean: t.mean, stddev: t.stddev ?? 0 };
        }
        // A row is only useful with npm-reflink and at least one tool to compare it with.
        if (row["npm-reflink"] && Object.keys(row).length > 1) {
          (projects[repo] ??= {})[scenario] = row;
        }
      }
    }
    return {
      id: meta.host.filesystem.toLowerCase(),
      // "Linux XFS (reflink=1)" fits a button as "Linux XFS".
      label: env.label.replace(/\s*\(.*\)$/, ""),
      machine: `${meta.host.cpu}, ${meta.host.cores} cores`,
      projects,
    };
  })
  .filter((fs) => Object.keys(fs.projects).length > 0)
  .sort((a, b) => FS_ORDER.indexOf(a.id) - FS_ORDER.indexOf(b.id));
if (filesystems.length === 0) fail("the report has no npm-reflink timings");

const meta = report.environments[0].meta;
const build = meta.builds?.find((b) => b.label === meta.build);
const commit = build?.commit ?? meta.npmReflinkCommit ?? null;
function measuredVersion() {
  if (commit && commit === process.env.GITHUB_SHA && process.env.NPM_REFLINK_VERSION) {
    return process.env.NPM_REFLINK_VERSION.replace(/^v/, "");
  }
  const reported = meta.versions.npmReflink?.replace(/^npm-reflink v?/, "");
  if (reported && reported !== "0.0.0") return reported;
  if (!/^[a-f0-9]{40}$/.test(commit)) return null;
  const tag = spawnSync("git", ["describe", "--tags", "--match", "v[0-9]*", commit], {
    cwd: here, encoding: "utf8",
  });
  return tag.status === 0 ? tag.stdout.trim().slice(1) : null;
}
const data = {
  generated: report.generated,
  runUrl: opts.runUrl ?? null,
  commit,
  versions: {
    npmReflink: measuredVersion(),
    node: meta.versions.node,
    npm: meta.versions.npm,
    pnpm: meta.versions.pnpm,
    bun: meta.versions.bun,
  },
  registry: meta.registry,
  filesystems,
};
writeFileSync(resolve(opts.out), `${JSON.stringify(data, null, 2)}\n`);
console.log(
  `wrote ${opts.out}: ${filesystems.map((f) => f.label).join(", ")} from ${files.at(-1)}`,
);

function fail(message) {
  console.error(`import-benchmarks: ${message}`);
  process.exit(1);
}
