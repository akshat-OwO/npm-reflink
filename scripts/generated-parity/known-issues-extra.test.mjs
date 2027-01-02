// Tests for the additional known-difference rules covering upstream npm bundle, omission,
// linked-strategy, and rollback bugs. They start no npm.
// Run: node --test scripts/generated-parity/known-issues-extra.test.mjs

import assert from 'node:assert/strict';
import test from 'node:test';
import { known } from './known-run.mjs';

const HASH = 'a'.repeat(64);
const file = (at) => `f ${at}/package.json 0644 1 ${HASH} links=1\n`;
const installed = { edits: [], run: ['install'], exit: 0 };

test('broadened rules cover optional-set deprecations, tar warnings, and top-level omitted folders', () => {
  const packages = {
    'node_modules/parent': { version: '1.0.0', optional: true, dependencies: { bad: '1.0.0', dep: '1.0.0' } },
    'node_modules/parent/node_modules/bad': { version: '1.0.0', optional: true, engines: { node: '>=99' } },
    'node_modules/parent/node_modules/dep': { version: '1.0.0', optional: true, deprecated: 'old' },
  };
  assert.deepEqual(
    known({ packages, stderr: 'npm warn deprecated dep@1.0.0: old\n' }, { packages }, { npmMajor: 10 }),
    [['deprecated package below a skipped one on npm 10'], 0, false],
  );
  assert.deepEqual(
    known(
      { packages, tree: file('node_modules/parent'), stderr: 'npm warn deprecated dep@1.0.0: old\n' },
      { packages, tree: file('node_modules/parent') },
      { npmMajor: 10 },
    )[0],
    [],
    'parent is installed',
  );

  const tarOrder = (lines) => ({ stderr: `${lines.join('\n')}\n` });
  const a = tarOrder(['npm warn tar ENOENT: x', 'npm warn tarball t', 'npm warn deprecated d']);
  const b = tarOrder(['npm warn tarball t', 'npm warn deprecated d', 'npm warn tar ENOENT: x']);
  assert.deepEqual(known(a, b, { npmMajor: 10 }), [['order of tarball warnings'], 0, false]);
  assert.deepEqual(
    known(tarOrder(['npm warn tar ENOENT: x', 'npm warn ERESOLVE e']), tarOrder(['npm warn ERESOLVE e', 'npm warn tar ENOENT: x']), { npmMajor: 10 })[0],
    [],
    'requires a tarball warning',
  );

  const omitted = {
    'node_modules/delta': { optional: true },
    'node_modules/delta/node_modules/@one/kappa': { optional: true },
  };
  const emptyTree = [
    'd node_modules/delta 0755',
    'd node_modules/delta/node_modules 0755',
    'd node_modules/delta/node_modules/@one 0755',
    'd node_modules/delta/node_modules/@one/kappa 0755',
  ].join('\n') + '\n';
  const omitOpt = {
    npmVersion: '11.6.1',
    run: ['install', '--omit=optional'],
    history: [installed, { edits: [], run: ['install', '--omit=optional'], exit: 0 }],
  };
  assert.deepEqual(known({ packages: omitted, tree: emptyTree }, { packages: omitted }, omitOpt), [['empty folder of an omitted package'], 0, true]);
  assert.deepEqual(known({ packages: omitted, tree: emptyTree }, { packages: omitted }, { ...omitOpt, npmVersion: '11.6.2' })[0], []);
});

test('skips spurious added count for an unchanged non-bundled child inside a bundler', () => {
  const packages = {
    'node_modules/delta': { version: '2.0.0', bundleDependencies: ['alpha'] },
    'node_modules/delta/node_modules/alpha': { version: '1.0.0', inBundle: true },
    'node_modules/delta/node_modules/beta': { version: '1.0.0' },
  };
  const tree = file('node_modules/delta') + file('node_modules/delta/node_modules/alpha') + file('node_modules/delta/node_modules/beta');
  const before = { packages, tree, hidden: JSON.stringify({ packages }) };
  const noop = { status: 'noop', reason: 'out of sync', run: ['install'], history: [installed, installed], before };
  const say = (text) => ({ packages, tree, stdout: `\n${text} in 1s\n` });
  const rule = ['added count for an unchanged package inside a bundle'];
  assert.deepEqual(known(say('added 1 package, and audited 4 packages'), say('up to date, audited 4 packages'), noop), [rule, 0, false]);
  assert.deepEqual(known(say('added 2 packages, and audited 4 packages'), say('up to date, audited 4 packages'), noop)[0], [], 'exceeds non-bundled children');
  assert.deepEqual(known(say('added 2 packages, and audited 4 packages'), say('added 1 package, and audited 4 packages'), noop)[0], [], 'reflink also added');
  assert.deepEqual(known(say('added 1 package, and audited 4 packages'), say('up to date, audited 4 packages'), { ...noop, status: 'done' })[0], [], 'not noop');
  const resolved = { ...noop, status: 'done-after-resolve' };
  const four = say('added 4 packages, changed 1 package, and audited 13 packages');
  assert.deepEqual(known(four, say('added 3 packages, changed 1 package, and audited 13 packages'), resolved), [rule, 0, false]);
  assert.deepEqual(known(four, say('added 2 packages, changed 1 package, and audited 13 packages'), resolved)[0], [], 'exceeds non-bundled children');
  assert.deepEqual(known(four, say('added 3 packages, changed 2 packages, and audited 13 packages'), resolved)[0], [], 'another count differs');
  const three = say('added 3 packages, changed 1 package, and audited 13 packages');
  const counts = (earlier, edits = []) => known(four, three, { ...resolved, before: earlier, history: [installed, { ...installed, edits }] })[0];
  const beta = 'node_modules/delta/node_modules/beta';
  const older = { ...packages, [beta]: { version: '0.9.0' } };
  assert.deepEqual(counts({}), [], 'this step adds the bundler and the child');
  assert.deepEqual(counts({ ...before, tree: tree.replace(file(beta), '') }), [], 'this step adds the child');
  assert.deepEqual(counts({ ...before, hidden: JSON.stringify({ packages: older }) }), [], 'this step updates the child');
  assert.deepEqual(counts(before, [{ remove: 'node_modules' }]), [], 'the edit deletes node_modules');
  assert.deepEqual(known(four, say('added 5 packages, changed 1 package, and audited 13 packages'), resolved)[0], [], 'reflink added more');
  const allBundled = { ...packages, 'node_modules/delta/node_modules/beta': { version: '1.0.0', inBundle: true } };
  assert.deepEqual(
    known({ ...say('added 1 package, and audited 4 packages'), packages: allBundled }, { ...say('up to date, audited 4 packages'), packages: allBundled }, noop)[0],
    [],
    'all children are marked inBundle',
  );
});

test('skips linked dropped link when a removed bundler also bundled the package', () => {
  const store = 'node_modules/.store/beta@2.1.0-abc/node_modules/beta';
  const packages = {
    'node_modules/beta': { version: '2.1.0', funding: 'https://example.com/a' },
    'node_modules/nu': { version: '0.3.0', optional: true, os: ['darwin'], inBundle: true },
  };
  const testCase = {
    npmrc: { 'install-strategy': 'linked' },
    packages: { 'zeta-js': { '1.2.3': { bundleDependencies: ['beta'], $bundled: { beta: '2.1.0', nu: '0.3.0' } } } },
  };
  const opts = { npmMajor: 12, status: 'done-after-resolve', run: ['install'], history: [installed, installed], testCase };
  const plain = {
    packages,
    tree: file(store),
    hidden: JSON.stringify({ packages: { 'node_modules/nu': packages['node_modules/nu'] } }),
    stdout: '\nup to date, audited 2 packages in 1s\n\nfound 0 vulnerabilities\n',
  };
  const reflink = {
    packages,
    tree: `${file(store)}l node_modules/beta -> .store/beta@2.1.0-abc/node_modules/beta\n`,
    hidden: JSON.stringify({ packages: {} }),
    stdout: '\nup to date, audited 3 packages in 1s\n\n1 package is looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  assert.deepEqual(known(plain, reflink, opts), [['removed bundler drops a required link with linked'], 0, true]);
  assert.deepEqual(known(plain, reflink, { ...opts, npmMajor: 10 })[0], [], 'npm 10');
  assert.deepEqual(known(plain, reflink, { ...opts, testCase: { ...testCase, packages: {} } })[0], [], 'not bundled by any package');
  const unrelatedHidden = {
    ...plain,
    hidden: JSON.stringify({
      packages: {
        'node_modules/nu': packages['node_modules/nu'],
        'node_modules/other/node_modules/unrelated': { version: '1.0.0', inBundle: true },
        'node_modules/unrelated': { version: '1.0.0', inBundle: true },
      },
    }),
  };
  assert.equal(
    known(unrelatedHidden, reflink, opts)[1],
    2,
    'unrelated absent inBundle entries in hidden lockfile stay unexplained',
  );
  const badFundingPlain = {
    ...plain,
    stdout: '\nup to date, audited 2 packages in 1s\n\n2 packages are looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  const badFundingReflink = {
    ...reflink,
    stdout: '\nup to date, audited 3 packages in 1s\n\n99 packages are looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  assert.ok(
    known(badFundingPlain, badFundingReflink, opts)[1] > 0,
    'funding count jump larger than restored funded links stays unexplained',
  );
  const smallerFundingReflink = {
    ...reflink,
    stdout: '\nup to date, audited 3 packages in 1s\n\n1 package is looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  assert.ok(
    known(badFundingPlain, smallerFundingReflink, opts)[1] > 0,
    'funding count drop stays unexplained',
  );
  const validFundingReflink = {
    ...reflink,
    stdout: '\nup to date, audited 3 packages in 1s\n\n3 packages are looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  assert.deepEqual(
    known(badFundingPlain, validFundingReflink, opts),
    [['removed bundler drops a required link with linked'], 0, true],
  );
  const unfundedPackages = { ...packages, 'node_modules/beta': { version: '2.1.0' } };
  const changedHintPlain = {
    ...plain,
    packages: unfundedPackages,
    stdout: '\nup to date, audited 2 packages in 1s\n\n1 package is looking for funding\n  run `npm fund` for details\n\nfound 0 vulnerabilities\n',
  };
  const changedHintReflink = {
    ...reflink,
    packages: unfundedPackages,
    stdout: '\nup to date, audited 3 packages in 1s\n\n1 package is looking for funding\n  run `npm audit` for details\n\nfound 0 vulnerabilities\n',
  };
  assert.ok(
    known(changedHintPlain, changedHintReflink, opts)[1] > 0,
    'changed funding hint stays unexplained when funding count did not increase',
  );
});

test('skips what npm leaves of packages that a bundler in package-lock.json claims', () => {
  const bundler = 'node_modules/.store/@one/kappa@1.0.0-abc/node_modules/@one/kappa';
  const store = 'node_modules/.store/mu@2.0.0-abc/node_modules/mu';
  const leaf = { version: '1.0.0', optional: true };
  const packages = {
    [bundler]: { version: '1.0.0', extraneous: true, bundleDependencies: ['mu'], dependencies: { mu: '^1.0.0' } },
    'node_modules/@two/beta': leaf,
    'node_modules/mu': { version: '2.0.0', bin: { mu: 'bin/mu.js' }, optionalDependencies: { '@two/beta': '1.0.0' } },
  };
  const kappa = { '1.0.0': { bundleDependencies: ['mu'], $bundled: { mu: '1.0.0' } } };
  const opts = {
    npmMajor: 12,
    status: 'done-after-resolve',
    run: ['install'],
    history: [installed, installed],
    testCase: { npmrc: { 'install-strategy': 'linked' }, packages: { '@one/kappa': kappa } },
  };
  const script = (mode) => `f ${store}/bin/mu.js ${mode} 1 ${HASH} links=1\n`;
  const plain = {
    packages,
    tree: `d node_modules/@two 0755\n${file(store)}${script('0644')}`,
    hidden: JSON.stringify({ packages: { 'node_modules/@two/beta': { ...leaf, inBundle: true } } }),
    stdout: '\nadded 2 packages, and audited 2 packages in 1s\n',
  };
  const links = 'd node_modules/.bin 0755\nl node_modules/.bin/mu -> ../mu/bin/mu.js\nl node_modules/mu -> .store/mu@2.0.0-abc/node_modules/mu\n';
  const reflink = {
    packages,
    tree: `${links}${file(store)}${script('0755')}`,
    hidden: JSON.stringify({ packages: {} }),
    stdout: '\nadded 2 packages, and audited 4 packages in 1s\n',
  };
  assert.deepEqual(known(plain, reflink, opts), [['removed bundler drops a required link with linked'], 0, true]);
  const { [bundler]: _, ...unclaimed } = packages;
  assert.equal(known({ ...plain, packages: unclaimed }, { ...reflink, packages: unclaimed }, opts)[1], 7, 'no bundler in package-lock.json');
  const unexplained = (npm, ours) => known({ ...plain, ...npm }, { ...reflink, ...ours }, opts)[1];
  assert.equal(unexplained({ tree: `${plain.tree}d node_modules/@two/beta 0755\n` }, {}), 2, 'the scope folder holds something');
  assert.equal(unexplained({ tree: `${plain.tree}d node_modules/@three 0755\n` }, {}), 1, 'another scope folder');
  assert.equal(unexplained({}, { tree: `${reflink.tree}l node_modules/.bin/other -> ../mu/other.js\n` }), 1, 'a command the package lacks');
  assert.equal(unexplained({}, { tree: reflink.tree.replace('0755 1', '0777 1') }), 1, 'another mode');
  assert.equal(unexplained({}, { stdout: reflink.stdout.replace('audited 4', 'audited 5') }), 2, 'another count');
  assert.equal(unexplained({}, { tree: `${file(store)}${script('0755')}` }), 5, 'npm-reflink lacks the link too');
});

test('skips the peer flag that depends on the bundle npm 11.6.1 finishes last', () => {
  const bundler = (name) => ({ version: '1.0.0', bundleDependencies: [name], dependencies: { [name]: '1.0.0', c: '1.0.0' } });
  const packages = {
    'node_modules/a': bundler('x'),
    'node_modules/a/node_modules/x': { version: '1.0.0', inBundle: true },
    'node_modules/b': bundler('y'),
    'node_modules/b/node_modules/y': { version: '1.0.0', inBundle: true },
    'node_modules/c': { version: '1.0.0', peerDependencies: { d: '1.0.0' } },
    'node_modules/d': { version: '1.0.0' },
  };
  const installOf = (listed, at, fields) => ({
    packages: listed,
    tree: Object.keys(listed).map(file).join(''),
    hidden: JSON.stringify({ packages: { ...listed, [at]: { ...listed[at], ...fields } } }),
  });
  const rule = ['peer flag with several bundles'];
  const explained = ({ npm = {}, ours = { peer: true }, at = 'node_modules/d', listed = packages, npmVersion = '11.6.1', testCase } = {}) =>
    known(installOf(listed, at, npm), installOf(listed, at, ours), { npmVersion, testCase })[0];
  assert.deepEqual(explained(), rule);
  assert.deepEqual(explained({ npm: { peer: true }, ours: {}, npmVersion: '11.6.2' }), rule);
  const save = (peer) => ({ ...installOf(packages), packages: { ...packages, 'node_modules/d': { version: '1.0.0', ...peer } } });
  assert.deepEqual(known({ ...save({ peer: true }), hidden: '{}' }, { ...save(), hidden: '{}' }, { npmVersion: '11.6.1', run: ['install'] })[0], rule);

  for (const npmVersion of ['11.6.0', '11.6.3', '12.0.0']) assert.deepEqual(explained({ npmVersion }), [], npmVersion);
  assert.deepEqual(explained({ ours: { dev: true } }), [], 'another flag');
  assert.deepEqual(explained({ ours: { version: '2.0.0' } }), [], 'another version');
  assert.deepEqual(explained({ at: 'node_modules/c' }), [], 'not a peer dependency');
  assert.deepEqual(explained({ testCase: { npmrc: { 'install-strategy': 'linked' } } }), [], 'linked installs save before they unpack');
  const without = (at, field) => ({ ...packages, [at]: { ...packages[at], [field]: undefined } });
  assert.deepEqual(explained({ listed: without('node_modules/b', 'bundleDependencies') }), [], 'one bundle');
  assert.deepEqual(explained({ listed: without('node_modules/b', 'dependencies') }), [], 'only one bundle needs it');
  const { 'node_modules/b': b, 'node_modules/b/node_modules/y': y, ...rest } = packages;
  const nested = { ...rest, 'node_modules/c/node_modules/b': b, 'node_modules/c/node_modules/b/node_modules/y': y };
  assert.deepEqual(explained({ listed: nested }), [], 'bundles at different depths');
});

test('skips npm 10 ENOENT crash loading a skipped optional bundle', () => {
  const packages = {
    'node_modules/zeta': { version: '0.3.1', optional: true, os: ['win32'], bundleDependencies: ['b'] },
  };
  const plain = {
    exit: 254,
    stderr: [
      'npm error code ENOENT',
      'npm error syscall lstat',
      'npm error path <work>/project/node_modules/zeta',
    ].join('\n') + '\n',
    packages: {},
  };
  const reflink = { exit: 0, stdout: '\nchanged 1 package in 1s\n', packages };
  const opts = { npmMajor: 10, status: 'done-after-resolve', run: ['install'] };
  assert.deepEqual(known(plain, reflink, opts), [['npm 10 ENOENT loading a skipped optional bundle'], 0, true]);
  assert.deepEqual(known(plain, reflink, { ...opts, npmMajor: 11 })[0], [], 'npm 11');
  assert.deepEqual(known(plain, { ...reflink, tree: file('node_modules/zeta') }, opts)[0], [], 'still installed');
  const nonBundler = { 'node_modules/zeta': { version: '0.3.1', optional: true, os: ['win32'] } };
  assert.deepEqual(known(plain, { ...reflink, packages: nonBundler }, opts)[0], [], 'not a bundler');
});

test('skips Arborist ERR_INVALID_ARG_TYPE rollback crash on Fast-Path success and fallback bin races', () => {
  const crash = {
    exit: 1,
    stderr: 'npm error code ERR_INVALID_ARG_TYPE\nnpm error The "from" argument must be of type string. Received undefined\n',
  };
  assert.deepEqual(
    known(crash, { exit: 0, stdout: '\nchanged 1 package in 1s\n' }, { npmMajor: 10, status: 'done-after-resolve', run: ['install'] }),
    [['npm rollback crash with ERR_INVALID_ARG_TYPE'], 0, true],
  );
  const binA = { ...crash, tree: 'l node_modules/.bin/tool -> ../ws-b/bin/tool.js\n' };
  const binB = { ...crash, tree: '' };
  assert.deepEqual(
    known(binA, binB, { npmMajor: 12, status: 'fallback-after-resolve', run: ['install'] }),
    [['npm rollback crash with ERR_INVALID_ARG_TYPE'], 0, true],
  );
  assert.equal(
    known({ ...binA, tree: `${binA.tree}${file('node_modules/extra')}` }, binB, { npmMajor: 12, status: 'fallback-after-resolve', run: ['install'] })[1],
    1,
    'non-bin file difference stays unexplained on fallback',
  );
});

test('skips nested package kept under a linked store link when plain npm races it away', () => {
  const storeRoot = 'node_modules/.store/nu@2.1.0-key/node_modules/nu';
  const packages = {
    'node_modules/nu': { version: '2.1.0' },
    'node_modules/nu/node_modules/@two/beta': { version: '1.1.0', optional: true, os: ['linux'], libc: ['musl'] },
  };
  const link = 'l node_modules/nu -> .store/nu@2.1.0-key/node_modules/nu\n';
  const extra = [
    `d ${storeRoot}/node_modules 0755`,
    `d ${storeRoot}/node_modules/.bin 0755`,
    `l ${storeRoot}/node_modules/.bin/beta -> ../@two/beta/cli.js`,
    `d ${storeRoot}/node_modules/@two 0755`,
    `d ${storeRoot}/node_modules/@two/beta 0755`,
    `f ${storeRoot}/node_modules/@two/beta/package.json 0644 1 ${HASH} links=1`,
  ].join('\n') + '\n';
  const opts = {
    npmMajor: 11,
    status: 'fallback-after-resolve',
    run: ['install'],
    testCase: { npmrc: { 'install-strategy': 'linked' } },
  };
  assert.deepEqual(
    known({ packages, tree: link }, { packages, tree: link + extra }, opts),
    [['package extracted below a store link with linked'], 0, true],
  );
  assert.deepEqual(known({ packages, tree: link }, { packages, tree: link + extra }, { ...opts, npmMajor: 10 })[0], [], 'npm 10');
  assert.equal(
    known({ packages, tree: link }, { packages, tree: `${link}${extra}${file(`${storeRoot}/node_modules/other`)}` }, opts)[1],
    1,
    'unlisted package under store link stays unexplained',
  );
  const stray = `f ${storeRoot}/node_modules/@two/beta/stray.js 0644 1 ${HASH} links=1\n`;
  assert.deepEqual(
    known({ packages, tree: link + extra }, { packages, tree: link + extra + stray }, opts)[0],
    [],
    'extra file in an already-installed nested package is not accepted as a lost extraction',
  );
});

test('accepts an install that npm fails with ENOENT below a store link only when npm-reflink installed the package', () => {
  const storeRoot = 'node_modules/.store/alpha@2.1.0-key/node_modules/alpha';
  const link = 'l node_modules/alpha -> .store/alpha@2.1.0-key/node_modules/alpha\n';
  const fails = (at, syscall = 'chdir') => ({
    exit: 1,
    stdout: '',
    stderr: `npm error code ENOENT\nnpm error syscall ${syscall}\nnpm error path /work/project/${at}\n`,
  });
  const nested = 'node_modules/alpha/node_modules/delta';
  const works = { tree: link + file(`${storeRoot}/node_modules/delta`) };
  const opts = { status: 'fallback-after-resolve', run: ['install'], testCase: { npmrc: { 'install-strategy': 'linked' } } };
  const rule = ['package extracted below a store link with linked'];
  assert.deepEqual(known(fails(nested), works, opts).slice(0, 2), [rule, 0]);
  const unrelated = `f unrelated.txt 0644 1 ${HASH} links=1\n`;
  assert.deepEqual(
    known({ ...fails(nested), tree: unrelated }, works, opts).slice(0, 2),
    [rule, 1],
    'a project file only npm has stays unexplained',
  );
  assert.deepEqual(known(fails(nested), { tree: link }, opts)[0], [], 'the package is missing');
  assert.deepEqual(known(fails(nested), { tree: file(`${storeRoot}/node_modules/delta`) }, opts)[0], [], 'no store link');
  assert.deepEqual(known(fails('node_modules/delta'), works, opts)[0], [], 'not below a store link');
  assert.deepEqual(known(fails(nested, 'open'), works, opts)[0], [], 'another error');
  assert.deepEqual(known(fails(nested), { ...works, exit: 1 }, opts)[0], [], 'npm-reflink fails too');
  assert.deepEqual(known(fails(nested), works, { ...opts, status: 'done' })[0], [], 'npm did not do the install');
  assert.deepEqual(known(fails(nested), works, { ...opts, testCase: {} })[0], [], 'hoisted');
});

test('accepts an inBundle flag only when npm-reflink writes what npm saved in package-lock.json', () => {
  const at = 'node_modules/a/node_modules/b';
  const side = (saved, hidden) => ({
    packages: { [at]: { version: '1.0.0', ...(saved && { inBundle: true }) } },
    hidden: JSON.stringify({ packages: { [at]: { version: '1.0.0', ...(hidden && { inBundle: true }) } } }),
  });
  const resolved = { status: 'done-after-resolve', run: ['install'] };
  const names = (saved, npm, ours, opts = resolved) => known(side(saved, npm), side(saved, ours), opts)[0];
  const rule = ['inBundle flag in the Hidden Lockfile'];
  assert.deepEqual(names(true, false, true), rule, 'npm leaves out the flag it saved');
  assert.deepEqual(names(false, true, false), rule, 'npm adds a flag it did not save');
  assert.deepEqual(names(true, true, false), [], 'npm-reflink loses the saved flag');
  assert.deepEqual(names(false, false, true), [], 'npm-reflink adds a flag npm did not save');
  assert.deepEqual(names(true, false, true, { ...resolved, status: 'done' }), [], 'npm did not resolve');
});
