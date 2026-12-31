// Tests for differential baseline triage (--baseline-bin), targeted failure-kind shrinking
// (--shrink-kind), post-install hardlink gating (--assert-no-hardlinks), and exit-code gating.
// They start no npm. Run: node --test scripts/generated-parity/triage.test.mjs

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { CaseRunner, sharedNodeModulesFiles } from './compare-case.mjs';
import { generateCase } from './generate.mjs';
import { CI_PATHS, pathDifferences, resolverSkips } from './paths.mjs';
import { failsLike, matchesShrinkKinds, parseShrinkKinds, shrink, signatureOf } from './shrink.mjs';
import { failures, renderSummary, replay } from './summary.mjs';
import {
  crossPlainDifferences,
  exitCodeFor,
  noiseExplainsDiff,
  sameFailure,
  summarizeTriage,
  triageCase,
  verifyShrunkRegression,
} from './triage.mjs';

const RUN_MJS = fileURLToPath(new URL('./run.mjs', import.meta.url));
const HASH = 'a'.repeat(64);
const BASE_TREE = `f package.json 0644 1 ${HASH} links=1\n`;

function makeSandbox(workDir, responder) {
  return {
    workDir,
    checkout: path.join(workDir, 'project'),
    logs: path.join(workDir, 'logs'),
    tmp: path.join(workDir, 'tmp'),
    remove: async (...names) => names.forEach((name) => fs.rmSync(path.join(workDir, name), { recursive: true, force: true })),
    npmIn: responder,
  };
}

function minimalCase(steps = [{ edits: [], run: ['ci'] }], extra = {}) {
  return {
    seed: 'test-seed',
    npmrc: {},
    packages: {},
    files: { 'package.json': { name: 'project' } },
    steps,
    ...extra,
  };
}

const makeRun = ({ exit = 0, stdout = '', stderr = '', tree = BASE_TREE, locks = {} } = {}) => ({
  exit,
  stdout,
  stderr,
  tree,
  locks,
});

function runnerFor(workDir, responder, opts = {}) {
  return new CaseRunner({
    sandbox: makeSandbox(workDir, responder),
    registry: { serve() {} },
    npmVersion: '11.21.3',
    npmMajor: 11,
    ...opts,
  });
}

test('differential triage classifies new-regression, pre-existing, npm-flake, known, and stopped', async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-triage-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const headDir = path.join(root, 'head');
  const baseDir = path.join(root, 'base');
  fs.mkdirSync(headDir);
  fs.mkdirSync(baseDir);

  const testCase = minimalCase();
  const missingFile = `${BASE_TREE}f node_modules/a/index.js 0644 1 ${HASH} links=1\n`;
  const okHook = '[npm-reflink] fast-path status=done\n';

  // 1. new-regression: baseline matches plain npm, head differs consistently, plain npm is stable.
  {
    let headPlainCalls = 0;
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) {
        headPlainCalls += 1;
        return makeRun({ tree: missingFile });
      }
      return makeRun({ stderr: okHook, tree: BASE_TREE });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: missingFile });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'new-regression');
    assert.equal(verdict.baselineStatus, 'identical');
    assert.equal(verdict.plainRepeats, 2);
    assert.equal(headPlainCalls, 4, 'initial + CaseRunner repeat + 2 stability repeats');
  }

  // 2. pre-existing: baseline reproduces the exact same difference against plain npm.
  {
    let headPlainCalls = 0;
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) {
        headPlainCalls += 1;
        return makeRun({ tree: missingFile });
      }
      return makeRun({ stderr: okHook, tree: BASE_TREE });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: hook ? BASE_TREE : missingFile });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'pre-existing');
    assert.equal(verdict.baselineStatus, 'different');
    assert.equal(verdict.plainRepeats, 0, 'skips extra plain stability repeats when baseline matches failure');
    assert.equal(headPlainCalls, 2);
  }

  // 3. new-regression when baseline fails differently (never mask a new bug behind an unrelated pre-existing one).
  {
    const bothFiles = `${missingFile}f node_modules/b/index.js 0644 1 ${HASH} links=1\n`;
    const withoutA = `${BASE_TREE}f node_modules/b/index.js 0644 1 ${HASH} links=1\n`;
    const withoutB = missingFile;
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: hook ? withoutA : bothFiles });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: hook ? withoutB : bothFiles });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'new-regression');
    assert.equal(verdict.baselineStatus, 'different');
  }

  // 4. npm-flake caught during CaseRunner's own repeat (baseline is never invoked).
  {
    let plainCalls = 0;
    let baselineCalled = false;
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) {
        plainCalls += 1;
        return makeRun({ tree: plainCalls === 1 ? missingFile : BASE_TREE });
      }
      return makeRun({ stderr: okHook, tree: BASE_TREE });
    });
    const baselineRunner = {
      run: async () => {
        baselineCalled = true;
        throw new Error('baseline should not run on an already-settled npm flake');
      },
    };
    const headResult = await headRunner.run(testCase);
    assert.equal(headResult.status, 'identical');
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'npm-flake');
    assert.equal(baselineCalled, false);
  }

  // 5. npm-flake caught via plain-npm disagreement between head and baseline sandboxes.
  {
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: hook ? BASE_TREE : missingFile });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      // Baseline's plain npm produces BASE_TREE, proving plain npm itself flips between missingFile and BASE_TREE.
      return makeRun({ stderr: hook ? okHook : '', tree: BASE_TREE });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'npm-flake');
    assert.equal(verdict.plainRepeats, 0);
  }

  // 6. npm-flake caught on stability repeat when baseline matched plain npm.
  {
    let headPlainCalls = 0;
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) {
        headPlainCalls += 1;
        // Runs 1, 2, and 3 produce missingFile; stability repeat 2 (call 4) flips to BASE_TREE.
        return makeRun({ tree: headPlainCalls === 4 ? BASE_TREE : missingFile });
      }
      return makeRun({ stderr: okHook, tree: BASE_TREE });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: missingFile });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'npm-flake');
    assert.equal(verdict.plainRepeats, 2);
  }

  // 7. known: difference matched known-issues.mjs (baseline is never invoked).
  {
    let baselineCalled = false;
    const audited = '\nadded 1 package, and audited 2 packages in 1s\n\nfound 0 vulnerabilities\n';
    const plainOut = '\nadded 1 package in 1s\n';
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stdout: hook ? plainOut : audited, stderr: hook ? okHook : '' });
    });
    const baselineRunner = {
      run: async () => {
        baselineCalled = true;
        throw new Error('baseline should not run for a known difference');
      },
    };
    const headResult = await headRunner.run(testCase);
    assert.equal(headResult.status, 'identical');
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'known');
    assert.deepEqual(verdict.known, ['no audit on the Fast-Path']);
    assert.equal(baselineCalled, false);
  }

  // 8. stopped: a --known case no longer reproduces its known difference.
  {
    const knownCase = minimalCase(undefined, { known: 271 });
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '' });
    });
    const headResult = await headRunner.run(knownCase);
    const verdict = await triageCase({ testCase: knownCase, headResult, headRunner, baselineRunner: {} });
    assert.equal(verdict.verdict, 'stopped');
    assert.equal(verdict.known, 271);
  }

  // 9. mixed pre-existing + plain-npm flake on the same step still resolves as pre-existing.
  {
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) return makeRun({ stderr: 'npm warn cleanup ENOENT race\n', tree: missingFile });
      return makeRun({ stderr: okHook, tree: BASE_TREE });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ stderr: hook ? okHook : '', tree: hook ? BASE_TREE : missingFile });
    });
    const headResult = await headRunner.run(testCase);
    const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(verdict.verdict, 'pre-existing');
  }
});

test('cross-sandbox plain comparison normalizes workDir and sameFailure normalizes loopback ports', () => {
  const headRun = makeRun({ stderr: 'npm warn cache /work/head/npm/cache\n' });
  const baseRun = makeRun({ stderr: 'npm warn cache /work/base/npm/cache\n' });
  assert.equal(crossPlainDifferences([headRun], '/work/head', [baseRun], '/work/base', 0).size, 0);

  const diffAt = (port, extra = []) => ({
    status: 'different',
    steps: [{
      run: ['ci'],
      path: { status: 'done' },
      differences: [
        { kind: 'stderr', text: `+ npm error 404 http://127.0.0.1:${port}/pkg`, intermittent: false },
        ...extra,
      ],
    }],
  });
  assert.equal(sameFailure(diffAt(41001), diffAt(52002)), true);
  assert.equal(
    sameFailure(diffAt(41001, [{ kind: 'exit', text: 'exit 0 -> 1' }]), diffAt(52002)),
    false,
    'extra difference on head must not be classified as pre-existing',
  );
  assert.equal(
    sameFailure(diffAt(41001), diffAt(52002, [{ kind: 'exit', text: 'exit 0 -> 1' }])),
    true,
    'subset of baseline differences is still pre-existing',
  );
});

test('parseShrinkKinds and matchesShrinkKinds handle aliases, exact kinds, and invalid input', () => {
  assert.deepEqual(parseShrinkKinds(['mode', 'bin,lockfile', 'mode']), ['mode', 'bin', 'lockfile']);
  assert.throws(() => parseShrinkKinds(['not-a-kind']), /unknown --shrink-kind 'not-a-kind'/);

  const modeDiff = { kind: 'node_modules', text: '~ node_modules/a/cli.js: mode 0755 -> 0644' };
  const treeDiff = { kind: 'node_modules', text: '- f node_modules/a/index.js 0644 1 aaa links=1' };
  const binDiff = { kind: 'bin-links', text: '- l node_modules/.bin/cli -> ../a/cli.js' };
  const lockDiff = { kind: 'package-lock', text: 'package-lock.json: ["packages"]["node_modules/a"]["dev"]: true -> (absent)' };
  const hiddenDiff = { kind: 'hidden-lockfile', text: 'node_modules/.package-lock.json: ["packages"]["node_modules/a"]["dev"]: true -> (absent)' };
  const warnDiff = { kind: 'stderr', text: '- npm warn deprecated a@1.0.0: old' };
  const hardlinkDiff = { kind: 'hardlinks', text: '~ node_modules/a/index.js: unexpected hardlink (links=2) with NPM_REFLINK_HARDLINKS=0' };

  assert.equal(matchesShrinkKinds(modeDiff, ['mode']), true);
  assert.equal(matchesShrinkKinds(treeDiff, ['mode']), false);
  assert.equal(matchesShrinkKinds(treeDiff, ['tree']), true);
  assert.equal(matchesShrinkKinds(binDiff, ['tree']), true);
  assert.equal(matchesShrinkKinds(binDiff, ['bin']), true);
  assert.equal(matchesShrinkKinds(binDiff, ['bin-links']), true);
  assert.equal(matchesShrinkKinds(lockDiff, ['lockfile']), true);
  assert.equal(matchesShrinkKinds(hiddenDiff, ['lockfile']), true);
  assert.equal(matchesShrinkKinds(hiddenDiff, ['hidden-lockfile']), true);
  assert.equal(matchesShrinkKinds(lockDiff, ['hidden-lockfile']), false);
  assert.equal(matchesShrinkKinds(warnDiff, ['output']), true);
  assert.equal(matchesShrinkKinds(warnDiff, ['mode']), false);
  assert.equal(matchesShrinkKinds(hardlinkDiff, ['hardlinks']), true);
});

test('--shrink-kind locks onto mode differences without collapsing onto unrelated warnings', async () => {
  let testCase;
  const culprit = ({ packages, files }) =>
    Object.keys(files['package.json'].dependencies ?? {}).find((name) =>
      Object.values(packages[name] ?? {}).some(({ peerDependencies }) => peerDependencies),
    );
  for (let i = 0; !testCase; i += 1) {
    const candidate = generateCase(`shrink-kind-${i}`);
    candidate.steps = candidate.steps.filter(({ run: [command] }) => command === 'install').slice(0, 1);
    if (culprit(candidate) && Object.keys(candidate.packages).length > 5) testCase = candidate;
  }

  // Every candidate emits an unrelated stderr warning; only candidates keeping `culprit` emit the mode diff.
  const run = async (candidate) => {
    const diffs = [{ kind: 'stderr', text: '- npm warn deprecated unrelated@1.0.0: noise', intermittent: false }];
    const found = culprit(candidate);
    if (candidate.steps.at(-1).run[0] === 'install' && found) {
      diffs.push({ kind: 'node_modules', text: `~ node_modules/${found}/cli.js: mode 0755 -> 0644`, intermittent: false });
    }
    return {
      status: 'different',
      lockfile: null,
      steps: [{ run: ['install'], path: { status: 'done' }, known: [], differences: diffs }],
    };
  };

  const initial = await run(testCase);

  // Without --shrink-kind, shrinking can drop the mode bug because the stderr warning alone still matches.
  const unrestricted = await shrink(testCase, initial, { run, deadline: Infinity });
  assert.equal(culprit(unrestricted.testCase), undefined, 'default shrink collapses onto the easier stderr warning');

  // With --shrink-kind mode, the shrinker preserves the mode diff and strips everything else.
  const targeted = await shrink(testCase, initial, { run, deadline: Infinity, shrinkKinds: ['mode'] });
  assert.ok(culprit(targeted.testCase), 'targeted shrink kept the package causing the mode diff');
  assert.equal(Object.keys(targeted.testCase.packages).length, 2);
  assert.ok(JSON.stringify(targeted.testCase).length < JSON.stringify(testCase).length / 3);

  // If the original result has no differences matching shrinkKinds, shrink exits immediately without running.
  const noMatch = await shrink(testCase, initial, { run, deadline: Infinity, shrinkKinds: ['exit'] });
  assert.equal(noMatch.tries, 0);
  assert.equal(noMatch.testCase, testCase);

  // Targeted failsLike rejects a candidate that introduces a different signature of the same kind.
  const lockA = {
    status: 'different',
    steps: [{ run: ['ci'], path: { status: 'done' }, differences: [{ kind: 'package-lock', text: 'package-lock.json: ["packages"]["node_modules/a"]["dev"]: true -> (absent)' }] }],
  };
  const lockB = {
    status: 'different',
    steps: [{ run: ['ci'], path: { status: 'done' }, differences: [{ kind: 'package-lock', text: 'package-lock.json: ["packages"]["node_modules/a"]["peer"]: true -> (absent)' }] }],
  };
  assert.equal(failsLike(lockA, lockB, { shrinkKinds: ['lockfile'] }), false);
  assert.deepEqual(signatureOf(initial, { shrinkKinds: ['mode'] }), ['install done: node_modules ~ n mode']);
});

test('--assert-no-hardlinks flags shared node_modules files on exit 0 and skips npm-rejected steps', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-hardlinks-'));
  t.after(() => fs.rmSync(workDir, { recursive: true, force: true }));

  const treeWithShared = [
    `f package.json 0644 1 ${HASH} links=2`,
    `f node_modules/a/my file.js 0444 1 ${HASH} links=2`,
    `f packages/w/node_modules/b/index.js 0444 1 ${HASH} links=3`,
    `f node_modules/c/index.js 0644 1 ${HASH} links=1`,
  ].join('\n') + '\n';
  assert.deepEqual(
    [...sharedNodeModulesFiles(treeWithShared)],
    [
      ['node_modules/a/my file.js', 2],
      ['packages/w/node_modules/b/index.js', 3],
    ],
  );

  const okHook = '[npm-reflink] fast-path status=done\n';
  const plainTree = `${BASE_TREE}f node_modules/a/index.js 0644 1 ${HASH} links=1\n`;
  const hardlinkedTree = `${BASE_TREE}f node_modules/a/index.js 0444 1 ${HASH} links=2\n`;

  // On a step where plain npm succeeded (exit 0), a remaining hardlink in node_modules fails parity.
  {
    const runner = runnerFor(
      workDir,
      async ({ hook, dir }) => {
        if (dir === 'lock') return makeRun();
        return makeRun({ exit: 0, stderr: hook ? okHook : '', tree: hook ? hardlinkedTree : plainTree });
      },
      { assertNoHardlinks: true },
    );
    const result = await runner.run(minimalCase());
    assert.equal(result.status, 'different');
    assert.equal(result.steps[0].differences[0].kind, 'hardlinks');
    assert.match(result.steps[0].differences[0].text, /node_modules\/a\/index\.js: unexpected hardlink \(links=2\)/);
  }

  // On a step where plain npm rejected the install (exit !== 0), the hardlink assertion is skipped
  // so untouched pre-existing hardlinked files never cause false positives.
  {
    const runner = runnerFor(
      workDir,
      async ({ hook, dir }) => {
        if (dir === 'lock') return makeRun();
        return makeRun({
          exit: 1,
          stderr: `${hook ? okHook : ''}npm error code ERESOLVE\n`,
          tree: hook ? hardlinkedTree : plainTree,
        });
      },
      { assertNoHardlinks: true },
    );
    const result = await runner.run(minimalCase());
    assert.equal(result.status, 'identical');
  }

  // In --control mode, the hook-specific hardlink assertion does not fire.
  {
    const runner = runnerFor(
      workDir,
      async ({ dir }) => {
        if (dir === 'lock') return makeRun();
        return makeRun({ exit: 0, tree: hardlinkedTree });
      },
      { assertNoHardlinks: true, control: true },
    );
    const result = await runner.run(minimalCase());
    assert.equal(result.status, 'identical');
  }
});

test('exit-code gating, triage JSON summary, and Markdown triage table', () => {
  const step = { run: ['ci'], exit: 0, path: { status: 'done' }, known: [], differences: [] };
  const failure = {
    signature: ['ci done: exit 0 -> 1'],
    size: 10,
    step: 1,
    path: { status: 'done' },
    description: 'registry:',
    differences: [{ kind: 'exit', text: 'exit 0 -> 1', intermittent: false }],
    differenceCount: 1,
  };

  const nonRegressing = [
    { seed: 's-ok', npm: '11.21.3', status: 'identical', steps: [step], triage: { verdict: 'identical' } },
    { seed: 's-known', npm: '11.21.3', status: 'identical', steps: [step], triage: { verdict: 'known', known: ['no audit on the Fast-Path'] } },
    { seed: 's-pre', npm: '11.21.3', status: 'different', steps: [step], triage: { verdict: 'pre-existing', step: 1, signature: ['ci done: exit 0 -> 1'] } },
    { seed: 's-flake', npm: '11.21.3', status: 'identical', steps: [step], triage: { verdict: 'npm-flake', detail: 'plain npm disagreed' } },
  ];

  // Differential mode exits 0 when only pre-existing, npm-flake, known, and identical are present.
  assert.equal(exitCodeFor(nonRegressing, { differential: true }), 0);

  // Differential mode exits 1 on new-regression, stopped known case, or 0 compared.
  const withRegression = [
    ...nonRegressing,
    {
      seed: 's-reg',
      npm: '11.21.3',
      status: 'different',
      steps: [step],
      failure,
      triage: { verdict: 'new-regression', step: 1, signature: ['ci done: exit 0 -> 1'], detail: 'baseline matched plain npm' },
    },
  ];
  assert.equal(exitCodeFor(withRegression, { differential: true }), 1);
  assert.equal(
    exitCodeFor(
      [...nonRegressing, { seed: 'k-1', npm: '11.21.3', known: 271, status: 'stopped', steps: [step], triage: { verdict: 'stopped', known: 271 } }],
      { differential: true },
    ),
    1,
  );
  assert.equal(exitCodeFor([{ seed: 's-skip', npm: '11.21.3', status: 'skipped', steps: [] }], { differential: true }), 1);

  // Default mode (without --baseline-bin) keeps existing behavior.
  assert.equal(exitCodeFor([{ seed: 's-1', npm: '11.21.3', status: 'different', steps: [step], failure }]), 1);
  assert.equal(exitCodeFor([{ seed: 's-1', npm: '11.21.3', status: 'identical', steps: [step] }]), 0);

  const json = summarizeTriage(withRegression);
  assert.deepEqual(json.counts, {
    'new-regression': 1,
    'pre-existing': 1,
    'npm-flake': 1,
    known: 1,
    stopped: 0,
    identical: 1,
    skipped: 0,
  });
  assert.equal(json.byVerdict['new-regression'][0].seed, 's-reg');
  assert.equal(json.byVerdict['pre-existing'][0].seed, 's-pre');

  const md = renderSummary(withRegression, { differential: true });
  assert.match(md, /### Differential triage/);
  assert.match(md, /\| `new-regression` \| 1 \| `s-reg` \(npm 11\.21\.3\) \|/);
  assert.match(md, /\| `pre-existing` \| 1 \| `s-pre` \(npm 11\.21\.3\) \|/);
  assert.match(md, /\| `npm-flake` \| 1 \| `s-flake` \(npm 11\.21\.3\) \|/);
  assert.match(md, /\| `known` \| 1 \| `s-known` \(npm 11\.21\.3\) \|/);
  assert.match(md, /\[new-regression\] seed s-reg, npm 11\.21\.3/);

  // Without differential triage, the summary omits the differential table.
  const plainMd = renderSummary([{ seed: 's-1', npm: '11.21.3', status: 'identical', steps: [step] }]);
  assert.doesNotMatch(plainMd, /### Differential triage/);
});

test('run.mjs CLI validates --baseline-bin, --shrink-kind, and --assert-no-hardlinks flags', () => {
  const help = spawnSync(process.execPath, [RUN_MJS, '--help'], { encoding: 'utf8' });
  assert.equal(help.status, 0);
  assert.match(help.stdout, /--baseline-bin/);
  assert.match(help.stdout, /--shrink-kind/);
  assert.match(help.stdout, /--assert-no-hardlinks/);

  const badKind = spawnSync(process.execPath, [RUN_MJS, '--bin', process.execPath, '--shrink-kind', 'bogus'], { encoding: 'utf8' });
  assert.notEqual(badKind.status, 0);
  assert.match(badKind.stderr, /unknown --shrink-kind 'bogus'/);

  const conflict = spawnSync(
    process.execPath,
    [RUN_MJS, '--bin', process.execPath, '--baseline-bin', process.execPath, '--control'],
    { encoding: 'utf8' },
  );
  assert.notEqual(conflict.status, 0);
  assert.match(conflict.stderr, /--baseline-bin cannot be combined with --control/);
});

test('replay and failure reports preserve the hardlink and differential checks', () => {
  assert.equal(
    replay({ seed: 's-1', npm: '11.21.3' }),
    'node scripts/generated-parity/run.mjs --npm 11.21.3 --seed s-1',
  );
  assert.equal(
    replay({ seed: 's-1', npm: '11.21.3', assertNoHardlinks: true }),
    'node scripts/generated-parity/run.mjs --npm 11.21.3 --seed s-1 --assert-no-hardlinks',
  );

  const step = { run: ['ci'], exit: 0, path: { status: 'done' }, known: [], differences: [] };
  const hardlinkFailure = {
    signature: ['ci done: hardlinks ~'],
    size: 10,
    step: 1,
    path: { status: 'done' },
    description: 'registry:',
    differences: [{ kind: 'hardlinks', text: '~ node_modules/a/x.js: unexpected hardlink (links=2) with NPM_REFLINK_HARDLINKS=0', intermittent: false }],
    differenceCount: 1,
  };
  const withFlag = { seed: 's-hl', npm: '11.21.3', assertNoHardlinks: true, status: 'different', steps: [step], failure: hardlinkFailure };
  const withoutFlag = { seed: 's-plain', npm: '11.21.3', status: 'different', steps: [step], failure: hardlinkFailure };

  assert.match(failures([withFlag])[0], /reproduce: node scripts\/generated-parity\/run\.mjs --npm 11\.21\.3 --seed s-hl --assert-no-hardlinks/);
  assert.match(renderSummary([withFlag]), /--seed s-hl --assert-no-hardlinks/);
  assert.doesNotMatch(failures([withoutFlag])[0], /--assert-no-hardlinks/);
  assert.doesNotMatch(renderSummary([withoutFlag]), /--assert-no-hardlinks|--baseline-bin/);
  const paths = [{ kind: 'path', step: 1, text: 'expected done, actual fallback' }];
  const differential = {
    ...withFlag,
    failure: { ...hardlinkFailure, differences: paths },
    triage: { verdict: 'new-regression', paths },
  };
  assert.match(renderSummary([differential]), /--seed s-hl --assert-no-hardlinks --baseline-bin "\$BASELINE_BIN"/);
});

test('plain-npm content fluctuation never hides a missing file on head', async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-noise-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const headDir = path.join(root, 'head');
  const baseDir = path.join(root, 'base');
  fs.mkdirSync(headDir);
  fs.mkdirSync(baseDir);

  const hashB = 'b'.repeat(64);
  const fileA = `${BASE_TREE}f node_modules/a/index.js 0644 1 ${HASH} links=1\n`;
  const fileB = `${BASE_TREE}f node_modules/a/index.js 0644 1 ${hashB} links=1\n`;
  const okHook = '[npm-reflink] fast-path status=done\n';

  assert.equal(
    noiseExplainsDiff(
      { kind: 'node_modules', text: `- f node_modules/a/index.js 0644 1 ${HASH} links=1` },
      { kind: 'node_modules', text: `~ node_modules/a/index.js: contents differ (1 ${HASH} -> 1 ${hashB})` },
    ),
    false,
    'content fluctuation must not explain a missing file',
  );
  assert.equal(
    noiseExplainsDiff(
      { kind: 'node_modules', text: `- f node_modules/a/index.js 0644 1 ${HASH} links=1` },
      { kind: 'node_modules', text: `- f node_modules/a/index.js 0644 1 ${HASH} links=1` },
    ),
    true,
  );

  // Plain npm fluctuates file contents between head (fileA) and baseline (fileB), while head omits the file completely.
  const testCase = minimalCase();
  const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
    if (dir === 'lock') return makeRun();
    return makeRun({ stderr: hook ? okHook : '', tree: hook ? BASE_TREE : fileA });
  });
  const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
    if (dir === 'lock') return makeRun();
    return makeRun({ stderr: hook ? okHook : '', tree: fileB });
  });
  const headResult = await headRunner.run(testCase);
  const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
  assert.equal(verdict.verdict, 'new-regression');

  // Later plain-npm repeats must not overwrite an earlier matching shape on the same key:
  // both orders of [exit 1 silent, exit 2 + line A] must classify as npm-flake.
  for (const [label, repeats] of [
    ['exit-1 then exit-2+A', [{ exit: 1, stderr: '' }, { exit: 2, stderr: 'npm warn line A\n' }]],
    ['exit-2+A then exit-1', [{ exit: 2, stderr: 'npm warn line A\n' }, { exit: 1, stderr: '' }]],
  ]) {
    let plainCalls = 0;
    const orderHead = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) {
        plainCalls += 1;
        if (plainCalls <= 2) return makeRun({ exit: 0, stderr: '' });
        return makeRun(repeats[plainCalls - 3]);
      }
      return makeRun({ exit: 1, stderr: `${okHook}npm warn line A\n` });
    });
    const orderBase = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      return makeRun({ exit: 0, stderr: hook ? okHook : '' });
    });
    const res = await orderHead.run(testCase);
    const triaged = await triageCase({ testCase, headResult: res, headRunner: orderHead, baselineRunner: orderBase });
    assert.equal(triaged.verdict, 'npm-flake', label);
  }
});

test('differential shrinking preserves new regressions and rejects candidates that collapse to pre-existing', async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-shrink-triage-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const headDir = path.join(root, 'head');
  const baseDir = path.join(root, 'base');
  fs.mkdirSync(headDir);
  fs.mkdirSync(baseDir);

  const okHook = '[npm-reflink] fast-path status=done\n';
  const missingFile = `${BASE_TREE}f node_modules/a/index.js 0644 1 ${HASH} links=1\n`;
  const baselineWarn = 'npm warn pre-existing warning\n';

  // Both baseline and head omit baselineWarn, while head ALSO drops node_modules/a/index.js
  // whenever the project has package `a` in dependencies.
  const hasPkgA = (tc) => Boolean(tc.files['package.json']?.dependencies?.a);
  const makeRunners = (tcRef) => {
    const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) return makeRun({ stderr: baselineWarn, tree: missingFile });
      return makeRun({ stderr: okHook, tree: hasPkgA(tcRef.current) ? BASE_TREE : missingFile });
    });
    const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
      if (dir === 'lock') return makeRun();
      if (!hook) return makeRun({ stderr: baselineWarn, tree: missingFile });
      return makeRun({ stderr: okHook, tree: missingFile });
    });
    return { headRunner, baselineRunner };
  };

  const fullCase = minimalCase([{ edits: [], run: ['ci'] }], {
    files: { 'package.json': { name: 'project', dependencies: { a: '1.0.0' } } },
  });
  const reducedWithoutA = minimalCase([{ edits: [], run: ['ci'] }]);
  const tcRef = { current: fullCase };
  const { headRunner, baselineRunner } = makeRunners(tcRef);

  const headResult = await headRunner.run(fullCase);
  const triage = await triageCase({ testCase: fullCase, headResult, headRunner, baselineRunner });
  assert.equal(triage.verdict, 'new-regression');
  assert.deepEqual(triage.newSignatures, ['ci done: node_modules - f']);

  // Candidate that dropped package `a` keeps only the pre-existing warning -> must be rejected!
  tcRef.current = reducedWithoutA;
  const collapsedResult = await headRunner.run(reducedWithoutA);
  assert.equal(
    failsLike(headResult, collapsedResult, { requiredSignatures: triage.newSignatures }),
    false,
    'requiredSignatures stops shrink from collapsing onto the baseline warning',
  );
  assert.equal(
    await verifyShrunkRegression({
      originalResult: headResult,
      candidateCase: reducedWithoutA,
      candidateResult: collapsedResult,
      headRunner,
      baselineRunner,
    }),
    false,
    'verifyShrunkRegression rejects a candidate that re-triages as pre-existing even without requiredSignatures',
  );

  // Candidate that keeps package `a` still triages as new-regression -> accepted!
  tcRef.current = fullCase;
  assert.equal(
    await verifyShrunkRegression({
      originalResult: headResult,
      candidateCase: fullCase,
      candidateResult: headResult,
      headRunner,
      baselineRunner,
      requiredSignatures: triage.newSignatures,
    }),
    true,
  );
});

test('a lost Fast-Path fails even when fallback installs exactly what npm did', async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-paths-'));
  for (const name of ['head', 'base']) fs.mkdirSync(path.join(root, name));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const testCase = minimalCase([{ edits: [], run: ['ci'] }, { edits: [], run: ['install'] }]);
  const runner = (which, second) => runnerFor(path.join(root, which), async ({ hook }, cwd, { log }) => {
    const status = log.startsWith('2.') ? second : 'done';
    return makeRun({ stderr: hook ? `[npm-reflink] fast-path status=${status} reason="planted"\n` : '' });
  });
  const headRunner = runner('head', 'fallback');
  const headResult = await headRunner.run(testCase);
  assert.equal(headResult.status, 'identical', 'no baseline or pinned sequence');
  for (const [status, lost] of [['done', true], ['noop', true], ['fallback', false]]) {
    const baselineRunner = runner('base', status);
    const triage = await triageCase({ testCase, headResult, headRunner, baselineRunner });
    assert.equal(triage.verdict, lost ? 'new-regression' : 'identical', status);
    assert.equal(exitCodeFor([{ ...headResult, triage }], { differential: true }), Number(lost), status);
    if (lost) {
      assert.equal(triage.paths[0].text, `seed test-seed, step 2: expected ${status}, actual fallback, reason: planted`);
    }
  }
});

test('CI checks every path, including missing steps and changes between Fast-Paths', () => {
  const seed = 'g-58';
  const expected = CI_PATHS.get(seed);
  const steps = expected.map((status) => ({ path: { status } }));
  assert.deepEqual(pathDifferences({ seed, steps }, expected), []);
  steps[0].path = { status: 'fallback', reason: 'planted' };
  steps[1].path.status = 'done';
  steps.pop();
  const diffs = pathDifferences({ seed, steps }, expected);
  assert.deepEqual(diffs.map(({ step }) => step), [1, 2, 4]);
  assert.match(diffs[0].text, /seed g-58, step 1: expected done, actual fallback, reason: planted/);
  assert.match(diffs[2].text, /actual missing/);
  const stopped = { seed, status: 'different', steps: steps.slice(0, 1) };
  assert.equal(pathDifferences(stopped, expected).length, 1, 'a real difference stops comparison');
  assert.deepEqual(pathDifferences({ seed, steps: [steps[1]] }, ['noop'], { baseline: true }), []);
});

test('a resolver project whose installs never reach the resolver fails the run', () => {
  const planned = { steps: [{ edits: [] }, { edits: [{ remove: 'package-lock.json' }] }, { edits: [] }, { edits: [] }] };
  const seed = 'resolver:g-1';
  const ran = { status: 'done', resolver: 'resolved' };
  const steps = [{ path: { status: 'done' } }, { path: ran }, { path: { ...ran, status: 'done-after-resolve' } }, { path: { status: 'noop' } }];
  const skippedAt = (npm, changed) => {
    const all = steps.map((step, index) => changed[index] ?? step);
    return resolverSkips(planned, { seed, npm, steps: all }).map(({ step }) => step);
  };
  assert.deepEqual(skippedAt('12.2.3', {}), []);
  const withoutResolver = { 1: { path: { status: 'done' } }, 2: { path: { status: 'done-after-resolve' } } };
  assert.deepEqual(skippedAt('11.11.0', withoutResolver), [2, 3]);
  assert.deepEqual(skippedAt('11.10.9', withoutResolver), []);
});

test('differential shrinking keeps full-step usage context when classifying head-only signatures', async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-usage-triage-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const headDir = path.join(root, 'head');
  const baseDir = path.join(root, 'base');
  fs.mkdirSync(headDir);
  fs.mkdirSync(baseDir);

  const testCase = minimalCase();
  const fallbackHook = '[npm-reflink] fast-path status=fallback reason="planted"\n';
  const baselineStderr = `${fallbackHook}npm error Options:\n`;
  const headStderr = `${fallbackHook}npm error Options:\nnpm error   --global-style\n`;
  const headRunner = runnerFor(headDir, async ({ hook, dir }) => {
    if (dir === 'lock') return makeRun();
    return makeRun({ stderr: hook ? headStderr : '' });
  });
  const baselineRunner = runnerFor(baseDir, async ({ hook, dir }) => {
    if (dir === 'lock') return makeRun();
    return makeRun({ stderr: hook ? baselineStderr : '' });
  });
  const headResult = await headRunner.run(testCase);
  const verdict = await triageCase({ testCase, headResult, headRunner, baselineRunner });
  assert.equal(verdict.verdict, 'new-regression');
  assert.deepEqual(verdict.newSignatures, ['ci fallback: stderr + npm usage']);
  assert.equal(failsLike(headResult, headResult, { requiredSignatures: verdict.newSignatures }), true);
});
