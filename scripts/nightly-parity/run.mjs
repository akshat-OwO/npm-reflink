#!/usr/bin/env node
// Installs corpus projects with plain npm and with npm-reflink and compares the results.
// docs/agents/testing.md ("Nightly project parity") describes the method; `--help` the options.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { compareRuns, DISK_FULL, inconclusive, installPath, settle } from './compare.mjs';
import { CORPUS_FILE, readCorpus, selectProjects, shardOf } from './corpus.mjs';
import { nightlySandbox } from './sandbox.mjs';

const REPO_ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

const HELP = `Usage: node scripts/nightly-parity/run.mjs [options]

  --project <id|trait>  Only this project (owner/name or owner/name:path) or trait. Default: all.
  --npm <version>       npm version or dist-tag to install and test. Default: npm on PATH.
  --bin <path>          npm-reflink binary. Default: target/release/npm-reflink.
  --shard <i>/<n>       Only shard i of n, counted from 1.
  --out <dir>           Results: one JSON file per project, and the full differences and output of
                        installs that differ. Default: target/nightly-parity.
  --work-dir <dir>      New scratch directory on the filesystem to test. Deleted at the end.
                        Default: a directory next to --out.
  --corpus <file>       Default: scripts/nightly-parity/corpus.json.
  --timeout <seconds>   Limit for one npm process. Default: 600.

Exits 1 when an install differs from plain npm or no project could be compared.`;

const FLAGS = ['--ignore-scripts', '--no-audit', '--no-fund'];
// In this order: `ci-cold` fills the npm cache and the Package Store that the others use.
const SCENARIOS = [
  { name: 'ci-cold', args: ['ci', ...FLAGS], cold: true },
  { name: 'ci-warm', args: ['ci', ...FLAGS] },
  { name: 'install-lock', args: ['install', ...FLAGS] },
  { name: 'install-no-lock', args: ['install', ...FLAGS], removeLockfile: true },
];
const PLAIN = { dir: 'npm', hook: false };
const REFLINK = { dir: 'reflink', hook: true };
const TRIES = 3;
// Differences kept in a project's JSON file. The evidence directory has all of them.
const KEPT_DIFFERENCES = 25;

class Skip extends Error {}

/** The reason to skip, when `error` is one. A disk that fills up can fail any step in between. */
function skipReason(error, sandbox) {
  if (error instanceof Skip) return error.message;
  const lowDisk = sandbox.lowDisk();
  if (lowDisk) return lowDisk;
  if (DISK_FULL.test(`${error.code} ${error.message}`)) return 'the disk is full';
  throw error;
}

/** Runs one scenario on one side, again when npm ended without a verdict. */
async function install(sandbox, project, scenario, side, { again = false, timeoutMs }) {
  // A repeated cold run gets its own empty cache and store, so later scenarios stay warm.
  const dir = again && scenario.cold ? `${side.dir}-again` : side.dir;
  for (let attempt = 1; ; attempt += 1) {
    if (scenario.cold) await sandbox.remove(dir);
    const lowDisk = sandbox.lowDisk();
    if (lowDisk) throw new Skip(lowDisk);
    // npm reuses metadata for five minutes. A version published between the two sides would look like
    // a difference if plain npm's repeat didn't see it either.
    const revalidate = again && !side.hook;
    const run = await sandbox.npm({ ...side, dir, debug: !again, revalidate }, project, {
      ...scenario,
      timeoutMs,
      log: `${scenario.name}.${side.dir}${again ? '-again' : ''}`,
    });
    const failure = inconclusive(run, { plain: !side.hook }) ?? sandbox.lowDisk();
    if (!failure) {
      // A tree npm was still writing can't serve as the reference, in the first run or the repeat.
      if (run.exit === 'timeout' && !side.hook) throw new Skip('plain npm timed out');
      return run;
    }
    if (attempt === TRIES) {
      throw new Skip(`no result from ${side.hook ? 'npm-reflink' : 'plain npm'}: ${failure}`);
    }
    await new Promise((resolve) => setTimeout(resolve, attempt * 10_000));
  }
}

async function compareScenario(sandbox, project, scenario, options) {
  const plain = await install(sandbox, project, scenario, PLAIN, options);
  const reflink = await install(sandbox, project, scenario, REFLINK, options);
  const taken = installPath(reflink.stderr);
  const { found, hardlinkReadonly } = compareRuns(plain, reflink, sandbox.workDir);

  let differences = [];
  let discarded = 0;
  if (found.size > 0) {
    const again = { ...options, again: true };
    const diff = (run) => compareRuns(plain, run, sandbox.workDir).found;
    const plainRepeat = diff(await install(sandbox, project, scenario, PLAIN, again));
    const reflinkRepeat = diff(await install(sandbox, project, scenario, REFLINK, again));
    ({ differences, discarded } = settle(found, plainRepeat, reflinkRepeat));
  }
  if (taken.status === 'not-loaded') {
    differences.unshift({ kind: 'hook', text: 'the hook did not load', intermittent: false });
  }
  return {
    result: {
      scenario: scenario.name,
      status: differences.length > 0 ? 'different' : 'identical',
      exit: plain.exit,
      path: taken,
      ms: { npm: plain.ms, reflink: reflink.ms },
      hardlinkReadonly,
      discarded,
      differenceCount: differences.length,
      differences: differences.slice(0, KEPT_DIFFERENCES).map((difference) => ({
        ...difference,
        text: difference.text.slice(0, 500),
      })),
    },
    differences,
  };
}

function saveEvidence(sandbox, dir, scenario, differences) {
  fs.mkdirSync(dir, { recursive: true });
  const lines = differences.map(
    ({ kind, text, intermittent }) => `[${kind}]${intermittent ? ' (intermittent)' : ''} ${text}`,
  );
  fs.writeFileSync(path.join(dir, `${scenario}.differences.txt`), `${lines.join('\n')}\n`);
  for (const name of fs.readdirSync(sandbox.logs)) {
    if (name.startsWith(`${scenario}.`)) {
      fs.copyFileSync(path.join(sandbox.logs, name), path.join(dir, name));
    }
  }
}

async function compareProject(sandbox, project, { evidence, timeoutMs }) {
  await sandbox.remove('project', 'npm', 'npm-again', 'reflink', 'reflink-again', 'tmp', 'logs');
  for (const dir of [sandbox.logs, sandbox.tmp]) fs.mkdirSync(dir);
  const scenarios = [];
  try {
    for (let attempt = 1; ; attempt += 1) {
      try {
        await sandbox.fetch(project);
        break;
      } catch (error) {
        if (attempt === TRIES) throw new Skip(`could not fetch the project: ${error.message}`);
      }
    }
    if (!fs.existsSync(path.join(sandbox.source, project.path, 'package-lock.json'))) {
      throw new Skip('no package-lock.json at the pinned commit');
    }
  } catch (error) {
    const reason = skipReason(error, sandbox);
    return SCENARIOS.map(({ name }) => ({ scenario: name, status: 'skipped', reason }));
  }
  for (const scenario of SCENARIOS) {
    try {
      const { result, differences } = await compareScenario(sandbox, project, scenario, { timeoutMs });
      if (differences.length > 0) saveEvidence(sandbox, evidence, scenario.name, differences);
      scenarios.push(result);
    } catch (error) {
      scenarios.push({ scenario: scenario.name, status: 'skipped', reason: skipReason(error, sandbox) });
    }
  }
  return scenarios;
}

/** A project passes only when all its installs were compared and none differs. */
function projectStatus(scenarios) {
  for (const status of ['different', 'skipped']) {
    if (scenarios.some((scenario) => scenario.status === status)) return status;
  }
  return 'identical';
}

function describe({ scenario, status, reason, path: taken, discarded, differenceCount }) {
  if (status === 'skipped') return `  ${scenario}: skipped (${reason})`;
  const via = taken.reason ? `${taken.status}, ${taken.reason}` : taken.status;
  const noise = discarded > 0 ? `, ${discarded} not reproduced by npm itself` : '';
  const count = differenceCount > 0 ? ` (${differenceCount})` : '';
  return `  ${scenario}: ${status}${count}${noise} [${via}]`;
}

async function main() {
  const { values } = parseArgs({
    options: {
      project: { type: 'string' },
      npm: { type: 'string' },
      bin: { type: 'string', default: path.join(REPO_ROOT, 'target', 'release', 'npm-reflink') },
      shard: { type: 'string', default: '1/1' },
      out: { type: 'string', default: path.join(REPO_ROOT, 'target', 'nightly-parity') },
      'work-dir': { type: 'string' },
      corpus: { type: 'string', default: CORPUS_FILE },
      timeout: { type: 'string', default: '600' },
      help: { type: 'boolean', short: 'h' },
    },
  });
  if (values.help) {
    console.log(HELP);
    return 0;
  }
  const [shard, shards] = values.shard.split('/').map(Number);
  if (!(Number.isInteger(shard) && Number.isInteger(shards) && shard >= 1 && shard <= shards)) {
    throw new Error(`--shard '${values.shard}' is not <i>/<n>`);
  }
  const timeoutMs = Number(values.timeout) * 1000;
  if (!(timeoutMs > 0)) throw new Error(`--timeout '${values.timeout}' is not a number of seconds`);
  if (!fs.existsSync(values.bin)) {
    throw new Error(`no npm-reflink binary at '${values.bin}'; build one or pass --bin`);
  }
  const projects = shardOf(selectProjects(readCorpus(values.corpus), values.project), shard, shards);

  process.umask(0o022);
  const out = path.resolve(values.out);
  fs.mkdirSync(out, { recursive: true });
  const workDir = path.resolve(values['work-dir'] ?? `${out}-work-${process.pid}`);
  if (fs.existsSync(workDir)) throw new Error(`--work-dir '${workDir}' already exists`);

  const totals = { identical: 0, different: 0, skipped: 0 };
  const sandbox = nightlySandbox({ workDir, bin: values.bin });
  for (const [signal, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
    process.once(signal, () => {
      sandbox.stop();
      process.exit(code);
    });
  }
  try {
    if (values.npm) await sandbox.installNpm(values.npm);
    const versions = await sandbox.prepare();
    console.log(`npm ${versions.npm}, node ${versions.node}, ${versions.reflink}`);
    for (const [index, project] of projects.entries()) {
      const started = Date.now();
      const slug = project.id.replace(/[^\w.-]+/g, '_');
      const evidence = path.join(out, 'evidence', slug);
      const scenarios = await compareProject(sandbox, project, { evidence, timeoutMs });
      const status = projectStatus(scenarios);
      totals[status] += 1;
      const result = { ...project, npmSpec: values.npm ?? versions.npm, versions, status, scenarios };
      fs.writeFileSync(path.join(out, `${slug}.json`), `${JSON.stringify(result, null, 2)}\n`);
      const seconds = Math.round((Date.now() - started) / 1000);
      console.log(`[${index + 1}/${projects.length}] ${project.id}: ${status} (${seconds} s)`);
      for (const scenario of scenarios) {
        console.log(describe(scenario));
        for (const { kind, text } of (scenario.differences ?? []).slice(0, 5)) {
          console.log(`    [${kind}] ${text.split('\n').join('\n      ')}`);
        }
      }
    }
  } finally {
    await sandbox.remove('.');
  }
  console.log(
    `${totals.identical} identical, ${totals.different} different, ${totals.skipped} skipped; results in ${out}`,
  );
  return totals.different > 0 || totals.identical === 0 ? 1 : 0;
}

process.exitCode = await main();
