// The rule for several failed install scripts may explain only npm-reflink's list of the other failures,
// and which of the failed scripts npm's own error is about.
import assert from 'node:assert/strict';
import test from 'node:test';
import { known, WORK } from './known-run.mjs';
import { isLifecycleCase, lifecycleCase, SEVERAL_FAILURES } from './lifecycle.mjs';
import { hasCpusFor, KNOWN_CASES } from './known-cases.mjs';

const NAME = 'several failed install scripts';
const { packages } = lifecycleCase(SEVERAL_FAILURES);
const CODES = { first: 17, second: 18 };
const commandOf = (name) => packages[name]['1.0.0'].scripts.install;
const folder = (name) => `<work>/project/node_modules/${name}`;

const failed = (name, code = CODES[name]) => ({ event: `${name}:install`, cwd: folder(name), args: ['two words', String(code), '2'] });
const npmError = (name) =>
  [`code ${CODES[name]}`, `path ${WORK}/project/node_modules/${name}`, 'command failed', `command ${WORK}/script-shell -c ${commandOf(name)}`, `${name}:install`]
    .map((line) => `npm error ${line}\n`)
    .join('');
const listed = (name, code = CODES[name]) =>
  `npm error npm-reflink 1 more install script failed:\nnpm error npm-reflink   ${name}@1.0.0 (install, exit code ${code}): ${name}:install\n`;
const LOG = `npm error A complete log of this run can be found in: ${WORK}/npm/cache/_logs/2026-01-01T00_00_00_000Z-debug-0.log\n`;

const locked = { 'node_modules/first': { version: '1.0.0' }, 'node_modules/second': { version: '1.0.0' } };
const both = [failed('second'), failed('first')];
const run = (name, more = '', changes = {}) => ({
  exit: CODES[name], stdout: '', stderr: npmError(name) + more + LOG, trace: both, packages: locked, ...changes,
});
const explained = (plain, reflink) => known(plain, reflink, { packages });

test('explains the list, another first failure and its exit code', () => {
  assert.deepEqual(explained(run('first'), run('first', listed('second'))), [[NAME], 0, false]);
  assert.deepEqual(explained(run('first'), run('second', listed('first'))), [[NAME], 0, true]);
});

test('explains nothing unless two required scripts failed on both sides', () => {
  const plain = run('first');
  const ours = run('first', listed('second'));
  const one = { trace: [failed('first'), failed('second', 0)] };
  const optional = { packages: { ...locked, 'node_modules/second': { version: '1.0.0', optional: true } } };
  for (const [label, change] of [['one failure', one], ['no failure', { trace: [] }], ['an optional failure', optional]]) {
    assert.deepEqual(explained({ ...plain, ...change }, { ...ours, ...change })[0], [], label);
    assert.deepEqual(explained(plain, { ...ours, ...change })[0], [], `${label} with npm-reflink`);
    assert.deepEqual(explained({ ...plain, ...change }, ours)[0], [], `${label} with npm`);
  }
  const single = { trace: [failed('first')] };
  assert.deepEqual(explained(run('first', '', single), run('second', '', single))[0], [], 'one failure named differently');
});

test('explains no other output, exit code or file', () => {
  const plain = run('first');
  const other = [
    ['no list', run('second')],
    ['a wrong code in the list', run('first', listed('second', 17))],
    ['the named package again', run('first', listed('first'))],
    ['an extra line', run('first', `${listed('second')}npm error more\n`)],
    ['a lost line', run('first', listed('second'), { stderr: npmError('first') + listed('second') })],
    ["the other script's exit code", run('first', listed('second'), { exit: 18 })],
    ['success', run('first', listed('second'), { exit: 0 })],
  ];
  for (const [label, ours] of other) assert.deepEqual(explained(plain, ours)[0], [], label);

  const left = 'd node_modules/first 0755\n';
  assert.deepEqual(explained(plain, run('first', listed('second'), { tree: left })), [[NAME], 1, false], 'a file left behind');
  const changed = { 'node_modules/first': { version: '1.0.0', dev: true }, 'node_modules/second': { version: '1.0.0' } };
  assert.equal(explained(plain, run('first', listed('second'), { packages: changed }))[1], 1, 'the lockfile');
  assert.equal(explained(plain, run('first', listed('second'), { stdout: 'added\n' }))[1], 1, 'stdout');
});

test('the case runs only where npm runs two scripts at once', () => {
  const testCase = KNOWN_CASES.find(({ known: name }) => name === NAME);
  assert.deepEqual([1, 2, 3, 16].map((cpus) => hasCpusFor(testCase, cpus)), [false, false, true, true]);
  assert.ok(KNOWN_CASES.filter((other) => other !== testCase).every((other) => hasCpusFor(other, 1)));
});

test('only the intact known case may run its scripts', () => {
  const testCase = KNOWN_CASES.find(({ known: name }) => name === NAME);
  assert.ok(isLifecycleCase(testCase));
  const changed = structuredClone(testCase);
  changed.packages.first['1.0.0'].scripts.install = 'exit 1';
  assert.equal(isLifecycleCase(changed), false);
  assert.equal(isLifecycleCase({ ...testCase, npmrc: { 'script-shell': 'sh' } }), false);
});
