#!/usr/bin/env node
// Turns the results directories of one or more `scripts/bench.sh` runs into Markdown tables.
//
//   node scripts/bench-report.mjs --out benchmarks/benchmark_<YYYY-MM-DD>_<HHMM> \
//     [--readme README.md] [--commit-note "<text>"] [--baseline "<label>=<results-dir>"]... "<label>=<results-dir>"...
//
// Each positional argument is one filesystem: a label such as "Linux XFS (reflink=1)" and the
// `results/` directory bench.sh wrote for it. A `--baseline` with the same label adds the
// npm-reflink rows of another build, such as the previous release, for a regression table.
// `--commit-note` adds text after the commit in the README intro, such as which rows another build
// timed. `--verdicts <file>` takes the regression verdicts from scripts/bench-aggregate.mjs, which
// judges the builds within each of several sample jobs, instead of comparing the two directories'
// timings, which may come from different jobs.
//
// Writes:
// - `<out>.md`: every table. The part between `<!-- NOTES:START -->` and `<!-- NOTES:END -->`
//   is hand-written and kept when the file already exists.
// - `<out>.json`: the parsed numbers behind the tables.
// - `<out>.html`: an interactive page of every number in `<out>.json`, from the template
//   `scripts/bench-report.html`.
// - With `--readme`: the summary tables between `<!-- BENCH:START -->` and `<!-- BENCH:END -->`.
//
// `node scripts/bench-report.mjs --html <out>.json` rewrites only `<out>.html`, for example after a
// change to the template.

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, relative, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const REPOS = ["typescript", "t3", "vscode", "gutenberg"];
const SCENARIOS = ["cold", "cold-nolock", "warm-worktree", "warm-nolock", "repeat", "update"];
const TOOLS = ["npm-ci", "npm-install", "pnpm", "bun", "npm-reflink", "npm-reflink-install"];
const HOOKED = ["npm-reflink", "npm-reflink-install"];

const SCENARIO_TITLES = {
  cold: "Cold install with a lockfile",
  "cold-nolock": "Cold install without a lockfile",
  "warm-worktree": "Fresh worktree, warm cache",
  "warm-nolock": "Warm cache, no lockfile",
  repeat: "Install again, nothing changed",
  update: "Add dependencies to an installed project",
};
const SCENARIO_CASES = {
  cold: "CI without a cache",
  "cold-nolock": "a new project",
  "warm-worktree": "a new clone or worktree on a developer machine",
  "warm-nolock": "regenerating the lockfile",
  repeat: "running install again",
  update: "new dependencies in `package.json`, then `npm install`",
};
// Which npm command each README table compares: what people type in that situation. CI runs
// `npm ci` from a cold cache; on a developer machine it's `npm install`. With a lockfile both
// take the Fast-Path Install, and the full report has both.
const NPM_FOR = (scenario) =>
  scenario === "cold"
    ? { npm: "npm-ci", hooked: "npm-reflink", verb: "ci" }
    : { npm: "npm-install", hooked: "npm-reflink-install", verb: "install" };

function usage(message) {
  if (message) console.error(`error: ${message}`);
  console.error(
    'usage: node scripts/bench-report.mjs --out <path-without-extension> [--readme README.md] [--commit-note "<text>"] [--baseline "<label>=<dir>"]... "<label>=<dir>"...\n       node scripts/bench-report.mjs --html <out>.json',
  );
  process.exit(1);
}

function parseArgs(argv) {
  const opts = { envs: [], baselines: [], out: null, readme: null, commitNote: null, verdicts: null };
  // The last `=` splits, so a label such as "Linux XFS (reflink=1)" keeps its own.
  const pair = (s) => {
    const i = s.lastIndexOf("=");
    if (i <= 0) usage(`expected <label>=<dir>, got ${s}`);
    return { label: s.slice(0, i), dir: s.slice(i + 1) };
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--out") opts.out = argv[++i];
    else if (a === "--readme") opts.readme = argv[++i];
    else if (a === "--commit-note") opts.commitNote = argv[++i];
    else if (a === "--verdicts") opts.verdicts = argv[++i];
    else if (a === "--baseline") opts.baselines.push(pair(argv[++i] ?? ""));
    else if (a === "-h" || a === "--help") usage();
    else if (a.startsWith("--")) usage(`unknown option ${a}`);
    else opts.envs.push(pair(a));
  }
  if (!opts.out) usage("--out is required");
  if (opts.envs.length === 0) usage("give at least one <label>=<results-dir>");
  return opts;
}

// --- Reading one results directory -------------------------------------------------------------

function readTiming(file) {
  let r;
  try {
    r = JSON.parse(readFileSync(file, "utf8")).results[0];
  } catch (err) {
    // hyperfine writes the file as it goes, so a run in progress leaves it incomplete.
    console.error(`warning: skipping ${file}: ${err.message}`);
    return null;
  }
  const s = r.summary?.time_wall_clock ?? r;
  const mem = r.summary?.memory_peak_resident;
  return {
    mean: s.mean,
    stddev: s.stddev ?? null,
    median: s.median ?? null,
    min: s.min,
    max: s.max,
    runs: s.count ?? r.times?.length ?? null,
    peakRssMiB: mem?.unit === "byte" ? Math.round(mem.max / 2 ** 20) : null,
  };
}

// The last `fast-path status=` line of a `NPM_REFLINK_DEBUG=1` probe, or the first fallback line.
function readPath(file) {
  const lines = readFileSync(file, "utf8").split("\n");
  const status = lines.filter((l) => l.includes("fast-path status=")).pop();
  if (status) {
    const m = status.match(/status=(\S+)(?: reason="((?:[^"\\]|\\.)*)")?/);
    return m[2] ? `${m[1]}: ${m[2].replace(/\\"/g, '"')}` : m[1];
  }
  const fallback = lines.find((l) => l.includes("fallback:"));
  if (fallback) return `fallback: ${fallback.split("fallback:")[1].trim()}`;
  return "no hook output";
}

// The cold probe's mirror timeline (see bench.sh `report_cold_timeline`): its first line is the
// probe's own start and end, then one line per response. Times are epoch milliseconds.
function readMirrorTimeline(file) {
  const lines = readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
  const probe = lines.find((l) => l.kind === "probe");
  const responses = lines.filter((l) => l.kind !== "probe" && typeof l.done === "number");
  if (!probe || responses.length === 0) return null;
  // Only responses that sent a body through the bandwidth limiter (`sent`) move the last byte or
  // count as downloaded tarballs; 304s, replay misses and HEADs still count as requests.
  const bodies = responses.filter((r) => typeof r.sent === "number");
  const first = Math.min(...responses.map((r) => r.arrived));
  const lastDone = Math.max(...responses.map((r) => r.done));
  return {
    start: probe.start,
    end: probe.end,
    first,
    // No last byte without a body; `lastDone` still bounds the concurrency window.
    last: bodies.length ? Math.max(...bodies.map((r) => r.done)) : null,
    lastDone,
    requests: responses.length,
    tarballs: bodies.filter((r) => r.kind === "tarball").length,
    bytes: responses.reduce((sum, r) => sum + r.bytes, 0),
    // Request-milliseconds between a request's arrival and its last byte.
    inFlightMs: responses.reduce((sum, r) => sum + (r.done - r.arrived), 0),
  };
}

// The hook's `timeline` lines and the last Fast-Path phase times in a cold probe's path log.
function readHookTimeline(file) {
  const out = {};
  for (const line of readFileSync(file, "utf8").split("\n")) {
    const fields = (l) => Object.fromEntries([...l.matchAll(/(\w+)=(\d+(?:\.\d+)?)/g)].map((m) => [m[1], Number(m[2])]));
    // A later prefetch round (after `sha1-` entries) keeps the first round's start.
    if (line.includes("hook timeline prefetch ")) out.prefetch = { ...fields(line), start: out.prefetch?.start ?? fields(line).start };
    else if (line.includes("hook timeline fast-path ")) {
      out.fastPath = { ...fields(line), status: line.match(/ status=(\S+)/)?.[1] };
    } else if (line.includes("hook timeline fallback=")) out.fallback = fields(line).fallback;
    else if (line.includes("hook timeline exit=")) out.exit = fields(line).exit;
    else if (line.includes("fast-path status=done ")) out.phases = fields(line.replace(/ms\b/g, ""));
  }
  return out.prefetch || out.fastPath ? out : null;
}

function readResults(dir) {
  if (!existsSync(dir)) usage(`no such directory: ${dir}`);
  const files = readdirSync(dir);
  const meta = existsSync(join(dir, "run-meta.json"))
    ? JSON.parse(readFileSync(join(dir, "run-meta.json"), "utf8"))
    : null;
  const timings = {};
  const paths = {};
  const disk = {};
  const coldTimeline = {};
  for (const repo of REPOS) {
    for (const scenario of SCENARIOS) {
      for (const tool of TOOLS) {
        const base = `${repo}-${scenario}-${tool}`;
        const timing = files.includes(`${base}.json`) ? readTiming(join(dir, `${base}.json`)) : null;
        if (timing) ((timings[repo] ??= {})[scenario] ??= {})[tool] = timing;
        if (files.includes(`${base}-path.log`)) {
          ((paths[repo] ??= {})[scenario] ??= {})[tool] = readPath(join(dir, `${base}-path.log`));
        }
        if (scenario === "cold" && files.includes(`${base}-timeline.ndjson`)) {
          const mirror = readMirrorTimeline(join(dir, `${base}-timeline.ndjson`));
          const hook = files.includes(`${base}-path.log`) ? readHookTimeline(join(dir, `${base}-path.log`)) : null;
          if (mirror) (coldTimeline[repo] ??= {})[tool] = { mirror, hook };
        }
      }
    }
    if (files.includes(`${repo}-disk.tsv`)) {
      for (const line of readFileSync(join(dir, `${repo}-disk.tsv`), "utf8").split("\n")) {
        const [tool, du, df] = line.split("\t");
        if (tool) (disk[repo] ??= {})[tool] = { duMiB: Number(du), dfMiB: Number(df) };
      }
    }
  }
  return { meta, timings, paths, disk, coldTimeline };
}

// --- Formatting ---------------------------------------------------------------------------------

const code = (s) => `\`${s}\``;
const secs = (t) => (t ? t.mean.toFixed(3) : "–");
const secsMedian = (t) => (t ? (t.median ?? t.mean).toFixed(3) : "–");
const secsSd = (t) => (t ? `${t.mean.toFixed(3)} ± ${(t.stddev ?? 0).toFixed(3)}` : "–");
const mib = (v) => (v == null || Number.isNaN(v) ? "–" : v >= 100 ? v.toFixed(0) : v.toFixed(1));

function table(header, rows, align) {
  const out = [`| ${header.join(" | ")} |`, `| ${align.join(" | ")} |`];
  for (const r of rows) out.push(`| ${r.join(" | ")} |`);
  return out.join("\n");
}

// Bolds the lowest of the numeric cells; equal-to-the-millisecond ties all get bold.
function boldMin(cells, values) {
  const nums = values.filter((v) => typeof v === "number");
  if (nums.length < 2) return cells;
  const min = Math.min(...nums);
  return cells.map((c, i) => (typeof values[i] === "number" && values[i].toFixed(3) === min.toFixed(3) ? `**${c}**` : c));
}

function versionOf(envs, key) {
  const set = [...new Set(envs.map((e) => e.meta?.versions?.[key]).filter(Boolean))];
  return set.length ? set.join(" / ") : "?";
}

function toolLabel(tool, envs, withVersion = true) {
  const v = (k) => (withVersion ? ` ${versionOf(envs, k)}` : "");
  return {
    "npm-ci": `npm ci${v("npm")}`,
    "npm-install": `npm install${v("npm")}`,
    pnpm: `pnpm${v("pnpm")}`,
    bun: `bun${v("bun")}`,
    "npm-reflink": "npm ci + npm-reflink",
    "npm-reflink-install": "npm install + npm-reflink",
  }[tool];
}

const shortCommit = (envs) =>
  [...new Set(envs.map((e) => e.meta?.npmReflinkCommit?.slice(0, 7)).filter(Boolean))].join(" / ") || "?";

function machinesTable(envs) {
  const row = (name, f) => [name, ...envs.map((e) => f(e.meta) ?? "?")];
  const rows = [
    // bench-aggregate.mjs sets hostsByProject when projects' headline rows come from different
    // machines.
    row("Host", (m) =>
      m &&
      (m.hostsByProject
        ? Object.entries(m.hostsByProject).map(([repo, host]) => `${code(repo)}: ${host}`).join("<br>")
        : `${m.host.cpu}, ${m.host.cores} cores, ${m.host.memoryGiB} GiB`),
    ),
    row("OS", (m) => m && `${m.host.os} (${m.host.arch})`),
    row("node", (m) => m?.versions.node),
    row("npm", (m) => m?.versions.npm),
    row("pnpm", (m) => m?.versions.pnpm),
    row("bun", (m) => m?.versions.bun),
    row("hyperfine", (m) => m?.versions.hyperfine),
    row("npm-reflink", (m) => m && `${code(m.npmReflinkCommit.slice(0, 7))}${m.npmReflinkTreeDirty ? " (uncommitted changes)" : ""}`),
    row("Registry", (m) =>
      m && (m.registry.mode === "mirror" ? `mirror, ${m.registry.rttMs} ms RTT, ${m.registry.bandwidthMbit} Mbit/s` : "live registry.npmjs.org"),
    ),
    row("Started", (m) => m?.started?.replace(/\.\d+Z$/, "Z")),
  ];
  return table(["", ...envs.map((e) => e.label)], rows, ["---", ...envs.map(() => "---")]);
}

function timeTables(envs) {
  const out = [];
  for (const repo of REPOS) {
    const have = envs.filter((e) => e.timings[repo]);
    if (have.length === 0) continue;
    out.push(`### ${code(repo)}\n`);
    const rows = [];
    for (const scenario of SCENARIOS) {
      for (const e of have) {
        const t = e.timings[repo][scenario];
        if (!t) continue;
        const values = TOOLS.map((tool) => t[tool]?.mean);
        rows.push([code(scenario), e.label, ...boldMin(TOOLS.map((tool) => secsSd(t[tool])), values)]);
      }
    }
    out.push(
      table(["Scenario", "Filesystem", ...TOOLS.map((t) => toolLabel(t, envs))], rows, ["---", "---", ...TOOLS.map(() => "---:")]),
      "",
    );
  }
  return out.join("\n");
}

function diskTable(envs) {
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      const d = e.disk[repo] ?? (e.timings[repo] ? {} : null);
      if (!d) continue;
      const values = TOOLS.map((t) => d[t]?.dfMiB);
      rows.push([
        code(repo),
        e.label,
        ...boldMin(TOOLS.map((t) => (d[t] ? `${mib(d[t].duMiB)} / ${mib(d[t].dfMiB)}` : "–")), values),
      ]);
    }
  }
  return table(["Project", "Filesystem", ...TOOLS.map((t) => toolLabel(t, envs, false))], rows, ["---", "---", ...TOOLS.map(() => "---:")]);
}

function pathTable(envs) {
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      const p = e.paths[repo];
      if (!p) continue;
      // The status goes in a code span; a fallback reason stays plain text, since it quotes
      // names in backticks of its own.
      const cell = (scenario, tool) => {
        const s = p[scenario]?.[tool];
        if (!s) return "–";
        const [status, ...reason] = s.split(": ");
        const text = reason.join(": ").replace(/\|/g, "\\|");
        return text ? `${code(status)}: ${text}` : code(status);
      };
      rows.push([
        code(repo),
        e.label,
        cell("cold", "npm-reflink"),
        cell("warm-worktree", "npm-reflink"),
        cell("repeat", "npm-reflink-install"),
        cell("update", "npm-reflink-install"),
      ]);
    }
  }
  return table(
    ["Project", "Filesystem", "`cold` (`npm ci`)", "`warm-worktree` (`npm ci`)", "`repeat` (`npm install`)", "`update` (`npm install`)"],
    rows,
    ["---", "---", "---", "---", "---", "---"],
  );
}

// Where each tool's cold probe spent its time, from the mirror's side: when the first request
// arrived and the last byte left, how much of that window the emulated link was idle, and the
// mean number of requests in flight. Seconds from the probe's start.
const s1 = (ms) => (ms == null || Number.isNaN(ms) ? "–" : (ms / 1000).toFixed(2));
function coldTimelineTable(envs) {
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      const byTool = e.coldTimeline[repo];
      if (!byTool) continue;
      const bytesPerMs = e.meta?.registry?.bandwidthMbit > 0 ? (e.meta.registry.bandwidthMbit * 1e6) / 8 / 1000 : null;
      for (const tool of TOOLS) {
        const m = byTool[tool]?.mirror;
        if (!m) continue;
        const window = m.last == null ? null : m.last - m.first;
        // Whole-millisecond stamps can make a window zero; its ratios are then unavailable.
        const idle = bytesPerMs && window > 0 ? Math.max(0, window - m.bytes / bytesPerMs) : null;
        const span = m.lastDone - m.first;
        rows.push([
          code(repo),
          e.label,
          toolLabel(tool, envs, false),
          s1(m.end - m.start),
          s1(m.first - m.start),
          s1(m.last == null ? null : m.last - m.start),
          s1(m.last == null ? null : m.end - m.last),
          `${m.tarballs} / ${mib(m.bytes / 2 ** 20)}`,
          idle == null ? "–" : `${s1(idle)} (${Math.round((idle / window) * 100)}%)`,
          span > 0 ? (m.inFlightMs / span).toFixed(1) : "–",
        ]);
      }
    }
  }
  if (rows.length === 0) return "";
  return table(
    ["Project", "Filesystem", "Tool", "Total", "First request", "Last byte", "After last byte", "Tarballs / MiB", "Link idle", "In flight"],
    rows,
    ["---", "---", "---", "---:", "---:", "---:", "---:", "---:", "---:", "---:"],
  );
}

// npm-reflink's cold probe after its last byte: how long the Package Store took to receive the
// last download, the final Fast-Path run and its Materialization, and npm from then to its exit.
// Seconds; the columns come from the hook's `timeline` lines and the Fast-Path status line.
function coldTailTable(envs) {
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      for (const tool of HOOKED) {
        const t = e.coldTimeline[repo]?.[tool];
        const h = t?.hook;
        if (!h?.prefetch) continue;
        // As the hook saw it; the mirror's own last byte if no download ended in the hook.
        const lastByte = h.prefetch.last_byte || t.mirror?.last;
        // The tail is the Fast-Path run that installed: one that answered `done` after the last
        // prefetch round, with no fallback to npm. A fallback, or a Git session that finishes in
        // its own long-running process, leaves those columns blank.
        const final = h.fastPath;
        const installed =
          !h.fallback && final?.status === "done" && final.start >= h.prefetch.settled && h.phases ? final : null;
        const outcome = h.fallback ? "fallback" : installed ? "done" : "not timed";
        rows.push([
          code(repo),
          e.label,
          toolLabel(tool, envs, false),
          outcome,
          s1(h.prefetch.start - t.mirror.start),
          s1(lastByte ? h.prefetch.last_stored - lastByte : null),
          s1(installed ? installed.start - h.prefetch.settled : null),
          s1(installed ? installed.end - installed.start : null),
          s1(installed ? h.phases.materialize : null),
          s1(installed && h.exit ? h.exit - installed.end : null),
        ]);
      }
    }
  }
  if (rows.length === 0) return "";
  return table(
    ["Project", "Filesystem", "Tool", "Outcome", "Prefetch starts", "Stored after last byte", "Gap to Fast-Path", "Fast-Path run", "Materialization", "npm after Fast-Path"],
    rows,
    ["---", "---", "---", "---", "---:", "---:", "---:", "---:", "---:", "---:"],
  );
}

// A build is slower when its mean is more than 3% above the baseline's and the two ranges of
// samples don't overlap, so the gap is larger than the run-to-run spread.
function compare(base, head) {
  const delta = (head.mean - base.mean) / base.mean;
  const verdict = delta > 0.03 && head.min > base.max ? "slower" : delta < -0.03 && head.max < base.min ? "faster" : "same";
  return { delta, verdict };
}

// With `verdicts` (from --verdicts), each case's verdict is the sample jobs' majority, and a case
// no job timed with both builds is "n/a".
function regressionTable(envs, baselines, baseLabel, verdicts) {
  const rows = [];
  const regressions = [];
  for (const e of envs) {
    const b = baselines.find((x) => x.label === e.label);
    if (!b) continue;
    for (const repo of REPOS) {
      for (const scenario of SCENARIOS) {
        for (const tool of HOOKED) {
          const base = b.timings[repo]?.[scenario]?.[tool];
          const head = e.timings[repo]?.[scenario]?.[tool];
          if (!base || !head) continue;
          let { delta, verdict } = compare(base, head);
          let verdictCell = verdict;
          // The regression's times and change: these rows' own, or with --verdicts those of the job
          // with the median change among the jobs that timed both builds.
          let [baseRef, headRef] = [base, head];
          if (verdicts) {
            const v = verdicts.find((x) => x.env === e.label && x.repo === repo && x.scenario === scenario && x.tool === tool);
            verdict = v ? v.verdict : "n/a";
            verdictCell = v ? `${v.verdict} (${v.verdict === "faster" ? v.faster : v.slower}/${v.samples} jobs)` : "n/a";
            if (v) {
              delta = v.delta;
              [baseRef, headRef] = [{ mean: v.baseMean }, { mean: v.headMean }];
            }
          }
          const pct = `${delta >= 0 ? "+" : ""}${(delta * 100).toFixed(1)}%`;
          rows.push([e.label, code(repo), code(scenario), toolLabel(tool, envs), secsSd(base), secsSd(head), verdict === "slower" ? `**${pct}**` : pct, verdictCell]);
          if (verdict === "slower") regressions.push({ env: e.label, repo, scenario, tool, base: baseRef, head: headRef, delta });
        }
      }
    }
  }
  if (rows.length === 0) return { text: "", regressions };
  const text = table(
    ["Filesystem", "Project", "Scenario", "Tool", baseLabel, shortCommit(envs), "Change", "Verdict"],
    rows,
    ["---", "---", "---", "---", "---:", "---:", "---:", "---"],
  );
  return { text, regressions };
}

// --- README summary -----------------------------------------------------------------------------

function readmeScenarioTable(envs, scenario) {
  const { npm, hooked } = NPM_FOR(scenario);
  const tools = [npm, "pnpm", "bun", hooked];
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      const t = e.timings[repo]?.[scenario];
      if (!t) continue;
      // Medians: one filesystem stall in a few runs moves a mean, not a median. The full report
      // keeps mean ± σ, so stalls stay visible there.
      const values = tools.map((tool) => t[tool]?.median ?? t[tool]?.mean);
      rows.push([code(repo), e.label, ...boldMin(tools.map((tool) => secsMedian(t[tool])), values)]);
    }
  }
  const header = ["Project", "Filesystem", ...tools.map((t) => toolLabel(t, envs).replace(" + npm-reflink", " + **npm-reflink**"))];
  return table(header, rows, ["---", "---", ...tools.map(() => "---:")]);
}

function readmeDiskTable(envs) {
  const tools = ["npm-install", "pnpm", "bun", "npm-reflink-install"];
  const rows = [];
  for (const repo of REPOS) {
    for (const e of envs) {
      // A repo that ran but has no disk row (its pass stopped early) shows dashes, not nothing.
      const d = e.disk[repo] ?? (e.timings[repo] ? {} : null);
      if (!d) continue;
      const values = tools.map((t) => d[t]?.dfMiB);
      rows.push([code(repo), e.label, ...boldMin(tools.map((t) => mib(d[t]?.dfMiB)), values)]);
    }
  }
  return table(["Project", "Filesystem", ...tools.map((t) => toolLabel(t, envs))], rows, ["---", "---", ...tools.map(() => "---:")]);
}

// Where the installs fetched from, from each run's metadata: one sentence when every filesystem
// used the same registry, otherwise a pointer to the report's machines table.
function registrySentence(envs) {
  const kinds = new Set(envs.map((e) => {
    const r = e.meta?.registry;
    if (!r) return "unknown";
    return r.mode === "mirror" ? `mirror ${r.rttMs} ${r.bandwidthMbit}` : "live";
  }));
  if (kinds.size !== 1) return "The registry differs between filesystems; the full report lists it per machine.";
  const [kind] = kinds;
  if (kind === "live") return "Every install fetches from the live registry.npmjs.org.";
  if (kind === "unknown") return "";
  const r = envs[0].meta.registry;
  return `Every install fetches from a recorded registry mirror over an emulated ${r.rttMs} ms, ${r.bandwidthMbit} Mbit/s link.`;
}

function readmeSection(envs, mdPath, readmePath) {
  const link = relative(dirname(readmePath), mdPath).split("\\").join("/");
  const versions = `npm ${versionOf(envs, "npm")}, pnpm ${versionOf(envs, "pnpm")}, bun ${versionOf(envs, "bun")}, node ${versionOf(envs, "node")}`;
  const parts = [
    `Median seconds over several runs, lower is better, fastest in **bold**; a dash means the run failed or wasn't measured. npm-reflink speeds up \`npm install\` and \`npm ci\` alike: these tables use \`npm install\`, except the cold one, which uses \`npm ci\` as CI does; the full report has both. npm-reflink at ${code(shortCommit(envs))}${opts.commitNote ? ` ${opts.commitNote}` : ""}; ${versions}.${registrySentence(envs) ? ` ${registrySentence(envs)}` : ""} Full tables, all six scenarios and the machines: [${basename(mdPath)}](${link}).`,
    "",
    `**${SCENARIO_TITLES["warm-worktree"]}** (${SCENARIO_CASES["warm-worktree"]})`,
    "",
    readmeScenarioTable(envs, "warm-worktree"),
    "",
    `**New disk per worktree, MiB** (\`df\` delta for one fresh worktree with a warm cache)`,
    "",
    readmeDiskTable(envs),
  ];
  for (const scenario of ["cold", "repeat", "update", "cold-nolock"]) {
    parts.push(
      "",
      `<details><summary><b>${SCENARIO_TITLES[scenario]}</b> (${SCENARIO_CASES[scenario]})</summary>`,
      "",
      readmeScenarioTable(envs, scenario),
      "",
      "</details>",
    );
  }
  return parts.join("\n");
}

function replaceBetween(text, start, end, body, file) {
  const i = text.indexOf(start);
  const j = text.indexOf(end);
  if (i < 0 || j < i) throw new Error(`${file} has no ${start} ... ${end} markers`);
  return `${text.slice(0, i + start.length)}\n${body}\n${text.slice(j)}`;
}

// --- Main ---------------------------------------------------------------------------------------

// The JSON goes into a <script>, so escape "<" to keep "</script>" in a string from closing it.
function writeHtml(jsonPath) {
  const template = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "bench-report.html"), "utf8");
  const data = JSON.stringify(JSON.parse(readFileSync(jsonPath, "utf8"))).replace(/</g, "\\u003c");
  const htmlPath = jsonPath.replace(/\.json$/, ".html");
  writeFileSync(htmlPath, template.replace("/*DATA*/null", () => data));
  return htmlPath;
}

if (process.argv[2] === "--html") {
  if (!process.argv[3]?.endsWith(".json")) usage("--html takes a <out>.json file");
  console.log(`wrote ${writeHtml(process.argv[3])}`);
  process.exit(0);
}

const opts = parseArgs(process.argv.slice(2));
const envs = opts.envs.map(({ label, dir }) => ({ label, ...readResults(dir) }));
const baselines = opts.baselines.map(({ label, dir }) => ({ label, ...readResults(dir) }));
const baseLabel =
  [...new Set(baselines.map((b) => b.meta?.displayName ?? b.meta?.versions?.npmReflink?.replace(/^npm-reflink /, "v")).filter(Boolean))].join(" / ") ||
  "baseline";

const mdPath = `${opts.out}.md`;
const NOTES_START = "<!-- NOTES:START -->";
const NOTES_END = "<!-- NOTES:END -->";
let notes = "Write what to take from this run here.";
if (existsSync(mdPath)) {
  const old = readFileSync(mdPath, "utf8");
  const i = old.indexOf(NOTES_START);
  const j = old.indexOf(NOTES_END);
  if (i >= 0 && j > i) notes = old.slice(i + NOTES_START.length, j).trim();
}

const verdicts = opts.verdicts ? JSON.parse(readFileSync(opts.verdicts, "utf8")) : null;
const { text: regressionText, regressions } = regressionTable(envs, baselines, baseLabel, verdicts);
// benchmark_2026-12-05_1850 -> "2026-12-05 18:50"
const stamp = basename(opts.out)
  .replace(/^benchmark_/, "")
  .replace(/^(\d{4}-\d{2}-\d{2})_(\d{2})(\d{2})(.*)$/, "$1 $2:$3$4");
const md = [
  `# Benchmark, ${stamp}`,
  "",
  `Generated by \`scripts/bench-report.mjs\` from \`scripts/bench.sh\` results. Cells are hyperfine means ± σ in seconds; the fastest tool per row is in **bold**. A dash means the tool can't run that scenario: \`npm ci\` needs a lockfile that matches \`package.json\`. [docs/benchmarks.md](../docs/benchmarks.md) explains the scenarios and the method. The numbers are in [${basename(opts.out)}.json](${basename(opts.out)}.json).`,
  "",
  NOTES_START,
  notes,
  NOTES_END,
  "",
  "## Machines",
  "",
  machinesTable(envs),
  "",
  "## Install time",
  "",
  timeTables(envs),
  "## Disk per worktree",
  "",
  "`du` of `node_modules` / `df` delta, in MiB, for one fresh worktree with a warm cache or store. The `df` delta is the new disk the install really used.",
  "",
  diskTable(envs),
  "",
  "## Fast-Path Install status",
  "",
  "The last `fast-path status=` line of each `NPM_REFLINK_DEBUG=1` probe.",
  "",
  pathTable(envs),
  "",
];
const coldTimeline = coldTimelineTable(envs);
if (coldTimeline) {
  md.push(
    "## Cold timeline",
    "",
    "One more `cold` install of each tool after its timed runs, from an empty cache, as the registry mirror saw it. Seconds from the install's start. *Link idle* is the part of the time from the first request to the last byte in which the emulated link sent nothing. *Last byte* and *Tarballs* count only responses that sent a body, not 304s or replay misses. *In flight* is the mean number of open requests, of any kind, from the first request to the last response.",
    "",
    coldTimeline,
    "",
  );
  const tail = coldTailTable(envs);
  if (tail) {
    md.push(
      "npm-reflink's own milestones in the same probe, from its `NPM_REFLINK_DEBUG=1` log. *Prefetch starts* is seconds from the install's start; the rest are durations. *Stored after last byte* is how long the Package Store took to receive the last download after its last byte arrived. The last four columns come from the Fast-Path run that installed, after the last prefetch round; they stay blank when the probe fell back to npm (*Outcome* `fallback`) or finished another way (`not timed`), such as in a Git session.",
      "",
      tail,
      "",
    );
  }
}
if (regressionText) {
  md.push(
    `## Against ${baseLabel}`,
    "",
    verdicts
      ? `npm-reflink ${baseLabel} timed in the same sample jobs as this build, in interleaved rounds of random order. The times are the quietest job's; the change is that of the job with the median change among those that timed both builds. *slower* is the verdict of the jobs: in most jobs that timed both builds, the mean grew by more than 3% and every run was slower than every ${baseLabel} run. *faster* is the reverse, and *n/a* means no job timed both.`
      : `npm-reflink ${baseLabel} timed ${envs.every((e) => e.meta?.interleaved) ? "in the same pass as this build, in interleaved rounds of random order" : "in the same scratch directory, against the same mirror, right after this build"}. *slower* means the mean grew by more than 3% and every sample was slower than every ${baseLabel} sample; *faster* is the reverse.`,
    "",
    regressionText,
    "",
  );
}
writeFileSync(mdPath, md.join("\n"));

// The numbers behind the tables, kept small enough to commit: no Fast-Path status lines (the
// Markdown has them), values rounded to the tables' precision, one line per environment.
const lean = ({ label, meta, timings, disk }) => ({ label, meta, timings, disk });
const round = (_key, v) => (typeof v === "number" && !Number.isInteger(v) ? Math.round(v * 1000) / 1000 : v);
const json = {
  generated: new Date().toISOString(),
  environments: envs.map(lean),
  baselines: baselines.map(lean),
  regressions: regressions.map((r) => ({ env: r.env, repo: r.repo, scenario: r.scenario, tool: r.tool, baseMean: r.base.mean, headMean: r.head.mean, delta: r.delta })),
};
const line = (v) => JSON.stringify(v, round);
const list = (items) => `[\n${items.map((v) => `    ${line(v)}`).join(",\n")}\n  ]`;
writeFileSync(
  `${opts.out}.json`,
  `{\n  "generated": ${line(json.generated)},\n  "environments": ${list(json.environments)},\n  "baselines": ${list(json.baselines)},\n  "regressions": ${list(json.regressions)}\n}\n`,
);

if (opts.readme) {
  const text = readFileSync(opts.readme, "utf8");
  writeFileSync(opts.readme, replaceBetween(text, "<!-- BENCH:START -->", "<!-- BENCH:END -->", readmeSection(envs, mdPath, opts.readme), opts.readme));
}

writeHtml(`${opts.out}.json`);

console.log(`wrote ${mdPath}, ${opts.out}.json and ${opts.out}.html${opts.readme ? ` and updated ${opts.readme}` : ""}`);
if (regressions.length) {
  console.log(`${regressions.length} slower than ${baseLabel}:`);
  for (const r of regressions) {
    console.log(`  ${r.env} ${r.repo} ${r.scenario} ${r.tool}: ${r.base.mean.toFixed(3)} -> ${r.head.mean.toFixed(3)} s (+${(r.delta * 100).toFixed(1)}%)`);
  }
}
