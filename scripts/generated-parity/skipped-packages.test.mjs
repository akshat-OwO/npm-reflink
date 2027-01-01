// Tests for the rules about packages that npm installs or forgets because of a skipped one.
// They start no npm. Run: node --test scripts/generated-parity/skipped-packages.test.mjs

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { known } from './known-run.mjs';

test('knows the command that npm adds because only a skipped package needs it', () => {
  const file = (at) => `f ${at} 0644 1 ${'a'.repeat(64)} links=1\n`;
  const kept = file('node_modules/c/package.json');
  const tree = `${kept}d node_modules/b 0755\n${file('node_modules/b/package.json')}l node_modules/.bin/tool -> ../b/b.js\n`;
  const skip = { version: '1.0.0', optional: true, os: ['win32'], dependencies: { b: '1.0.0' } };
  const locked = (root = {}, b = { bin: { tool: 'b.js' } }) => ({
    '': { dependencies: { c: '1.0.0' }, optionalDependencies: { a: '1.0.0' }, ...root },
    'node_modules/a': skip,
    'node_modules/b': { version: '1.0.0', optional: true, ...b },
    'node_modules/c': { version: '1.0.0' },
  });
  const run = ['install'];
  const again = { npmVersion: '11.6.1', status: 'noop', run, history: [{ edits: [], run: ['ci'], exit: 0 }, { edits: [], run, exit: 0 }] };
  const adds = (packages, options = {}, ours = kept) => known({ packages, tree }, { packages, tree: ours }, { ...again, ...options });
  const rule = 'command only a skipped package needs';
  for (const npmVersion of ['11.3.0', '11.5.2', '11.6.1']) assert.deepEqual(adds(locked(), { npmVersion }), [[rule], 0, true], npmVersion);

  for (const npmVersion of ['11.2.0', '11.6.2', '12.0.0']) assert.deepEqual(adds(locked(), { npmVersion })[0], [], npmVersion);
  assert.deepEqual(adds(locked(), { run: ['ci'] })[0], [], 'npm ci');
  assert.deepEqual(adds(locked(), { history: [{ edits: [], run, exit: 0 }] })[0], [], 'the first install');
  assert.deepEqual(adds(locked({}, {}))[0], [], 'a package without a command');
  const commanding = locked();
  commanding['node_modules/a'] = { ...skip, bin: { a: 'a.js' } };
  assert.deepEqual(adds(commanding)[0], [], 'the skipped package has a command too');
  for (const section of ['dependencies', 'devDependencies', 'optionalDependencies']) {
    assert.deepEqual(adds(locked({ [section]: { a: '1.0.0', b: '1.0.0' } }))[0], [], `the project needs it in ${section}`);
  }
  const shared = locked();
  shared['node_modules/c'].dependencies = { b: '1.0.0' };
  shared[''].dependencies = { c: '1.0.0' };
  assert.deepEqual(adds(shared)[0], [], 'an installed package needs it too');
  assert.ok(!known({ packages: locked(), tree: kept }, { packages: locked(), tree }, again)[0].includes(rule), 'npm-reflink adds it');
  assert.equal(adds(locked(), {}, '')[1], 1, 'another package is missing too');
});

test('knows the target of a link in a skipped package that npm forgets', () => {
  const packages = {
    'node_modules/b': { version: '2.0.0' },
    'node_modules/b/node_modules/a': { version: '1.0.0' },
    'node_modules/b/node_modules/skip': { version: '1.0.0', optional: true, os: ['win32'] },
    'node_modules/b/node_modules/skip/node_modules/b': { resolved: 'node_modules/b', link: true },
    'node_modules/c': { version: '1.0.0' },
  };
  const targets = ['node_modules/b', 'node_modules/b/node_modules/a'];
  const tree = [...targets, 'node_modules/c'].map((at) => `f ${at}/package.json 0644 1 ${'a'.repeat(64)} links=1\n`).join('');
  const lists = (names, summary, changes = {}) => ({
    packages,
    tree,
    hidden: JSON.stringify({ packages: Object.fromEntries(names.map((at) => [at, packages[at]])) }),
    stdout: `\n${summary} in 2s\n`,
    ...changes,
  });
  const npm = lists(['node_modules/c'], 'added 1 package');
  const ours = lists([...targets, 'node_modules/c'], 'added 3 packages');
  const rule = 'target of a link in a skipped package';
  for (const npmVersion of ['11.6.2', '12.0.0']) assert.deepEqual(known(npm, ours, { npmVersion }), [[rule], 0, true], npmVersion);
  assert.deepEqual(known(npm, ours, { npmVersion: '11.6.1' })[0], [], 'older npm');
  const audited = [lists(['node_modules/c'], 'added 1 package, and audited 2 packages'), lists([...targets, 'node_modules/c'], 'added 3 packages, and audited 4 packages')];
  assert.deepEqual(known(...audited, { status: 'done-after-resolve', reason: 'out of sync' }), [[rule], 0, true]);

  assert.equal(known(npm, { ...ours, stdout: '\nadded 4 packages in 2s\n' })[1], 2, 'more than the targets');
  assert.equal(known(npm, { ...ours, stdout: '\nadded 3 packages, and removed 1 package in 2s\n' })[1], 2, 'another count');
  assert.equal(known(npm, { ...npm, stdout: ours.stdout })[1], 2, 'only the count');
  assert.deepEqual(known(lists(targets, 'added 3 packages'), ours).slice(0, 2), [[], 1], 'a package that is no target');
  assert.deepEqual(known(ours, npm)[0], [], 'npm-reflink forgets them');
  const missing = tree.split('\n').slice(1).join('\n');
  assert.equal(known({ ...npm, tree: missing }, { ...ours, tree: missing })[1], 3, 'not on disk');
  const installed = `${tree}f node_modules/b/node_modules/skip/package.json 0644 1 ${'a'.repeat(64)} links=1\n`;
  assert.deepEqual(known({ ...npm, tree: installed }, { ...ours, tree: installed })[0], [], 'nothing is skipped');
});

test('knows what npm 10 leaves of a bundler only when that version is installed', () => {
  const sha256 = (manifest) => createHash('sha256').update(`${JSON.stringify(manifest, null, 2)}\n`).digest('hex');
  const file = (at, manifest) => `f ${at}/package.json 0644 1 ${sha256(manifest)} links=1\n`;
  const b = { '1.0.0': {}, '2.0.0': { bundleDependencies: ['c'] } };
  const a = { '1.0.0': { dependencies: { b: '*' }, os: ['win32'] }, '2.0.0': {} };
  const left = (version, { packages = { a, b }, more = '', ...options } = {}) => {
    const rest = file('node_modules/c', { name: 'c', version: '1.0.0' }) + more;
    const bundler = file('node_modules/a/node_modules/b', { name: 'b', version, ...b[version] });
    return known({ tree: rest + bundler }, { tree: rest }, { npmMajor: 10, packages, ...options });
  };
  const rule = 'nested bundler of a skipped package';
  assert.deepEqual(left('2.0.0').slice(0, 2), [[rule], 0]);

  assert.deepEqual(left('1.0.0').slice(0, 2), [[], 1], 'only another version has a bundle');
  assert.deepEqual(left('2.0.0', { npmMajor: 11 }).slice(0, 2), [[], 1], 'npm 11');
  assert.deepEqual(left('2.0.0', { packages: { a, b: {} } }).slice(0, 2), [[], 1], 'an unknown version');
  const either = { ...a, '2.0.0': { dependencies: { b: '*' } } };
  assert.deepEqual(left('2.0.0', { packages: { a: either, b } }).slice(0, 2), [[], 1], 'a version for this platform needs it too');
  const installed = file('node_modules/a', { name: 'a', version: '1.0.0' });
  assert.deepEqual(left('2.0.0', { more: installed }).slice(0, 2), [[], 1], 'nothing is skipped');
});
