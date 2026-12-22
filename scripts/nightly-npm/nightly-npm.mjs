#!/usr/bin/env node
// Picks the npm versions .github/workflows/nightly-npm.yml tests, and reports the result as one
// GitHub issue per npm version. docs/agents/testing.md describes the behaviour.
//
//   nightly-npm.mjs plan                    writes `npm` and `plan` to $GITHUB_OUTPUT
//   nightly-npm.mjs report <artifacts-dir>  opens, updates and closes issues
//
// Artifacts hold output of the code under test, so `report` treats them as text and runs nothing
// from them.
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

// The npm versions docs/platforms.md lists as supported. The test compares the two.
export const SUPPORTED_MAJORS = [10, 11, 12];
export const MINIMUM_VERSION = "10.8.0";
const WORKFLOW = "nightly-npm.yml";
const BOT = "github-actions[bot]";
const LABELS = ["bug", "needs-triage"];
const MAX_LISTED_FAILURES = 100;

// ---- npm versions ----

function parse(version) {
  const m = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/.exec(version);
  return m && { nums: [+m[1], +m[2], +m[3]], pre: m[4] ? m[4].split(".") : [] };
}

const major = (version) => parse(version).nums[0];

export function compareVersions(a, b) {
  const [x, y] = [parse(a), parse(b)];
  for (let i = 0; i < 3; i++) {
    if (x.nums[i] !== y.nums[i]) return x.nums[i] - y.nums[i];
  }
  if (!x.pre.length || !y.pre.length) return y.pre.length - x.pre.length;
  for (let i = 0; i < Math.max(x.pre.length, y.pre.length); i++) {
    const [p, q] = [x.pre[i], y.pre[i]];
    if (p === q) continue;
    if (p === undefined) return -1;
    if (q === undefined) return 1;
    const [pn, qn] = [/^\d+$/.test(p), /^\d+$/.test(q)];
    if (pn && qn) return p - q;
    if (pn !== qn) return pn ? -1 : 1;
    return p < q ? -1 : 1;
  }
  return 0;
}

// npm-reflink leaves these versions unchanged, so their failures are not bugs.
const isBelowMinimum = (version) => compareVersions(version, MINIMUM_VERSION) < 0;

// Also true for a stable version that npm has published under `next-*` but not yet made `latest`.
export const isPrerelease = (version, latest) =>
  parse(version).pre.length > 0 || compareVersions(version, latest) > 0;

// The versions a night tests: `latest`, the newest release of every other supported major, each
// `next-*` tag that isn't behind its major's newest release and, with `oldest`, the minimum version
// and the newest patch of each later major's first minor.
export function selectVersions({ versions, distTags, oldest }) {
  const latest = distTags.latest;
  const stable = versions
    .filter((v) => parse(v) && !parse(v).pre.length)
    .sort(compareVersions);
  const newestOf = (m) =>
    m === major(latest) ? latest : stable.findLast((v) => major(v) === m);

  const picked = new Set([latest]);
  for (const m of SUPPORTED_MAJORS) {
    picked.add(newestOf(m));
    if (oldest && m === major(MINIMUM_VERSION)) {
      picked.add(MINIMUM_VERSION);
    } else if (oldest) {
      const ofMajor = stable.filter((v) => major(v) === m);
      const firstMinor = ofMajor.length && parse(ofMajor[0]).nums[1];
      picked.add(ofMajor.findLast((v) => parse(v).nums[1] === firstMinor));
    }
  }
  for (const [tag, version] of Object.entries(distTags)) {
    const m = /^next-(\d+)$/.exec(tag);
    if (!m || !parse(version) || major(version) < SUPPORTED_MAJORS[0]) continue;
    const newest = newestOf(major(version));
    if (!newest || compareVersions(version, newest) >= 0) picked.add(version);
  }
  picked.delete(undefined);
  return [...picked].sort(compareVersions);
}

// ---- Results ----

const jobsFor = (jobs, version) =>
  jobs.filter((j) => j.name.includes(`npm ${version},`) || j.name.includes(`npm ${version})`));

// The steps that judge an npm version. A job that stops anywhere else, such as in the build or a
// download, says nothing about npm.
const isSuiteStep = (step) => /^Run (the test suite|vanilla-vs-hook parity)/.test(step.name);

// "passed", "failed", or "inconclusive" for one npm version. A timed-out job counts as failed: a
// cancelled workflow never gets this far, so `cancelled` here means that a time limit ran out.
export function verdict(jobs, version) {
  const own = jobsFor(jobs, version);
  const broke = (job) =>
    (job.steps ?? []).some(
      (s) => isSuiteStep(s) && ["failure", "cancelled", "timed_out"].includes(s.conclusion),
    );
  if (own.some(broke)) return "failed";
  const complete = ["tests (", "parity ("].every((kind) => own.some((j) => j.name.includes(kind)));
  return complete && own.every((j) => j.conclusion === "success") ? "passed" : "inconclusive";
}

// Failing tests in the output of `cargo nextest run`.
export function failingTests(log) {
  const line =
    /^\s+(?:FAIL|ABORT|SIG[A-Z0-9]+|TIMEOUT|LEAK-FAIL)\s+\[[^\]]*\]\s+(?:\(\s*\d+\/\d+\)\s+)?(\S+\s.+)$/;
  const names = log
    .replace(/\x1b\[[0-9;]*m/g, "")
    .split("\n")
    .map((l) => line.exec(l)?.[1].trim())
    .filter(Boolean);
  return [...new Set(names)].sort();
}

// Failing steps in the results.tsv scripts/e2e/parity.sh writes.
export function failingParitySteps(tsv) {
  return tsv
    .trim()
    .split("\n")
    .slice(1)
    .map((l) => l.split("\t"))
    .filter((c) => c.at(-1) !== "-" && !c.at(-1).startsWith("identical"))
    .map((c) => `${c[0]}/${c[1]} (${c[2]}): ${c.at(-1)}`);
}

// Every failure once, with the jobs it happened in. Artifacts are named
// `tests-<os>-npm-<version>` and `parity-<platform>-npm-<version>-umask-<n>`.
export function collectFailures(dir, jobs, version) {
  const failures = new Map();
  const artifacts = existsSync(dir) ? readdirSync(dir).sort() : [];
  for (const name of artifacts) {
    const m = /^(tests|parity)-(.+?)-npm-(.+?)(?:-umask-(\d+))?$/.exec(name);
    if (!m || m[3] !== version) continue;
    const [file, read, where] =
      m[1] === "tests"
        ? ["nextest.log", failingTests, m[2]]
        : ["results.tsv", failingParitySteps, `${m[2]} umask ${m[4]}`];
    const path = join(dir, name, file);
    if (!existsSync(path)) continue;
    for (const failure of read(readFileSync(path, "utf8"))) {
      const key = `${m[1]}: ${failure}`;
      failures.set(key, [...(failures.get(key) ?? []), where]);
    }
  }
  if (failures.size) return [...failures].map(([f, where]) => `${f} [${where.join(", ")}]`).sort();
  return jobsFor(jobs, version)
    .filter((j) => j.conclusion !== "success")
    .map((j) => `${j.name}: ${j.conclusion}, no failing test named; see the log`);
}

// ---- Issues ----

const fingerprint = (failures) =>
  createHash("sha256").update(failures.join("\n")).digest("hex").slice(0, 16);

const MARKER = /<!-- nightly-npm version=(\S+) failures=(\S+) -->/;

// Open issues this workflow filed, by npm version. Anyone can paste the marker, so the author
// decides.
export function trackedIssues(issues) {
  const tracked = new Map();
  for (const issue of [...issues].sort((a, b) => a.number - b.number)) {
    const m = MARKER.exec(issue.body ?? "");
    if (issue.pull_request || issue.user?.login !== BOT || !m || !parse(m[1])) continue;
    if (!tracked.has(m[1])) tracked.set(m[1], { number: issue.number, failures: m[2] });
  }
  return tracked;
}

const fence = (failures) => {
  const lines = failures
    .slice(0, MAX_LISTED_FAILURES)
    .map((f) => f.replace(/[`\x00-\x1f]/g, "'").slice(0, 300));
  if (failures.length > lines.length) lines.push(`and ${failures.length - lines.length} more`);
  return ["```text", ...lines, "```"].join("\n");
};

export function issueText({ version, prerelease, failures, runUrl, sha }) {
  const title = `npm ${version}${prerelease ? " (prerelease)" : ""} fails the nightly run`;
  const body = [
    `<!-- nightly-npm version=${version} failures=${fingerprint(failures)} -->`,
    prerelease &&
      `> [!NOTE]\n> **Prerelease.** npm ${version} isn't npm's \`latest\` yet, so \`npm install -g npm\` doesn't install it. It can still change before it is.\n`,
    `[The latest failing run](${runUrl}) tested npm ${version} at ${sha}.\n`,
    "## Failing tests\n",
    fence(failures),
    "\n## Reproduce\n",
    "```bash",
    `NPM_BIN="$(scripts/e2e/install-npm.sh ${version} "\${TMPDIR:-/tmp}/npm-${version}")"`,
    'PATH="$NPM_BIN:$PATH" cargo test --workspace --no-fail-fast',
    'cargo build --release -p npm-reflink-cli && scripts/e2e/parity.sh --npm-bin "$NPM_BIN"',
    "```",
    "\nEach failing night rewrites this description, so put notes in comments. The workflow retests this version every night and closes the issue when it passes.",
  ];
  return { title, body: body.filter((l) => l !== false).join("\n") };
}

// The GitHub writes for one night, as data, so a dry run can print them.
export function planActions({ results, superseded, unsupported, tracked, runUrl, sha }) {
  const actions = [];
  for (const { version, prerelease, verdict, failures } of results) {
    if (isBelowMinimum(version)) continue;
    const issue = tracked.get(version);
    if (verdict === "failed") {
      const text = issueText({ version, prerelease, failures, runUrl, sha });
      if (!issue) {
        actions.push({ type: "open", ...text });
        continue;
      }
      actions.push({ type: "update", number: issue.number, ...text });
      if (issue.failures !== fingerprint(failures)) {
        const body = `The failing tests changed in [this run](${runUrl}) at ${sha}:\n\n${fence(failures)}`;
        actions.push({ type: "comment", number: issue.number, body });
      }
    } else if (verdict === "passed" && issue) {
      const body = `npm ${version} passes in [this run](${runUrl}) at ${sha}.`;
      actions.push({ type: "comment", number: issue.number, body });
      actions.push({ type: "close", number: issue.number, reason: "completed" });
    }
  }
  const drop = (versions, why) => {
    for (const version of versions) {
      const issue = tracked.get(version);
      if (!issue) continue;
      const body = `${why(version)}, so the nightly run no longer tests it.`;
      actions.push({ type: "comment", number: issue.number, body });
      actions.push({ type: "close", number: issue.number, reason: "not_planned" });
    }
  };
  drop(superseded, (version) => `npm replaced or unpublished ${version}`);
  drop(unsupported, (v) => `npm-reflink needs npm ${MINIMUM_VERSION} or later and leaves npm ${v} unchanged`);
  return actions;
}

// ---- GitHub and the registry ----

async function request(url, { method = "GET", headers = {}, body } = {}) {
  for (let attempt = 1; ; attempt++) {
    let failure;
    try {
      const res = await fetch(url, { method, headers, body: body && JSON.stringify(body) });
      if (res.ok) return await res.json();
      failure = new Error(`${method} ${url}: ${res.status} ${await res.text()}`);
      if (res.status < 500 && res.status !== 429) throw Object.assign(failure, { final: true });
    } catch (error) {
      failure = error;
    }
    // A write may have reached GitHub before it failed, so only reads are retried.
    if (failure.final || method !== "GET" || attempt === 3) throw failure;
    await new Promise((done) => setTimeout(done, attempt * 2000));
  }
}

export function github({ api, repo, token }) {
  const call = (method, path, body) =>
    request(`${api}/repos/${repo}/${path}`, {
      method,
      body,
      headers: {
        accept: "application/vnd.github+json",
        authorization: `Bearer ${token}`,
        "content-type": "application/json",
        "x-github-api-version": "2022-11-28",
      },
    });
  const list = async (path, key) => {
    const items = [];
    for (let page = 1; ; page++) {
      const sep = path.includes("?") ? "&" : "?";
      const data = await call("GET", `${path}${sep}per_page=100&page=${page}`);
      const batch = key ? data[key] : data;
      items.push(...batch);
      if (batch.length < 100) return items;
    }
  };
  return {
    openIssues: () => list("issues?state=open"),
    runsAt: (sha) => list(`actions/workflows/${WORKFLOW}/runs?head_sha=${sha}`, "workflow_runs"),
    jobs: (runId) => list(`actions/runs/${runId}/jobs?filter=latest`, "jobs"),
    apply: ({ type, number, title, body, reason }) => {
      switch (type) {
        case "open":
          return call("POST", "issues", { title, body, labels: LABELS });
        case "update":
          return call("PATCH", `issues/${number}`, { title, body });
        case "comment":
          return call("POST", `issues/${number}/comments`, { body });
        case "close":
          return call("PATCH", `issues/${number}`, { state: "closed", state_reason: reason });
        default:
          throw new Error(`unknown action ${type}`);
      }
    },
  };
}

// ---- Commands ----

export async function plan({ gh, registry, sha, runId, only, oldest }) {
  const packument = await request(`${registry}/npm`, {
    headers: { accept: "application/vnd.npm.install-v1+json" },
  });
  const versions = Object.keys(packument.versions);
  const distTags = packument["dist-tags"];
  const current = selectVersions({ versions, distTags, oldest });
  const describe = (version) => ({ version, prerelease: isPrerelease(version, distTags.latest) });
  const unknown = only.filter((v) => !versions.includes(v));
  if (unknown.length) throw new Error(`not published npm versions: ${unknown.join(", ")}`);
  if (only.length) {
    return { test: [...new Set(only)].map(describe), passed: [], superseded: [], unsupported: [] };
  }

  // A version with an open issue is tested until it passes, even after npm moves on. Only a version
  // below the minimum, a replaced prerelease and an unpublished version are dropped: npm-reflink
  // does nothing on the first, and nobody gets the other two any more.
  const tracked = [...trackedIssues(await gh.openIssues()).keys()];
  const unsupported = tracked.filter(isBelowMinimum);
  const open = tracked.filter((v) => !isBelowMinimum(v));
  const superseded = open.filter(
    (v) => !versions.includes(v) || (isPrerelease(v, distTags.latest) && !current.includes(v)),
  );
  const wanted = new Set([...current, ...open.filter((v) => !superseded.includes(v))]);

  const earlier = [];
  for (const run of await gh.runsAt(sha)) {
    if (String(run.id) !== String(runId)) earlier.push(await gh.jobs(run.id));
  }
  const passed = [...wanted].filter(
    (v) => !open.includes(v) && earlier.some((jobs) => verdict(jobs, v) === "passed"),
  );
  const test = [...wanted].filter((v) => !passed.includes(v)).sort(compareVersions);
  return { test: test.map(describe), passed, superseded, unsupported };
}

export async function report({ gh, plan, artifacts, runId, runUrl, sha, dryRun }) {
  const jobs = await gh.jobs(runId);
  const results = plan.test.map(({ version, prerelease }) => {
    const result = verdict(jobs, version);
    const failures = result === "failed" ? collectFailures(artifacts, jobs, version) : [];
    return { version, prerelease, verdict: result, failures };
  });
  const tracked = trackedIssues(await gh.openIssues());
  const { superseded, unsupported } = plan;
  const actions = planActions({ results, superseded, unsupported, tracked, runUrl, sha });
  if (!dryRun) {
    for (const action of actions) await gh.apply(action);
  }
  return { results, actions };
}

export function summary({ results, actions }, dryRun) {
  const lines = ["| npm | Result | Failing tests |", "| --- | --- | ---: |"];
  for (const r of results) {
    const name = `${r.version}${r.prerelease ? " (prerelease)" : ""}`;
    lines.push(`| ${name} | ${r.verdict} | ${r.failures.length} |`);
  }
  for (const r of results.filter((r) => r.failures.length)) {
    lines.push("", `npm ${r.version}:`, "", fence(r.failures));
  }
  lines.push("", dryRun ? "Dry run. On main this run would have done:" : "Issue changes:", "");
  if (!actions.length) lines.push("- none");
  for (const a of actions) {
    lines.push(`- ${a.type} ${a.number ? `#${a.number}` : ""} ${a.title ?? ""}`.trimEnd());
  }
  return `${lines.join("\n")}\n`;
}

async function main([command, artifacts]) {
  const env = process.env;
  const gh = github({
    api: env.GITHUB_API_URL,
    repo: env.GITHUB_REPOSITORY,
    token: env.GITHUB_TOKEN,
  });
  const common = { gh, sha: env.GITHUB_SHA, runId: env.GITHUB_RUN_ID };
  if (command === "plan") {
    const result = await plan({
      ...common,
      registry: "https://registry.npmjs.org",
      only: (env.ONLY ?? "").split(/[\s,]+/).filter(Boolean),
      oldest: env.OLDEST === "true",
    });
    console.log(JSON.stringify(result, null, 2));
    const npm = JSON.stringify(result.test.map((t) => t.version));
    appendFileSync(env.GITHUB_OUTPUT, `npm=${npm}\nplan=${JSON.stringify(result)}\n`);
  } else if (command === "report" && artifacts) {
    const dryRun = env.DRY_RUN !== "false";
    const runUrl = `${env.GITHUB_SERVER_URL}/${env.GITHUB_REPOSITORY}/actions/runs/${env.GITHUB_RUN_ID}`;
    const outcome = await report({
      ...common,
      plan: JSON.parse(env.PLAN),
      artifacts,
      runUrl,
      dryRun,
    });
    if (dryRun) console.log(JSON.stringify(outcome.actions, null, 2));
    const text = summary(outcome, dryRun);
    console.log(text);
    appendFileSync(env.GITHUB_STEP_SUMMARY, text);
  } else {
    console.error("Usage: nightly-npm.mjs plan | report <artifacts-dir>");
    process.exitCode = 2;
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) await main(process.argv.slice(2));
