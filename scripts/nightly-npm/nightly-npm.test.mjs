// Run with: node --test scripts/nightly-npm/nightly-npm.test.mjs
//
// plan() and report() run against a local server that keeps issues the way GitHub does, so the
// tests cover the requests and what they leave on the tracker, and never touch the real one.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, beforeEach, test } from "node:test";
import {
  MINIMUM_VERSION,
  SUPPORTED_MAJORS,
  collectFailures,
  compareVersions,
  failingParitySteps,
  failingTests,
  github,
  isPrerelease,
  plan,
  report,
  selectVersions,
  verdict,
} from "./nightly-npm.mjs";

const VERSIONS = [
  "9.9.4", "10.0.0-pre.0", "10.0.0", "10.1.0", "10.8.0", "10.8.3", "10.9.11", "11.0.0", "11.1.0", "11.9.0", "11.21.3",
  "12.0.0-pre.1", "12.0.0", "12.0.2", "12.2.3",
];
const TAGS = {
  latest: "12.2.3",
  "next-9": "9.9.4",
  "next-10": "10.9.11",
  "next-11": "11.21.3",
  "next-12": "12.2.3",
};

test("versions sort by semver precedence", () => {
  const sorted = [
    "11.9.0", "11.21.3", "12.0.0-pre.0.0", "12.0.0-pre.1", "12.0.0-pre.10", "12.0.0-pre.x", "12.0.0",
  ];
  assert.deepEqual([...sorted].reverse().sort(compareVersions), sorted);
});

test("a night tests the newest of each major and the tags ahead of it", () => {
  const cases = [
    ["next-* tags level with the releases", {}, [], false, ["10.9.11", "11.21.3", "12.2.3"]],
    [
      "the oldest supported version of each major", {}, [], true,
      ["10.8.0", "10.9.11", "11.0.0", "11.21.3", "12.0.2", "12.2.3"],
    ],
    [
      "a prerelease of the current and of a new major",
      { "next-12": "12.3.0-pre.0", "next-13": "13.0.0-pre.1" }, ["12.3.0-pre.0", "13.0.0-pre.1"], false,
      ["10.9.11", "11.21.3", "12.2.3", "12.3.0-pre.0", "13.0.0-pre.1"],
    ],
    [
      "a release npm has not made latest yet", { "next-12": "12.3.0" }, ["12.3.0"], false,
      ["10.9.11", "11.21.3", "12.2.3", "12.3.0"],
    ],
    [
      "a new major without a prerelease suffix", { "next-13": "13.0.0" }, ["13.0.0"], false,
      ["10.9.11", "11.21.3", "12.2.3", "13.0.0"],
    ],
    [
      "a tag npm left behind a release", { "next-11": "11.21.0-pre.0" }, ["11.21.0-pre.0"], false,
      ["10.9.11", "11.21.3", "12.2.3"],
    ],
    [
      "a new latest major keeps npm 12", { latest: "13.0.0" }, ["13.0.0"], false,
      ["10.9.11", "11.21.3", "12.2.3", "13.0.0"],
    ],
  ];
  for (const [name, tags, extra, oldest, expected] of cases) {
    const input = { versions: [...VERSIONS, ...extra], distTags: { ...TAGS, ...tags }, oldest };
    assert.deepEqual(selectVersions(input), expected, name);
  }
});

test("the versions tested are the ones the docs support", () => {
  const docs = readFileSync(new URL("../../docs/platforms.md", import.meta.url), "utf8");
  const [, first, minimum, later] =
    /^\| npm \| (\d+) \((\d+\.\d+\.\d+) or later\), ([\d, and]+)\./m.exec(docs);
  assert.equal(minimum, MINIMUM_VERSION);
  assert.deepEqual([first, ...later.match(/\d+/g)].map(Number), SUPPORTED_MAJORS);
});

test("a version ahead of latest counts as a prerelease", () => {
  assert.equal(isPrerelease("12.3.0-pre.0", "12.2.3"), true);
  assert.equal(isPrerelease("12.3.0", "12.2.3"), true);
  assert.equal(isPrerelease("12.2.3", "12.2.3"), false);
  assert.equal(isPrerelease("11.22.0", "12.2.3"), false);
});

function jobsOf(version, { failedStep, conclusion = "failure", kinds = ["tests", "parity"] } = {}) {
  const suites = {
    tests: [`tests (ubuntu-latest, npm ${version})`, "Run the test suite"],
    parity: [`parity / parity (linux-ext4, npm ${version}, umask 022)`, "Run vanilla-vs-hook parity (umask 022)"],
  };
  return kinds.map((kind) => {
    const [name, suite] = suites[kind];
    const steps = ["Checkout repository", "Build", suite].map((step) => ({
      name: step,
      conclusion: kind === "tests" && step === failedStep ? conclusion : "success",
    }));
    const failed = steps.some((s) => s.conclusion !== "success");
    return { name, conclusion: failed ? conclusion : "success", steps };
  });
}

test("only the suites judge an npm version", () => {
  const cases = [
    ["all green", jobsOf("12.2.3"), "passed"],
    ["a failing suite", jobsOf("12.2.3", { failedStep: "Run the test suite" }), "failed"],
    ["a suite out of time", jobsOf("12.2.3", { failedStep: "Run the test suite", conclusion: "cancelled" }), "failed"],
    ["a broken build", jobsOf("12.2.3", { failedStep: "Build" }), "inconclusive"],
    ["no parity jobs", jobsOf("12.2.3", { kinds: ["tests"] }), "inconclusive"],
    ["another version", jobsOf("12.2.30"), "inconclusive"],
    ["a prerelease of it", jobsOf("12.2.3-pre.0"), "inconclusive"],
    ["no jobs", [], "inconclusive"],
  ];
  for (const [name, jobs, expected] of cases) assert.equal(verdict(jobs, "12.2.3"), expected, name);
});

const LOG = `
        PASS [   1.524s] (  7/416) npm-reflink-cli::hook_e2e activation::hook_loads
\x1b[31;1m        FAIL\x1b[0m [   1.101s] (  8/416) \x1b[35;1mnpm-reflink-cli::hook_e2e\x1b[0m scripts::strict_mode
     SIGABRT [   0.200s] ( 12/416) npm-reflink-core npmrc::tests::parses
     Summary [  90.000s] 416 tests run: 414 passed, 2 failed, 0 skipped
        FAIL [   1.101s] (  8/416) npm-reflink-cli::hook_e2e scripts::strict_mode
`;
const TSV = [
  "fixture\tstep\tmode\tms\tdu_kb\tdf_delta_kb\thook\tparity",
  "hoisted\tci\tvanilla\t1\t1\t1\t-\t-",
  "hoisted\tci-warm-store\thook\t1\t1\t1\tfast-path=done\tidentical(hardlink-readonly=3)",
  "linked\tci-cold\thook\t1\t1\t1\tfast-path=done\ttree-differs,ls-differs",
  "nested\tci\tvanilla\t1\t1\t1\t-\tfailed",
].join("\n");

test("failing tests come from nextest's output and parity's results", () => {
  assert.deepEqual(failingTests(LOG), [
    "npm-reflink-cli::hook_e2e scripts::strict_mode",
    "npm-reflink-core npmrc::tests::parses",
  ]);
  assert.deepEqual(failingParitySteps(TSV), [
    "linked/ci-cold (hook): tree-differs,ls-differs",
    "nested/ci (vanilla): failed",
  ]);
});

// ---- plan and report against a server ----

const state = {};
let server;
let gh;
let registry;
let artifacts;

before(async () => {
  server = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : undefined;
    const url = new URL(req.url, "http://localhost");
    const path = url.pathname.replace("/repos/o/r/", "");
    const issue = state.issues.find((i) => path.split("/")[1] === String(i.number));
    const send = (data, status = 200) => {
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify(data));
    };
    const page = (items) => {
      const from = (url.searchParams.get("page") - 1) * 100;
      return items.slice(from, from + 100);
    };
    if (req.method !== "GET") state.writes.push(`${req.method} ${path}`);
    if (path === "/npm") {
      send({ versions: Object.fromEntries(state.versions.map((v) => [v, {}])), "dist-tags": state.tags });
    } else if (path === "issues" && req.method === "GET") {
      send(page(state.issues.filter((i) => i.state === "open")));
    } else if (path === "issues") {
      const created = { number: state.issues.length + 1, state: "open", comments: [], user: { login: "github-actions[bot]" }, ...body };
      state.issues.push(created);
      send(created, 201);
    } else if (issue && path.endsWith("/comments")) {
      issue.comments.push(body.body);
      send({}, 201);
    } else if (issue && req.method === "PATCH") {
      send(Object.assign(issue, body));
    } else if (path === "actions/workflows/nightly-npm.yml/runs") {
      const runs = state.runs.filter((r) => r.head_sha === url.searchParams.get("head_sha"));
      send({ workflow_runs: page(runs) });
    } else if (/^actions\/runs\/\d+\/jobs$/.test(path)) {
      const run = state.runs.find((r) => r.id === Number(path.split("/")[2]));
      send({ jobs: page(run.jobs) });
    } else {
      send({ message: `unexpected ${req.method} ${req.url}` }, 404);
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  registry = `http://127.0.0.1:${server.address().port}`;
  gh = github({ api: registry, repo: "o/r", token: "t" });
  artifacts = mkdtempSync(join(tmpdir(), "nightly-npm-test."));
});

after(() => {
  server.close();
  rmSync(artifacts, { recursive: true, force: true });
});

beforeEach(() => {
  Object.assign(state, { issues: [], runs: [], writes: [], versions: [...VERSIONS], tags: { ...TAGS } });
  rmSync(artifacts, { recursive: true, force: true });
  mkdirSync(artifacts);
});

function putLog(version, log) {
  const dir = join(artifacts, `tests-ubuntu-latest-npm-${version}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "nextest.log"), log);
}

const planned = (options = {}) =>
  plan({ gh, registry, sha: "abc", runId: 99, only: [], oldest: false, ...options });

async function night(id, jobs, options = {}) {
  const made = await planned();
  state.runs.push({ id, head_sha: "abc", jobs });
  return report({ gh, plan: made, artifacts, runId: id, runUrl: `https://run/${id}`, sha: "abc", dryRun: false, ...options });
}

const testVersions = (made) => made.test.map((t) => t.version);
const others = [...jobsOf("10.9.11"), ...jobsOf("11.21.3")];
const failing = [...others, ...jobsOf("12.2.3", { failedStep: "Run the test suite" })];

test("one issue follows an npm version from its first failure until it passes", async () => {
  putLog("12.2.3", LOG);
  await night(1, failing);
  assert.equal(state.issues.length, 1);
  const [issue] = state.issues;
  assert.equal(issue.title, "npm 12.2.3 fails the nightly run");
  assert.deepEqual(issue.labels, ["bug", "needs-triage"]);
  assert.match(issue.body, /^tests: npm-reflink-cli::hook_e2e scripts::strict_mode \[ubuntu-latest\]$/m);
  assert.match(issue.body, /https:\/\/run\/1/);

  await night(2, failing);
  assert.equal(state.issues.length, 1);
  assert.match(issue.body, /https:\/\/run\/2/);
  assert.deepEqual(issue.comments, [], "the same failures add no comment");

  putLog("12.2.3", LOG.replaceAll("strict_mode", "other_mode"));
  await night(3, failing);
  assert.equal(issue.comments.length, 1);
  assert.match(issue.comments[0], /other_mode/);
  assert.match(issue.body, /other_mode/);

  await night(4, [...others, ...jobsOf("12.2.3", { failedStep: "Build" })]);
  assert.equal(issue.state, "open", "a run that never reached the suite closes nothing");
  assert.match(issue.body, /https:\/\/run\/3/);

  await night(5, [...others, ...jobsOf("12.2.3")]);
  assert.equal(issue.state, "closed");
  assert.equal(issue.state_reason, "completed");
  assert.match(issue.comments.at(-1), /passes in \[this run\]\(https:\/\/run\/5\)/);
  assert.equal(state.issues.length, 1);
});

test("a prerelease issue says so and closes when npm replaces the prerelease", async () => {
  const cases = [
    ["next-13", "13.0.0-pre.1", "13.0.0-pre.2"],
    ["next-12", "12.3.0", "12.4.0"],
  ];
  for (const [tag, first, second] of cases) {
    Object.assign(state, { issues: [], runs: [], versions: [...VERSIONS, first], tags: { ...TAGS, [tag]: first } });
    putLog(first, LOG);
    const failed = jobsOf(first, { failedStep: "Run the test suite" });
    await night(1, [...others, ...jobsOf("12.2.3"), ...failed]);
    const [issue] = state.issues;
    assert.equal(issue.title, `npm ${first} (prerelease) fails the nightly run`);
    assert.match(issue.body, /\*\*Prerelease\.\*\*/, first);

    state.versions.push(second);
    state.tags[tag] = second;
    const made = await planned();
    assert.deepEqual(made.superseded, [first]);
    assert.deepEqual(testVersions(made), [second]);
    await night(2, jobsOf(second));
    assert.equal(issue.state, "closed", first);
    assert.equal(issue.state_reason, "not_planned", first);
    assert.equal(state.issues.length, 1, first);
  }
});

test("npm versions below the minimum are not retested and get no issue", async () => {
  putLog("12.2.3", LOG);
  await night(1, failing);
  const [issue] = state.issues;
  issue.body = issue.body.replace("version=12.2.3", "version=10.0.0");
  const made = await planned();
  assert.deepEqual(made.unsupported, ["10.0.0"]);
  assert.ok(!testVersions(made).includes("10.0.0"));
  state.runs = [];
  await night(2, [...others, ...jobsOf("12.2.3")]);
  assert.equal(issue.state, "closed");
  assert.equal(issue.state_reason, "not_planned");
  assert.match(issue.comments.at(-1), /needs npm 10\.8\.0 or later and leaves npm 10\.0\.0 unchanged/);

  putLog("10.1.0", LOG);
  const requested = await planned({ only: ["10.1.0"] });
  state.runs.push({ id: 3, head_sha: "abc", jobs: jobsOf("10.1.0", { failedStep: "Run the test suite" }) });
  const { results, actions } = await report({
    gh, plan: requested, artifacts, runId: 3, runUrl: "https://run/3", sha: "abc", dryRun: false,
  });
  assert.deepEqual(results.map((r) => r.verdict), ["failed"], "a requested version is still tested");
  assert.deepEqual(actions, []);
});

test("a dry run reports what it would do and writes nothing", async () => {
  putLog("12.2.3", LOG);
  const { actions } = await night(1, failing, { dryRun: true });
  assert.deepEqual(actions.map((a) => a.type), ["open"]);
  assert.deepEqual(state.writes, []);
});

test("a version is skipped only after it passed at the same commit", async () => {
  state.runs.push({ id: 1, head_sha: "abc", jobs: failing });
  state.runs.push({ id: 2, head_sha: "older", jobs: jobsOf("12.2.3") });
  const made = await planned();
  assert.deepEqual(made.passed, ["10.9.11", "11.21.3"]);
  assert.deepEqual(testVersions(made), ["12.2.3"]);
  assert.deepEqual(testVersions(await planned({ sha: "new" })), ["10.9.11", "11.21.3", "12.2.3"]);
  const only = ["10.9.11", "10.9.11"];
  assert.deepEqual(testVersions(await planned({ only })), ["10.9.11"], "a requested version always runs, once");
  await assert.rejects(planned({ only: ["12.2.4"] }), /not published npm versions: 12\.2\.4/);
});

test("an open issue keeps its version in the run after npm moves on", async () => {
  putLog("12.2.3", LOG);
  await night(1, failing);
  state.versions.push("12.2.4");
  state.tags.latest = "12.2.4";
  state.runs.push({ id: 2, head_sha: "abc", jobs: [...jobsOf("12.2.3"), ...jobsOf("12.2.4")] });
  assert.deepEqual(testVersions(await planned()), ["12.2.3"], "its issue is open, so an earlier pass does not skip it");
});

test("only the workflow's own issues are touched", async () => {
  putLog("12.2.3", LOG);
  await night(1, failing);
  const body = state.issues[0].body;
  state.issues = Array.from({ length: 120 }, (_, i) => ({
    number: i + 1, state: "open", comments: [], body: i === 0 ? body : "other", user: { login: "someone" },
  }));
  state.issues[110].user.login = "github-actions[bot]";
  state.issues[110].body = body;
  await night(2, [...others, ...jobsOf("12.2.3")]);
  assert.deepEqual(state.issues.filter((i) => i.state === "closed").map((i) => i.number), [111]);
});

test("test names cannot break out of the issue's code block", async () => {
  putLog("12.2.3", "        FAIL [   0.1s] crate::bin ```\n@someone");
  await night(1, failing);
  assert.equal(state.issues[0].body.match(/```/g).length, 4);
  assert.doesNotMatch(state.issues[0].body, /@someone/);
});

test("a failure in several jobs is listed once", () => {
  for (const umask of ["0002", "022"]) {
    const dir = join(artifacts, `parity-linux-ext4-npm-12.2.3-umask-${umask}`);
    mkdirSync(dir);
    writeFileSync(join(dir, "results.tsv"), TSV);
  }
  putLog("12.2.30", LOG);
  assert.deepEqual(collectFailures(artifacts, [], "12.2.3"), [
    "parity: linked/ci-cold (hook): tree-differs,ls-differs [linux-ext4 umask 0002, linux-ext4 umask 022]",
    "parity: nested/ci (vanilla): failed [linux-ext4 umask 0002, linux-ext4 umask 022]",
  ]);
});

test("a failed suite that names no test points at its job", () => {
  const jobs = jobsOf("12.2.3", { failedStep: "Run the test suite", conclusion: "cancelled" });
  assert.deepEqual(collectFailures(join(artifacts, "missing"), jobs, "12.2.3"), [
    "tests (ubuntu-latest, npm 12.2.3): cancelled, no failing test named; see the log",
  ]);
});
