#!/usr/bin/env node
// Combines `scripts/bench.sh --build ... --interleave` results into the per-build results
// directories `scripts/bench-report.mjs` reads, and judges each build against the others.
//
//   node scripts/bench-aggregate.mjs --out <dir> [--display <build>=<name>]... \
//     [--report <path-without-extension> [--head <build>] [--baseline <build>]] [--gate] \
//     "<filesystem label>=<results-dir>[,<results-dir>...]"...
//   node scripts/bench-aggregate.mjs --split <results-dir> --out <dir>
//
// Each positional argument is one filesystem and the `results/` directories of its sample jobs:
// separate runs of the same builds on separate machines of one kind. For each filesystem it writes
// `<out>/<slug>/results-<build>/` per build, where the build's rows (`npm-reflink@main`) carry the
// plain tool names, next to the npm, pnpm and bun rows.
//
// - Samples: hosted runners hand out different CPU models from job to job. Verdicts use every
//   sample, since each compares builds timed on one machine. Headline numbers use only the
//   largest group of samples on one CPU model and core count, since times from different
//   machines are not comparable.
// - Headline numbers: for each project and scenario, every row comes from one sample, the one
//   with the lowest geometric mean of the medians of the rows all samples timed. Noise on a shared
//   machine only adds time, so the quietest sample is the closest to the real cost, and taking
//   the whole row from one sample keeps the tools in a row comparable.
// - Verdicts: within each sample, each build is compared with each other build, case by case,
//   with bench-report.mjs's test (mean more than 3% higher and the ranges of runs don't overlap).
//   A case is confirmed slower or faster when a majority of the samples that timed both agree.
//   `<out>/verdicts.md` and `<out>/verdicts.json` list them.
//
// `--report` runs bench-report.mjs on the head build (default: the first build) with the
// `--baseline` build. `--display` names a build in the report, such as `release=v0.4.0`. With
// `--gate`, the script exits 1 when the head build is confirmed slower than another build.
//
// `--split` is the single-sample form scripts/bench-ab.sh uses: `<out>/results-<build>/`.

import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const REPOS = ["typescript", "t3", "vscode", "gutenberg"];
const SCENARIOS = ["cold", "cold-nolock", "warm-worktree", "warm-nolock", "repeat", "update"];
const PLAIN = ["npm-ci", "npm-install", "pnpm", "bun"];
const HOOKED = ["npm-reflink", "npm-reflink-install"];

function usage(message) {
  if (message) console.error(`error: ${message}`);
  console.error(
    'usage: node scripts/bench-aggregate.mjs --out <dir> [--display <build>=<name>]... [--report <path> [--head <build>] [--baseline <build>]] [--gate] "<label>=<dir>[,<dir>...]"...\n       node scripts/bench-aggregate.mjs --split <results-dir> --out <dir>',
  );
  process.exit(2);
}

function parseArgs(argv) {
  const opts = { out: null, split: null, display: {}, report: null, head: null, baseline: null, gate: false, filesystems: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const value = () => argv[++i] ?? usage(`${a} needs a value`);
    if (a === "--out") opts.out = value();
    else if (a === "--split") opts.split = value();
    else if (a === "--report") opts.report = value();
    else if (a === "--head") opts.head = value();
    else if (a === "--baseline") opts.baseline = value();
    else if (a === "--gate") opts.gate = true;
    else if (a === "--display") {
      const s = value();
      const j = s.indexOf("=");
      if (j <= 0) usage(`--display takes <build>=<name>, got ${s}`);
      opts.display[s.slice(0, j)] = s.slice(j + 1);
    } else if (a === "-h" || a === "--help") usage();
    else if (a.startsWith("--")) usage(`unknown option ${a}`);
    else {
      // The last `=` splits, so a label such as "Linux XFS (reflink=1)" keeps its own.
      const j = a.lastIndexOf("=");
      if (j <= 0) usage(`expected <label>=<dir>[,<dir>...], got ${a}`);
      opts.filesystems.push({ label: a.slice(0, j), dirs: a.slice(j + 1).split(",").filter(Boolean) });
    }
  }
  if (!opts.out) usage("--out is required");
  if (opts.split && opts.filesystems.length) usage("--split takes no other results directories");
  if (!opts.split && opts.filesystems.length === 0) usage("give at least one <label>=<dir>");
  return opts;
}

// --- Reading one sample -------------------------------------------------------------------------

function readTiming(file) {
  let r;
  try {
    r = JSON.parse(readFileSync(file, "utf8")).results[0];
  } catch (err) {
    console.error(`warning: skipping ${file}: ${err.message}`);
    return null;
  }
  const s = r.summary?.time_wall_clock ?? r;
  return { mean: s.mean, median: s.median ?? s.mean, min: s.min, max: s.max, runs: s.count ?? r.times?.length ?? null };
}

const variantOf = (tool, build) => (HOOKED.includes(tool) && build ? `${tool}@${build}` : tool);

function readSample(dir) {
  if (!existsSync(dir)) usage(`no such directory: ${dir}`);
  const files = new Set(readdirSync(dir));
  const meta = files.has("run-meta.json") ? JSON.parse(readFileSync(join(dir, "run-meta.json"), "utf8")) : null;
  const builds = meta?.builds?.length ? meta.builds : [{ label: "", commit: meta?.npmReflinkCommit ?? "unknown", treeDirty: false, version: meta?.versions?.npmReflink ?? "n/a" }];
  const variants = [...PLAIN, ...HOOKED.flatMap((t) => builds.map((b) => variantOf(t, b.label)))];
  // timings[repo][scenario][variant] = { stats, file }
  const timings = {};
  for (const repo of REPOS) {
    for (const scenario of SCENARIOS) {
      for (const v of variants) {
        const name = `${repo}-${scenario}-${v}.json`;
        if (!files.has(name)) continue;
        const stats = readTiming(join(dir, name));
        if (stats) ((timings[repo] ??= {})[scenario] ??= {})[v] = { stats, file: join(dir, name) };
      }
    }
  }
  return { dir, files, meta, builds, timings };
}

// --- Choosing samples ---------------------------------------------------------------------------

const machineKey = (s) => `${s.meta?.host?.cpu ?? "?"}, ${s.meta?.host?.cores ?? "?"} cores`;

// The largest group of samples on the same CPU model and core count; the first sample's group wins
// a tie.
function keepComparable(samples) {
  if (samples.length === 0) return { kept: [], dropped: [] };
  const groups = new Map();
  for (const s of samples) {
    const k = machineKey(s);
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k).push(s);
  }
  let best = null;
  for (const g of groups.values()) if (!best || g.length > best.length) best = g;
  return { kept: best, dropped: samples.filter((s) => !best.includes(s)) };
}

// keepComparable for each project, among the samples that timed it. A sample job can time one
// project or all of them, so the jobs of one project can run on other machines than another's.
function keepComparableByRepo(samples) {
  const byRepo = {};
  for (const repo of REPOS) {
    const have = samples.filter((s) => s.timings[repo]);
    if (have.length) byRepo[repo] = keepComparable(have);
  }
  return byRepo;
}

// The sample a project and scenario's row comes from.
function quietestSample(samples, repo, scenario) {
  const have = samples.filter((s) => s.timings[repo]?.[scenario]);
  if (have.length === 0) return null;
  const common = Object.keys(have[0].timings[repo][scenario]).filter((v) => have.every((s) => s.timings[repo][scenario][v]));
  if (common.length === 0) {
    return have.reduce((a, b) => (Object.keys(b.timings[repo][scenario]).length > Object.keys(a.timings[repo][scenario]).length ? b : a));
  }
  const score = (s) => common.reduce((a, v) => a + Math.log(s.timings[repo][scenario][v].stats.median), 0) / common.length;
  return have.reduce((a, b) => (score(b) < score(a) ? b : a));
}

// --- Writing per-build results directories ------------------------------------------------------

// Each project's rows come from its comparable samples (`byRepo`, from keepComparableByRepo). When
// every project's rows come from one machine, the run metadata comes from a sample on it, so its
// host is that machine. Otherwise it comes from the most common machine of all samples and also
// names each project's machine in `hostsByProject`.
//
// Without a --display name, a build is named `<label> (<commit>)`, or with `versionNames` after its
// version, as bench-report.mjs names a baseline without one.
function writeBuildDirs(all, byRepo, outDir, display, versionNames = false) {
  const hosts = Object.fromEntries(Object.entries(byRepo).map(([repo, g]) => [repo, machineKey(g.kept[0])]));
  const distinct = new Set(Object.values(hosts));
  const shared = distinct.size === 1 ? Object.values(hosts)[0] : null;
  const first = (shared && all.find((s) => machineKey(s) === shared)) || keepComparable(all).kept[0];
  const builds = first.builds;
  const chosen = {};
  for (const repo of REPOS) for (const scenario of SCENARIOS) {
    const s = byRepo[repo] && quietestSample(byRepo[repo].kept, repo, scenario);
    if (s) (chosen[repo] ??= {})[scenario] = s;
  }
  const dirs = {};
  for (const build of builds) {
    const dir = join(outDir, `results-${build.label || "default"}`);
    mkdirSync(dir, { recursive: true });
    dirs[build.label] = dir;
    for (const repo of REPOS) {
      for (const scenario of SCENARIOS) {
        const row = chosen[repo]?.[scenario];
        if (!row) continue;
        for (const tool of [...PLAIN, ...HOOKED]) {
          const v = variantOf(tool, build.label);
          // A row missing from the chosen sample (rejected there) comes from the sample with the
          // lowest median for it.
          let src = row.timings[repo][scenario][v];
          const samples = byRepo[repo].kept;
          if (!src) {
            const others = samples.map((s) => s.timings[repo]?.[scenario]?.[v]).filter(Boolean);
            src = others.reduce((a, b) => (!a || b.stats.median < a.stats.median ? b : a), null);
          }
          if (src) copyFileSync(src.file, join(dir, `${repo}-${scenario}-${tool}.json`));
          // The path probe's log and the cold probe's mirror timeline, from the chosen sample when
          // it has them.
          for (const suffix of ["path.log", "timeline.ndjson"]) {
            const log = `${repo}-${scenario}-${v}-${suffix}`;
            const logSample = [row, ...samples].find((s) => s.files.has(log));
            if (logSample) copyFileSync(join(logSample.dir, log), join(dir, `${repo}-${scenario}-${tool}-${suffix}`));
          }
        }
      }
      // Disk use per worktree barely moves between samples: take the first sample that has it.
      const diskSample = byRepo[repo]?.kept.find((s) => s.files.has(`${repo}-disk.tsv`));
      if (diskSample) {
        const rows = [];
        for (const line of readFileSync(join(diskSample.dir, `${repo}-disk.tsv`), "utf8").split("\n")) {
          const [variant, ...rest] = line.split("\t");
          if (!variant) continue;
          const [tool, label = ""] = variant.split("@");
          if (PLAIN.includes(tool) || (HOOKED.includes(tool) && label === build.label)) rows.push([tool, ...rest].join("\t"));
        }
        writeFileSync(join(dir, `${repo}-disk.tsv`), rows.length ? `${rows.join("\n")}\n` : "");
      }
    }
    if (first.meta) {
      const meta = structuredClone(first.meta);
      meta.npmReflinkCommit = build.commit;
      meta.npmReflinkTreeDirty = build.treeDirty;
      meta.versions = { ...meta.versions, npmReflink: build.version };
      const fallback = !versionNames && build.label ? `${build.label} (${String(build.commit).slice(0, 7)})` : undefined;
      meta.displayName = display[build.label] ?? fallback;
      meta.build = build.label;
      meta.samples = all.length;
      // Only several machines need naming; with none (no timings) the recorded host stands.
      if (distinct.size > 1) meta.hostsByProject = hosts;
      else delete meta.hostsByProject;
      writeFileSync(join(dir, "run-meta.json"), `${JSON.stringify(meta, null, 2)}\n`);
    }
  }
  return dirs;
}

// --- Verdicts -----------------------------------------------------------------------------------

// bench-report.mjs's test: more than 3% apart and the ranges of runs don't overlap.
function compare(base, head) {
  const delta = (head.mean - base.mean) / base.mean;
  const verdict = delta > 0.03 && head.min > base.max ? "slower" : delta < -0.03 && head.max < base.min ? "faster" : "same";
  return { delta, verdict };
}

// Every case of every pair of builds, `a` against `b`, where `a` comes first in --build order.
function verdicts(label, samples) {
  const builds = samples[0].builds.map((b) => b.label);
  const out = [];
  for (let i = 0; i < builds.length; i++) for (let j = i + 1; j < builds.length; j++) {
    const [a, b] = [builds[i], builds[j]];
    for (const repo of REPOS) for (const scenario of SCENARIOS) for (const tool of HOOKED) {
      const per = [];
      for (const s of samples) {
        const head = s.timings[repo]?.[scenario]?.[variantOf(tool, a)];
        const base = s.timings[repo]?.[scenario]?.[variantOf(tool, b)];
        if (head && base) per.push({ ...compare(base.stats, head.stats), baseMean: base.stats.mean, headMean: head.stats.mean });
      }
      if (per.length === 0) continue;
      const count = (v) => per.filter((p) => p.verdict === v).length;
      const [slower, faster] = [count("slower"), count("faster")];
      const verdict = slower * 2 > per.length ? "slower" : faster * 2 > per.length ? "faster" : "same";
      // The change and both means come from one job, the one with the median change (the lower
      // middle for an even count), so the extra time always has the change's sign. Medians taken
      // separately could disagree.
      const mid = [...per].sort((x, y) => x.delta - y.delta)[Math.floor((per.length - 1) / 2)];
      out.push({
        env: label, repo, scenario, tool, build: a, against: b, samples: per.length, slower, faster, verdict,
        delta: mid.delta, headMean: mid.headMean, baseMean: mid.baseMean,
      });
    }
  }
  return out;
}

// --- Main ---------------------------------------------------------------------------------------

const opts = parseArgs(process.argv.slice(2));

if (opts.split) {
  const sample = readSample(opts.split);
  const dirs = writeBuildDirs([sample], keepComparableByRepo([sample]), opts.out, opts.display, true);
  console.log(`wrote ${Object.values(dirs).join(", ")}`);
  process.exit(0);
}

const slug = (s) => s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
const all = [];
const sampleNotes = [];
const reportArgs = { envs: [], baselines: [] };
let buildOrder = null;
for (const fs of opts.filesystems) {
  const read = fs.dirs.map(readSample);
  const byRepo = keepComparableByRepo(read);
  const groups = Object.entries(byRepo);
  if (groups.length === 0) usage(`${fs.label}: no sample has any timings`);
  for (const [repo, { kept, dropped }] of groups) {
    for (const s of dropped) console.error(`note: ${fs.label}: ${repo} in ${s.dir} ran on a ${machineKey(s)} machine, the headline group on ${machineKey(kept[0])}; it counts for verdicts only`);
  }
  const unique = (xs) => [...new Set(xs)];
  const kept = unique(groups.flatMap(([, g]) => g.kept));
  const dropped = unique(groups.flatMap(([, g]) => g.dropped)).filter((s) => !kept.includes(s));
  const labels = read[0].builds.map((b) => b.label);
  buildOrder ??= labels;
  for (const s of read) {
    if (s.builds.map((b) => b.label).join() !== labels.join()) usage(`${s.dir} timed builds ${s.builds.map((b) => b.label)}, not ${labels}`);
  }
  const dirs = writeBuildDirs(read, byRepo, join(opts.out, slug(fs.label)), opts.display);
  all.push(...verdicts(fs.label, read));
  sampleNotes.push({
    env: fs.label,
    judged: read.length,
    headline: kept.length,
    machine: unique(groups.map(([, g]) => machineKey(g.kept[0]))).join("<br>"),
    others: unique(dropped.map((s) => machineKey(s))),
    steal: read.map((s) => s.meta?.cpuStealPercent).filter((x) => x != null),
    loadStart: read.map((s) => s.meta?.loadAverageStart?.[0]).filter((x) => x != null),
  });
  const head = opts.head ?? labels[0];
  if (!(head in dirs)) usage(`--head ${head} is not a build of ${fs.label} (${labels.join(", ")})`);
  reportArgs.envs.push(`${fs.label}=${dirs[head]}`);
  if (opts.baseline) {
    if (!(opts.baseline in dirs)) usage(`--baseline ${opts.baseline} is not a build of ${fs.label} (${labels.join(", ")})`);
    reportArgs.baselines.push(`${fs.label}=${dirs[opts.baseline]}`);
  }
}

const name = (b) => opts.display[b] ?? (b || "default");
const pct = (d) => `${d >= 0 ? "+" : ""}${(d * 100).toFixed(1)}%`;
const code = (s) => `\`${s}\``;
const md = [
  "## npm-reflink builds against each other",
  "",
  "Each sample job timed every build in interleaved rounds of random order on one machine. A case is *slower* when, in a majority of the jobs that timed both builds, its mean was more than 3% higher and every run was slower than every run of the other build. *Faster* is the reverse. The change is that of the job with the median change.",
  "",
  "| Filesystem | Build | Against | Slower | Faster | Same |",
  "| --- | --- | --- | ---: | ---: | ---: |",
];
const pairs = [...new Set(all.map((v) => `${v.env}\t${v.build}\t${v.against}`))];
for (const p of pairs) {
  const [env, build, against] = p.split("\t");
  const rows = all.filter((v) => v.env === env && v.build === build && v.against === against);
  const n = (k) => rows.filter((v) => v.verdict === k).length;
  md.push(`| ${env} | ${name(build)} | ${name(against)} | ${n("slower")} | ${n("faster")} | ${n("same")} |`);
}
const slower = all.filter((v) => v.verdict === "slower");
md.push("", "### Confirmed slower cases", "");
if (slower.length === 0) md.push("None.");
else {
  md.push("| Filesystem | Project | Scenario | Tool | Build | Against | Jobs slower | Change |", "| --- | --- | --- | --- | --- | --- | ---: | ---: |");
  for (const v of slower) {
    md.push(`| ${v.env} | ${code(v.repo)} | ${code(v.scenario)} | ${v.tool === "npm-reflink" ? "npm ci" : "npm install"} | ${name(v.build)} | ${name(v.against)} | ${v.slower}/${v.samples} | ${pct(v.delta)} |`);
  }
}
md.push("", "### Samples", "", "Every job counts for the verdicts. Each project's headline times come only from its jobs on the most common machine among them.", "", "| Filesystem | Jobs judged | Headline jobs | Headline machine | Other machines | CPU steal (%) | Load at start |", "| --- | ---: | ---: | --- | --- | --- | --- |");
for (const s of sampleNotes) {
  md.push(`| ${s.env} | ${s.judged} | ${s.headline} | ${s.machine} | ${s.others.join("<br>") || "none"} | ${s.steal.join(", ") || "n/a"} | ${s.loadStart.join(", ") || "n/a"} |`);
}
mkdirSync(opts.out, { recursive: true });
writeFileSync(join(opts.out, "verdicts.md"), `${md.join("\n")}\n`);
writeFileSync(join(opts.out, "verdicts.json"), `${JSON.stringify({ builds: buildOrder, samples: sampleNotes, verdicts: all }, null, 2)}\n`);
console.log(`wrote ${join(opts.out, "verdicts.md")} and verdicts.json`);

if (opts.report) {
  const script = join(dirname(fileURLToPath(import.meta.url)), "bench-report.mjs");
  const args = [script, "--out", opts.report, ...reportArgs.baselines.flatMap((b) => ["--baseline", b]), ...reportArgs.envs];
  if (opts.baseline) {
    // The report's regression verdicts are the jobs' verdicts for the head against the baseline,
    // not a comparison of headline rows that may come from different jobs.
    const head = opts.head ?? buildOrder[0];
    const oriented = all.flatMap((v) => {
      if (v.build === head && v.against === opts.baseline) return [v];
      if (v.build === opts.baseline && v.against === head) {
        const verdict = v.verdict === "slower" ? "faster" : v.verdict === "faster" ? "slower" : v.verdict;
        return [{ ...v, build: head, against: opts.baseline, verdict, slower: v.faster, faster: v.slower, delta: 1 / (1 + v.delta) - 1, headMean: v.baseMean, baseMean: v.headMean }];
      }
      return [];
    });
    const file = join(opts.out, "report-verdicts.json");
    writeFileSync(file, `${JSON.stringify(oriented, null, 2)}\n`);
    args.push("--verdicts", file);
  }
  execFileSync(process.execPath, args, { stdio: "inherit" });
}

const head = opts.head ?? buildOrder?.[0];
// A pair is judged with its first build in --build order as `build`, so the head is slower either
// as `build` of a slower case or as `against` of a faster one.
const headSlower = all.filter((v) => (v.build === head && v.verdict === "slower") || (v.against === head && v.verdict === "faster"));
for (const v of slower) {
  console.log(`slower: ${v.env} ${v.repo} ${v.scenario} ${v.tool}: ${name(v.build)} against ${name(v.against)} ${pct(v.delta)} (${v.slower}/${v.samples} jobs)`);
}
if (opts.gate && headSlower.length > 0) {
  console.error(`${headSlower.length} cases where ${name(head)} is confirmed slower than another build.`);
  process.exit(1);
}
