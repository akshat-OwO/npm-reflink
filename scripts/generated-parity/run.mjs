#!/usr/bin/env node
// Installs random projects with plain npm and with npm-reflink and compares every step.
// docs/agents/testing.md ("Parity on generated projects") describes the method; `--help` the options.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { Sandbox } from '../nightly-parity/sandbox.mjs';
import { CaseRunner } from './compare-case.mjs';
import { historicalCase, historicalProjects } from './history.mjs';
import { GeneratedSandbox, isLifecycleCase, lifecycleCase } from './lifecycle.mjs';
import { CI_NPM, CI_PATHS, pathDifferences, resolverSkips } from './paths.mjs';
import { describeCase } from './project.mjs';
import { appliesTo, hasCpusFor, hasStopped, KNOWN_CASES } from './known-cases.mjs';
import { Registry } from './registry.mjs';
import { FIXED_SEEDS, RESOLVER_SEED, resolverCase } from './resolver-cases.mjs';
import { parseShrinkKinds, shrink, SHRINK_KINDS, signatureOf } from './shrink.mjs';
import { failures, nameOf, prioritizeDifferences, renderSummary } from './summary.mjs';
import { exitCodeFor, summarizeTriage, triageCase, verifyShrunkRegression } from './triage.mjs';

const REPO_ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

const HELP = `Usage: node scripts/generated-parity/run.mjs [options]

  --history              Replay the failures from #287 with their original npm versions.
                         A skipped project fails the run.
                         Use --seed to select individual failures.
  --ci                   Run the fixed CI projects on npm ${CI_NPM} with exact install paths.
  --seed <seed>          Only the project of this seed. Repeatable.
  --case <file>          Only the project in this file, such as the case.json of a failure.
  --known                Also install the project of each known difference, and fail when one no longer
                         differs. Without other seeds, only these.
  --resolver             Generate projects the In-Process Resolver is made for. Their seeds start with
                         "resolver:", and --seed replays them.
  --base <text>          Generate the seeds <text>-0, <text>-1, ... Default: the time.
  --cases <n>            How many seeds to generate. Default: 30, or no limit with --minutes.
  --minutes <n>          Start no new project after this time, and stop shrinking.
  --npm <version>        npm version or dist-tag to install and test. Repeatable: the seeds take turns.
                         Default: npm on PATH.
  --npm-bin <dir>        Folder with the npm command to test. Repeatable, like --npm.
  --bin <path>           npm-reflink binary. Default: target/release/npm-reflink.
  --baseline-bin <path>  Baseline npm-reflink binary for differential triage. Checks for lost Fast-Path
                         steps and classifies differences as new-regression, pre-existing,
                         npm-flake, or known. Exits 1 only on new-regression (or stopped known cases).
  --jobs <n>             Projects at a time, each with one npm process. Default: 2.
  --out <dir>            results.json, and a folder per failure. Default: target/generated-parity.
  --work-dir <dir>       New scratch directory on the filesystem to test. Deleted at the end.
                         Default: a directory next to --out.
  --no-shrink            Report failures as generated.
  --shrink-kind <kind>   Preserve only these difference kind(s) while shrinking. Repeatable or
                         comma-separated (${SHRINK_KINDS.join(', ')}).
  --assert-no-hardlinks  Run with NPM_REFLINK_HARDLINKS=0 and fail if node_modules retains hardlinked
                         files (links > 1) on steps where plain npm exited 0.
  --control              Compare plain npm with plain npm. Every difference is the harness's fault.

Exits 1 when an install has a difference that isn't known, a known one stopped, or no project could be
compared. With --baseline-bin, exits 1 only on new-regression, a stopped known case, or 0 compared.`;

const SHRINK_MINUTES = 6;

function options() {
  const { values } = parseArgs({
    options: {
      history: { type: 'boolean' },
      ci: { type: 'boolean' },
      seed: { type: 'string', multiple: true, default: [] },
      case: { type: 'string' },
      base: { type: 'string' },
      cases: { type: 'string' },
      minutes: { type: 'string' },
      npm: { type: 'string', multiple: true, default: [] },
      'npm-bin': { type: 'string', multiple: true, default: [] },
      bin: { type: 'string', default: path.join(REPO_ROOT, 'target', 'release', 'npm-reflink') },
      'baseline-bin': { type: 'string' },
      jobs: { type: 'string', default: '2' },
      out: { type: 'string', default: path.join(REPO_ROOT, 'target', 'generated-parity') },
      'work-dir': { type: 'string' },
      known: { type: 'boolean' },
      resolver: { type: 'boolean' },
      'no-shrink': { type: 'boolean' },
      'shrink-kind': { type: 'string', multiple: true, default: [] },
      'assert-no-hardlinks': { type: 'boolean' },
      control: { type: 'boolean' },
      help: { type: 'boolean', short: 'h' },
    },
  });
  if (values.help) return values;
  if (values.history) {
    const customCases = ['case', 'base', 'cases', 'minutes'].some((key) => values[key] !== undefined);
    if (customCases || values.ci || values.known || values.resolver || values.npm.length || values['npm-bin'].length) {
      throw new Error('--history sets its own projects and npm versions');
    }
    values.projects = historicalProjects(values.seed);
    values.seed = [...values.projects.keys()];
    values.npm = [...new Set(values.projects.values())];
  }
  values.base ??= String(Math.floor(Date.now() / 1000));
  if (values.ci) {
    const customNpm = values.npm.length || values['npm-bin'].length;
    if (customNpm || values.seed.length || values.case || values.known || values.cases || values.minutes) {
      throw new Error('--ci sets its own seeds and npm version');
    }
    values.seed = [...CI_PATHS.keys()];
    values.npm = [CI_NPM];
  }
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
  if (values['baseline-bin'] !== undefined) {
    if (values.control) throw new Error('--baseline-bin cannot be combined with --control');
    if (!fs.existsSync(values['baseline-bin'])) {
      throw new Error(`no baseline npm-reflink binary at '${values['baseline-bin']}'`);
    }
  }
  values.shrinkKinds = parseShrinkKinds(values['shrink-kind']);
  return values;
}

const caseOf = (seed) =>
  KNOWN_CASES.find((testCase) => testCase.seed === seed) ??
  lifecycleCase(seed) ??
  (seed.startsWith(RESOLVER_SEED) ? resolverCase(seed) : historicalCase(seed));

/** The cases to run, in order. Endless with --minutes and no --cases. */
function* cases({ seed: seeds, case: file, known, resolver, base, cases: limit, minutes }) {
  if (file) {
    const replay = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (lifecycleCase(replay.seed) && !isLifecycleCase(replay)) {
      throw new Error(`refusing modified lifecycle project '${replay.seed}'`);
    }
    yield replay;
    return;
  }
  if (known) yield* KNOWN_CASES;
  if (resolver) yield* FIXED_SEEDS.map(caseOf);
  for (const seed of seeds) yield caseOf(seed);
  if ((known || seeds.length > 0) && !limit && !minutes) return;
  const count = Number(limit ?? (minutes ? Infinity : 30));
  for (let index = 0; index < count; index += 1) yield caseOf(`${resolver ? RESOLVER_SEED : ''}${base}-${index}`);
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

function writeFailure(out, name, { original, small, result, text, differences }) {
  const dir = path.join(out, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'case.json'), `${JSON.stringify(small, null, 2)}\n`);
  fs.writeFileSync(path.join(dir, 'original.json'), `${JSON.stringify(original, null, 2)}\n`);
  if (result.lockfile) fs.writeFileSync(path.join(dir, 'package-lock.json'), result.lockfile);
  const lines = differences.map(({ kind, text: line }) => `[${kind}] ${line}`);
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
    if (values.ci && npms[0].version !== CI_NPM) throw new Error(`--ci requires npm ${CI_NPM}`);
    if (values.history && npms.some(({ version }, index) => version !== values.npm[index])) {
      throw new Error('--history requires the recorded npm versions');
    }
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
        ...(values['assert-no-hardlinks'] ? { NPM_REFLINK_HARDLINKS: '0' } : {}),
      };
      const sandbox = new GeneratedSandbox({ workDir: path.join(workDir, `job-${id}`), bin: values.bin, env });
      await sandbox.prepare();
      const baselineSandbox = values['baseline-bin']
        ? new GeneratedSandbox({ workDir: path.join(workDir, `job-${id}-baseline`), bin: values['baseline-bin'], env })
        : null;
      if (baselineSandbox) await baselineSandbox.prepare();
      for (let next = queue.next(); !next.done && !broken && Date.now() < deadline; next = queue.next()) {
        const testCase = next.value;
        if (!hasCpusFor(testCase)) {
          console.log(`${testCase.seed}: not run, it needs ${testCase.cpus} CPUs`);
          continue;
        }
        // History pins each project to one npm. Explicit seeds otherwise run on every npm.
        let chosen = npms;
        if (values.history) chosen = npms.filter(({ version }) => version === values.projects.get(testCase.seed));
        else if (testCase.npm) chosen = npms.filter(({ version }) => appliesTo(testCase, version));
        else if (!values.seed.includes(testCase.seed) && !values.case) chosen = [npms[index++ % npms.length]];
        for (const npm of chosen) {
          sandbox.useNpm(npm.binDir);
          const runner = new CaseRunner({
            sandbox,
            registry,
            npmVersion: npm.version,
            npmMajor: npm.major,
            control: values.control,
            assertNoHardlinks: Boolean(values['assert-no-hardlinks']),
          });
          let baselineRunner = null;
          if (baselineSandbox) {
            baselineSandbox.useNpm(npm.binDir);
            baselineRunner = new CaseRunner({
              sandbox: baselineSandbox,
              registry,
              npmVersion: npm.version,
              npmMajor: npm.major,
              isBaseline: true,
              assertNoHardlinks: Boolean(values['assert-no-hardlinks']),
            });
          }
          results.push(await check(runner, baselineRunner, testCase, npm.version));
        }
      }
    };
    const recordFailure = async (runner, baselineRunner, entry, testCase, result, npm, paths = []) => {
      const originalStep = paths[0]?.step ?? result.steps.length;
      const originalPath = result.steps[originalStep - 1]?.path ?? { status: 'missing', reason: result.reason };
      const originalSignature = paths.length ? paths.map(({ text }) => text) : signatureOf(result);
      let small = testCase;
      let finalResult = result;
      let shrunkAccepted = false;
      if (!values['no-shrink'] && !isLifecycleCase(testCase) && !paths.length) {
        const requiredSignatures = values.shrinkKinds.length === 0 ? (entry.triage?.newSignatures ?? []) : [];
        const until = Math.min(deadline, Date.now() + SHRINK_MINUTES * 60_000);
        const shrunk = await shrink(testCase, result, {
          run: (c, o) => runner.run(c, o),
          deadline: until,
          shrinkKinds: values.shrinkKinds,
          requiredSignatures,
        });
        if (shrunk.tries > 0) {
          const again = await runner.run(shrunk.testCase);
          const valid = await verifyShrunkRegression({
            originalResult: result,
            candidateCase: shrunk.testCase,
            candidateResult: again,
            headRunner: runner,
            baselineRunner,
            shrinkKinds: values.shrinkKinds,
            requiredSignatures,
            control: values.control,
          });
          if (valid) {
            [small, finalResult] = [shrunk.testCase, again];
            shrunkAccepted = true;
          }
        }
      }
      const step = paths[0]?.step ?? finalResult.steps.length;
      const differences = [...paths, ...(finalResult.steps.at(-1)?.differences ?? [])];
      const signature = paths.length ? paths.map(({ text }) => text) : signatureOf(finalResult);
      const takenPath = finalResult.steps[step - 1]?.path ?? { status: 'missing', reason: result.reason };
      const originalChanged =
        shrunkAccepted &&
        (step !== originalStep ||
          takenPath.status !== originalPath.status ||
          takenPath.reason !== originalPath.reason ||
          JSON.stringify(signature) !== JSON.stringify(originalSignature));
      entry.status = 'different';
      entry.failure = {
        signature,
        size: JSON.stringify(small).length,
        description: describeCase(small),
        path: takenPath,
        step,
        ...(originalChanged
          ? { original: { step: originalStep, path: originalPath, signature: originalSignature } }
          : {}),
        differences: prioritizeDifferences(differences)
          .slice(0, 12)
          .map((d) => ({ ...d, text: d.text.slice(0, 400) })),
        differenceCount: differences.length,
      };
      const [text] = failures([entry]);
      writeFailure(out, `${testCase.seed}-npm-${npm}`, { original: testCase, small, result: finalResult, text, differences });
      console.log(`\n${text}\n`);
    };
    const check = async (runner, baselineRunner, testCase, npm) => {
      const result = await runner.run(testCase);
      for (const [index, { expectedCode }] of testCase.steps.entries()) {
        if (!expectedCode) continue;
        const step = result.steps[index];
        if (!step && result.status === 'different') break;
        if (step?.code !== expectedCode) {
          const actual = step?.code ?? step?.exit ?? result.reason ?? 'missing step';
          throw new Error(`${testCase.seed}, npm ${npm}, step ${index + 1}: expected plain npm ${expectedCode}, got ${actual}`);
        }
      }
      const { status, reason } = result;
      const { seed, known, publicTarballs } = testCase;
      const entry = {
        seed,
        npm,
        known,
        publicTarballs,
        ...(values['assert-no-hardlinks'] ? { assertNoHardlinks: true } : {}),
        status,
        reason,
        steps: result.steps,
      };
      const expected = !values.control && !baselineRunner && values.seed.includes(seed) && npm === CI_NPM
        ? CI_PATHS.get(seed) : undefined;
      const paths = entry.steps.map(({ path: taken }) => taken.status).join(', ');
      const skips = seed.startsWith(RESOLVER_SEED) && !values.control ? resolverSkips(testCase, entry) : [];
      const mismatches = expected ? pathDifferences(entry, expected) : skips;
      if (mismatches.length) {
        if (baselineRunner) entry.triage = { verdict: 'new-regression' };
        await recordFailure(runner, null, entry, testCase, result, npm, mismatches);
      } else if (baselineRunner) {
        const triage = await triageCase({
          testCase,
          headResult: result,
          headRunner: runner,
          baselineRunner,
          control: values.control,
        });
        entry.triage = triage;
        if (triage.verdict === 'new-regression') {
          await recordFailure(runner, baselineRunner, entry, testCase, result, npm, triage.paths);
        } else if (triage.verdict === 'stopped') {
          entry.status = 'stopped';
          entry.failure = {
            stopped: known,
            signature: [`${nameOf(known)} no longer differs`],
            size: JSON.stringify(testCase).length,
            description: describeCase(testCase),
          };
          console.log(`\n${failures([entry])[0]}\n`);
        } else if (triage.verdict === 'pre-existing') {
          console.log(`${seed}, npm ${npm}: pre-existing (step ${triage.step}: ${triage.signature.join('; ')}) [${paths}]`);
        } else if (triage.verdict === 'npm-flake') {
          entry.status = 'identical';
          console.log(`${seed}, npm ${npm}: npm-flake (${triage.detail}) [${paths}]`);
        } else if (triage.verdict === 'known') {
          console.log(`${seed}, npm ${npm}: identical (known: ${triage.known.map(nameOf).join(', ')}) [${paths}]`);
        } else {
          const why = reason ? ` (${reason})` : '';
          console.log(`${seed}, npm ${npm}: ${entry.status}${why} [${paths}]`);
        }
      } else if (status === 'different') {
        await recordFailure(runner, null, entry, testCase, result, npm);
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
  const isDifferential = Boolean(values['baseline-bin']);
  fs.writeFileSync(path.join(out, 'results.json'), `${JSON.stringify(results)}\n`);
  if (isDifferential) {
    fs.writeFileSync(path.join(out, 'triage.json'), `${JSON.stringify(summarizeTriage(results), null, 2)}\n`);
  }
  const summary = renderSummary(results, { differential: isDifferential });
  fs.writeFileSync(path.join(out, 'summary.md'), summary);
  console.log(`\n${summary}`);
  if (values.history && (results.length !== values.seed.length || results.some(({ status }) => status === 'skipped'))) {
    console.error('Incomplete history replay: every selected project must be compared');
    return 1;
  }
  return exitCodeFor(results, { differential: isDifferential });
}

process.exitCode = await main();
