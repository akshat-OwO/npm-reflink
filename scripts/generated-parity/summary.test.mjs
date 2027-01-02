// Tests for what a run reports: the summary, the issue of the nights and the text of a case.
// They start no npm. Run: node --test scripts/generated-parity/summary.test.mjs

import assert from 'node:assert/strict';
import test from 'node:test';
import { describeCase } from './project.mjs';
import { updateIssue } from './report.mjs';
import { classOf, signatureOf } from './shrink.mjs';
import { failures, prioritizeDifferences, renderSummary } from './summary.mjs';

const HASH = 'a'.repeat(64);

const failure = (signature, size) => ({
  signature: [signature],
  size,
  step: 1,
  path: { status: 'done' },
  description: 'registry:\n  a@1.0.0 {}',
  differences: [{ kind: 'exit', text: 'exit 1 -> 0', intermittent: false }],
  differenceCount: 1,
});
const step = (status, exit = 0) => ({ run: ['ci'], exit, path: { status }, known: [], differences: [] });

test('the summary counts Fast-Path installs by npm and step, and shows each kind once', () => {
  const text = renderSummary([
    { seed: 's-1', npm: '11.1.0', status: 'identical', steps: [step('done'), step('fallback'), step('fallback', 1)] },
    { seed: 's-2', npm: '11.1.0', status: 'different', steps: [step('done')], failure: failure('x', 9) },
    { seed: 's-3', npm: '11.1.0', status: 'different', steps: [step('done')], failure: failure('x', 5) },
  ]);
  assert.match(text, /3 projects: \*\*1 identical, 2 different, 0 skipped\*\*/);
  assert.match(text, /did 3 of the 4 installs that succeed with plain npm \(75%\)/);
  assert.match(text, /\| 11\.1\.0 \| cold ci \| 3 \| 3 \| 100% \|/);
  assert.match(text, /\| 11\.1\.0 \| ci \| 1 \| 0 \| 0% \| fallback 1 \|/);
  assert.match(text, /seed s-3, npm 11\.1\.0/);
  assert.match(text, /--npm 11\.1\.0 --seed s-3/);
  assert.match(text, /Same kind of difference: s-2\./);
  assert.doesNotMatch(text, /seed s-2, npm/);

  const fell = (reason, publicTarballs) => ({
    seed: 's-4', npm: '11.1.0', status: 'identical', publicTarballs,
    steps: [{ ...step('fallback'), path: { status: 'fallback', reason } }],
  });
  const stopped = { stopped: 271, signature: ['#271 no longer differs'], size: 1, description: 'registry:' };
  const more = renderSummary([
    fell('cache-miss', true), fell('cache-miss', false), fell('existing-tree: link `node_modules/a` is new', false),
    fell('detached packages/a/node_modules/mu_1', false),
    { seed: 'known-271', npm: '11.1.0', known: 271, status: 'stopped', steps: [step('done')], failure: stopped },
  ]);
  assert.match(more, /\| cache-miss \| yes \| 1 \|/);
  assert.match(more, /\| cache-miss \| \*\*no\*\* \| 1 \|/);
  assert.match(more, /\| existing-tree: link `\.\.\.` is new \| yes \| 1 \|/);
  assert.match(more, /\| detached packages\/a\/\.\.\. \| yes \| 1 \|/);
  assert.match(more, /did 0 of the 4 installs/, 'a known case does not count for the share');
  assert.match(more, /Of these, 1 check a known difference\. \*\*1\*\* no longer differ\./);
  assert.match(more, /known-271, npm 11\.1\.0: #271 no longer differs/);
});

test('one issue collects what the nights find', async () => {
  let issue = null;
  const calls = [];
  const api = async (method, route, body) => {
    calls.push(`${method} ${route.split('?')[0]}`);
    if (method === 'GET') {
      const pasted = { number: 1, user: { login: 'someone' }, body: '<!-- generated-parity-state [] -->' };
      return issue ? [pasted, issue] : [pasted];
    }
    if (route === '/issues') issue = { number: 7, user: { login: 'github-actions[bot]' }, ...body };
    if (method === 'PATCH') Object.assign(issue, body);
    return issue;
  };
  const night = (...signatures) =>
    signatures.map((name) => ({ seed: name, npm: '11.1.0', status: 'different', steps: [], failure: failure(name, 1) }));
  assert.equal(await updateIssue([], 'url', api), 'no differences');
  assert.equal(await updateIssue(night('a -->'), 'url', api), 'opened #7');
  assert.equal(await updateIssue(night('a -->'), 'url', api), 'updated #7: 0 new kinds');
  assert.equal(await updateIssue(night('b'), 'url', api), 'updated #7: 1 new kinds');
  assert.equal(await updateIssue(night('a -->'), 'url', api), 'updated #7: 0 new kinds');
  assert.equal(calls.filter((call) => call.endsWith('/comments')).length, 1);
  const many = night(...Array.from({ length: 400 }, (_, i) => `kind ${i} ${'x'.repeat(100)}`));
  await updateIssue(many, 'url', api);
  assert.ok(issue.body.length < 65_536, `${issue.body.length}`);
  assert.match(issue.body, /more kinds didn't fit/);
});

test('a case reads as a project a person can rebuild', () => {
  const text = describeCase({
    npmrc: { 'install-strategy': 'linked' },
    publicTarballs: false,
    packages: { a: { '1.0.0': { bin: 'cli.js', $bundled: { b: '1.0.0' }, $binMode: 0o644 } } },
    files: { 'package.json': { name: 'project' } },
    steps: [{ edits: [{ file: 'package.json', key: ['dependencies', 'a'], value: '^1.0.0' }, { remove: 'node_modules' }], run: ['install'] }],
  });
  assert.equal(
    text,
    [
      'registry:',
      '  a@1.0.0 {"bin":"cli.js"}  (tarball bundles b@1.0.0; bin files have mode 0644)',
      'project:',
      '  .npmrc install-strategy=linked',
      '  package.json {"name":"project"}',
      'steps, with the package-lock.json that plain `npm install` writes and no node_modules:',
      '  1. set package.json dependencies > a to ^1.0.0, then delete node_modules, then npm install',
    ].join('\n'),
  );
});

test('failures prioritize exit and error lines ahead of tree diffs and show original shrink metadata', () => {
  const treeDiffs = Array.from({ length: 14 }, (_, i) => ({
    kind: 'node_modules',
    text: `- f node_modules/pkg-${i}/index.js 0644 1 ${HASH} links=1`,
    intermittent: false,
  }));
  const mixed = [
    ...treeDiffs,
    { kind: 'hidden-lockfile', text: 'node_modules/.package-lock.json: ["packages"]["node_modules/a"]: 1 -> 2', intermittent: false },
    { kind: 'stderr', text: '- npm warn deprecated a@1.0.0: old', intermittent: false },
    { kind: 'stderr', text: '+ npm error code ERESOLVE', intermittent: false },
    { kind: 'exit', text: 'exit 0 -> 1', intermittent: false },
  ];
  const ordered = prioritizeDifferences(mixed);
  assert.equal(ordered[0].kind, 'exit');
  assert.equal(ordered[1].text, '+ npm error code ERESOLVE');
  assert.equal(ordered[2].text, '- npm warn deprecated a@1.0.0: old');

  const [report] = failures([
    {
      seed: 's-shrink',
      npm: '11.6.1',
      failure: {
        signature: ['ci done: exit 0 -> 1'],
        size: 10,
        step: 1,
        path: { status: 'done' },
        original: {
          step: 4,
          path: { status: 'done-after-resolve', reason: 'out of sync' },
          signature: ['install done-after-resolve: exit 0 -> 1', 'install done-after-resolve: node_modules - f'],
        },
        description: 'registry:\n  a@1.0.0 {}',
        differences: mixed,
        differenceCount: mixed.length,
      },
    },
  ]);
  assert.match(report, /original: step 4 \(done-after-resolve: out of sync\) \[install done-after-resolve: exit 0 -> 1; install done-after-resolve: node_modules - f\]/);
  const diffLines = report.split('differences, plain npm -> npm-reflink:\n')[1].split('\n');
  assert.equal(diffLines[0], '  [exit] exit 0 -> 1');
  assert.equal(diffLines[1], '  [stderr] + npm error code ERESOLVE');
  assert.equal(diffLines[2], '  [stderr] - npm warn deprecated a@1.0.0: old');
  assert.match(diffLines.at(-1), /\.\.\. and 6 more/);
});

test('verbose npm usage boilerplate collapses into compact signatures without merging unrelated indented errors', () => {
  const usageDiffs = [
    { kind: 'stderr', text: '+ npm error code EUSAGE' },
    { kind: 'stderr', text: '+ npm error Usage:' },
    { kind: 'stderr', text: '+ npm error npm ci' },
    { kind: 'stderr', text: '+ npm error Options:' },
    { kind: 'stderr', text: '+ npm error [--install-strategy <hoisted|nested|shallow|linked>] [--legacy-bundling]' },
    { kind: 'stderr', text: '+ npm error [--global-style] [--omit <dev|optional|peer> [--omit <dev|optional|peer> ...]]' },
    { kind: 'stderr', text: '+ npm error [-w|--workspace <workspace-name> [-w|--workspace <workspace-name> ...]]' },
    { kind: 'stderr', text: '+ npm error   --global-style' },
    { kind: 'stderr', text: '+ npm error     Only install direct dependencies in the top level `node_modules`' },
    { kind: 'stderr', text: '+ npm error aliases: clean-install, ic, install-clean, isntall-clean' },
    { kind: 'stderr', text: '+ npm error Run "npm help ci" for more info' },
    { kind: 'stderr', text: '+ npm error A complete log of this run can be found in: <cache>/_logs/<time>-debug-0.log' },
  ];
  assert.equal(classOf(usageDiffs[0]), 'stderr + npm error code EUSAGE');
  assert.equal(classOf(usageDiffs[2]), 'stderr + npm usage');
  assert.equal(classOf(usageDiffs[5]), 'stderr + npm usage');
  assert.equal(classOf(usageDiffs[6]), 'stderr + npm usage');
  const sig = signatureOf({
    steps: [{ run: ['ci'], path: { status: 'fallback' }, differences: usageDiffs }],
  });
  assert.deepEqual(sig, [
    'ci fallback: stderr + npm error code EUSAGE',
    'ci fallback: stderr + npm log',
    'ci fallback: stderr + npm usage',
  ]);

  const indentedErrors = [
    { kind: 'stderr', text: '+ npm error code ERESOLVE' },
    { kind: 'stderr', text: '+ npm error   Found: react@18.0.0' },
    { kind: 'stderr', text: '+ npm error   Could not resolve dependency:' },
  ];
  const errSig = signatureOf({
    steps: [{ run: ['install'], path: { status: 'fallback' }, differences: indentedErrors }],
  });
  assert.deepEqual(errSig, [
    'install fallback: stderr + npm error   Could',
    'install fallback: stderr + npm error   Found:',
    'install fallback: stderr + npm error code ERESOLVE',
  ]);
});
