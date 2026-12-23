#!/usr/bin/env node
// Installs random projects with plain npm and with npm-reflink and compares every step.
// docs/agents/testing.md ("Parity on generated projects") describes the method; `--help` the options.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { Sandbox } from '../nightly-parity/sandbox.mjs';
import { CaseRunner } from './compare-case.mjs';
import { generateCase } from './generate.mjs';
import { describeCase } from './project.mjs';
import { appliesTo, hasStopped, KNOWN_CASES } from './known-cases.mjs';
import { Registry } from './registry.mjs';
import { failsLike, shrink, signatureOf } from './shrink.mjs';
import { failures, nameOf, renderSummary } from './summary.mjs';

const REPO_ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

const HELP = `Usage: node scripts/generated-parity/run.mjs [options]

  --seed <seed>       Only the project of this seed. Repeatable.
  --case <file>       Only the project in this file, such as the case.json of a failure.
  --known             Also install the project of each known difference, and fail when one no longer
                      differs. Without other seeds, only these.
  --base <text>       Generate the seeds <text>-0, <text>-1, ... Default: the time.
  --cases <n>         How many seeds to generate. Default: 30, or no limit with --minutes.
  --minutes <n>       Start no new project after this time, and stop shrinking.
  --npm <version>     npm version or dist-tag to install and test. Repeatable: the seeds take turns.
                      Default: npm on PATH.
  --npm-bin <dir>     Folder with the npm command to test. Repeatable, like --npm.
  --bin <path>        npm-reflink binary. Default: target/release/npm-reflink.
  --jobs <n>          Projects at a time, each with one npm process. Default: 2.
  --out <dir>         results.json, and a folder per failure. Default: target/generated-parity.
  --work-dir <dir>    New scratch directory on the filesystem to test. Deleted at the end.
                      Default: a directory next to --out.
  --no-shrink         Report failures as generated.
  --control           Compare plain npm with plain npm. Every difference is the harness's fault.

Exits 1 when an install has a difference that isn't known, a known one stopped, or no project could be
compared.`;

const SHRINK_MINUTES = 6;

function options() {
  const { values } = parseArgs({
    options: {
      seed: { type: 'string', multiple: true, default: [] },
      case: { type: 'string' },
      base: { type: 'string', default: String(Math.floor(Date.now() / 1000)) },
      cases: { type: 'string' },
      minutes: { type: 'string' },
      npm: { type: 'string', multiple: true, default: [] },
      'npm-bin': { type: 'string', multiple: true, default: [] },
      bin: { type: 'string', default: path.join(REPO_ROOT, 'target', 'release', 'npm-reflink') },
      jobs: { type: 'string', default: '2' },
      out: { type: 'string', default: path.join(REPO_ROOT, 'target', 'generated-parity') },
      'work-dir': { type: 'string' },
      known: { type: 'boolean' },
      'no-shrink': { type: 'boolean' },
      control: { type: 'boolean' },
      help: { type: 'boolean', short: 'h' },
    },
  });
  if (values.help) return values;
  for (const name of ['cases', 'minutes', 'jobs']) {
    if (values[name] !== undefined && !(Number(values[name]) > 0)) {
      throw new Error(`--${name} '${values[name]}' is not a positive number`);
    }
  }
  for (const dir of values['npm-bin']) {
    if (!fs.existsSync(path.join(dir, 'npm'))) throw new Error(`no npm in --npm-bin '${dir}'`);
  }
  if (!fs.existsSync(values.bin)) {
    throw new Error(`no npm-reflink binary at '${values.bin}'; build one or pass --bin`);
  }
  return values;
}

/** The cases to run, in order. Endless with --minutes and no --cases. */
function* cases({ seed: seeds, case: file, known, base, cases: limit, minutes }) {
  if (file) {
    const files = fs.statSync(file).isDirectory() ? fs.readdirSync(file).sort().map((name) => path.join(file, name)) : [file];
    for (const one of files) yield JSON.parse(fs.readFileSync(one, 'utf8'));
    return;
  }
  if (known) yield* KNOWN_CASES;
  for (const seed of seeds) yield KNOWN_CASES.find((testCase) => testCase.seed === seed) ?? generateCase(seed);
  if ((known || seeds.length > 0) && !limit && !minutes) return;
  const count = Number(limit ?? (minutes ? Infinity : 30));
  for (let index = 0; index < count; index += 1) yield generateCase(`${base}-${index}`);
}

/** Installs the npm versions to test and returns `{ version, major, binDir }` for each. */
async function installNpms(sandbox, { npm: specs, 'npm-bin': dirs }) {
  const npms = [];
  const add = async (binDir) => {
    sandbox.useNpm(binDir);
    const version = (await sandbox.tool('npm', ['--version'])).trim();
    npms.push({ version, major: Number(version.split('.')[0]), binDir });
  };
  for (const [index, spec] of specs.entries()) {
    const prefix = path.join(sandbox.workDir, `npm-${index}`);
    await add((await sandbox.tool(path.join(REPO_ROOT, 'scripts', 'e2e', 'install-npm.sh'), [spec, prefix])).trim());
  }
  for (const dir of dirs) await add(path.resolve(dir));
  if (npms.length === 0) await add(undefined);
  return npms;
}

function writeFailure(out, name, { original, small, result, text }) {
  const dir = path.join(out, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'case.json'), `${JSON.stringify(small, null, 2)}\n`);
  fs.writeFileSync(path.join(dir, 'original.json'), `${JSON.stringify(original, null, 2)}\n`);
  if (result.lockfile) fs.writeFileSync(path.join(dir, 'package-lock.json'), result.lockfile);
  const lines = result.steps.at(-1).differences.map(({ kind, text: line }) => `[${kind}] ${line}`);
  fs.writeFileSync(path.join(dir, 'report.txt'), `${text}\n\nall differences:\n${lines.join('\n')}\n`);
}

async function main() {
  const values = options();
  if (values.help) {
    console.log(HELP);
    return 0;
  }
  process.umask(0o022);
  const started = Date.now();
  const deadline = values.minutes ? started + Number(values.minutes) * 60_000 : Infinity;
  const out = path.resolve(values.out);
  fs.mkdirSync(out, { recursive: true });
  const workDir = path.resolve(values['work-dir'] ?? `${out}-work-${process.pid}`);
  if (fs.existsSync(workDir)) throw new Error(`--work-dir '${workDir}' already exists`);

  const setup = new Sandbox({ workDir, bin: values.bin });
  const workers = [];
  for (const [signal, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
    process.once(signal, () => {
      setup.stop();
      process.exit(code);
    });
  }
  const results = [];
  let broken = null;
  try {
    const npms = await installNpms(setup, values);
    console.log(`npm ${npms.map(({ version }) => version).join(', ')}, node ${process.version}, ${process.platform} ${process.arch}`);
    const queue = cases(values);
    let index = 0;
    const work = async (id) => {
      const registry = await new Registry().start();
      workers.push(registry);
      const env = {
        npm_config_registry: registry.url,
        // Nothing may leave the machine: any other host goes to a proxy that isn't there.
        HTTP_PROXY: 'http://127.0.0.1:1',
        HTTPS_PROXY: 'http://127.0.0.1:1',
        NO_PROXY: '127.0.0.1',
      };
      const sandbox = new Sandbox({ workDir: path.join(workDir, `job-${id}`), bin: values.bin, env });
      await sandbox.prepare();
      for (let next = queue.next(); !next.done && !broken && Date.now() < deadline; next = queue.next()) {
        const testCase = next.value;
        // A chosen project runs on every npm, a known one on those that have it. The others take turns.
        let chosen = npms;
        if (testCase.npm) chosen = npms.filter(({ version }) => appliesTo(testCase, version));
        else if (!values.seed.includes(testCase.seed) && !values.case) chosen = [npms[index++ % npms.length]];
        for (const npm of chosen) {
          sandbox.useNpm(npm.binDir);
          const runner = new CaseRunner({ sandbox, registry, npmVersion: npm.version, npmMajor: npm.major, control: values.control });
          results.push(await check(runner, testCase, npm.version));
        }
      }
    };
    const check = async (runner, testCase, npm) => {
      let result = await runner.run(testCase);
      const { status, reason } = result;
      const { seed, known, publicTarballs } = testCase;
      const entry = { seed, npm, known, publicTarballs, status, reason, steps: result.steps };
      if (status === 'different') {
        let small = testCase;
        if (!values['no-shrink']) {
          const until = Math.min(deadline, Date.now() + SHRINK_MINUTES * 60_000);
          const shrunk = await shrink(testCase, result, { run: (c, o) => runner.run(c, o), deadline: until });
          const again = await runner.run(shrunk.testCase);
          if (failsLike(result, again)) [small, result] = [shrunk.testCase, again];
        }
        const last = result.steps.at(-1);
        entry.failure = {
          signature: signatureOf(result),
          size: JSON.stringify(small).length,
          description: describeCase(small),
          path: last.path,
          step: result.steps.length,
          differences: last.differences.slice(0, 12).map((d) => ({ ...d, text: d.text.slice(0, 400) })),
          differenceCount: last.differences.length,
        };
        const [text] = failures([entry]);
        writeFailure(out, `${testCase.seed}-npm-${npm}`, { original: testCase, small, result, text });
        console.log(`\n${text}\n`);
      } else {
        const names = [...new Set(entry.steps.flatMap((step) => step.known))];
        if (hasStopped(testCase, result) && !values.control) {
          entry.status = 'stopped';
          entry.failure = {
            stopped: known,
            signature: [`${nameOf(known)} no longer differs`],
            size: JSON.stringify(testCase).length,
            description: describeCase(testCase),
          };
          console.log(`\n${failures([entry])[0]}\n`);
        }
        const paths = entry.steps.map(({ path: taken }) => taken.status).join(', ');
        const why = reason ? ` (${reason})` : '';
        console.log(`${seed}, npm ${npm}: ${entry.status}${why} [${paths}] ${names.map(nameOf).join(', ')}`);
      }
      await runner.clean();
      return entry;
    };
    // When the harness itself fails, the other jobs finish their project before the cleanup.
    const jobs = Array.from({ length: Number(values.jobs) }, (_, id) =>
      work(id).catch((error) => {
        broken ??= error;
      }),
    );
    await Promise.all(jobs);
  } finally {
    for (const registry of workers) await registry.stop();
    await setup.remove('.');
  }
  if (broken) throw broken;
  fs.writeFileSync(path.join(out, 'results.json'), `${JSON.stringify(results)}\n`);
  const summary = renderSummary(results);
  fs.writeFileSync(path.join(out, 'summary.md'), summary);
  console.log(`\n${summary}`);
  const compared = results.filter(({ status }) => status !== 'skipped');
  return compared.length === 0 || compared.some(({ failure }) => failure) ? 1 : 0;
}

process.exitCode = await main();
