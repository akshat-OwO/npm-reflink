// Tests for the parts that decide what a seed means, what a failure shrinks to and what is skipped.
// They start no npm. Run: node --test scripts/generated-parity/generated-parity.test.mjs

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { gunzipSync } from 'node:zlib';
import { CaseRunner } from './compare-case.mjs';
import { editManifest, generateCase } from './generate.mjs';
import { appliesTo, hasStopped, KNOWN_CASES } from './known-cases.mjs';
import { RULES } from './known-issues.mjs';
import { known, WORK } from './known-run.mjs';
import { describeCase } from './project.mjs';
import { Registry, tarball } from './registry.mjs';
import { updateIssue } from './report.mjs';
import { failsLike, shrink, signatureOf } from './shrink.mjs';
import { renderSummary } from './summary.mjs';

const HASH = 'a'.repeat(64);

test('a seed gives the same project and tarballs on every machine', () => {
  // A new hash means every seed in an open report now names another project. Say so in the commit.
  const digest = createHash('sha256');
  for (let i = 0; i < 200; i += 1) {
    const testCase = generateCase(`fixed-${i}`);
    digest.update(JSON.stringify(testCase));
    const [name] = Object.keys(testCase.packages);
    digest.update(tarball(testCase.packages, name, Object.keys(testCase.packages[name])[0]));
  }
  assert.equal(digest.digest('hex'), '9734ababfc9af7bd4a477340cebea045daea3f094e3ea6c7cfa1cb4ceeaf2861');
});

test('generated projects have everything the generator promises', () => {
  const missing = new Set([
    'dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies', '"optional":true',
    'overrides', 'workspaces', 'bundleDependencies', '"os"', '"cpu"', '"libc"', 'npm:', '-beta.1',
    '"install-strategy":"linked"', '--omit=', '"remove":"node_modules"', '"remove":"packages/',
  ]);
  let colliding = 0;
  for (let i = 0; i < 300; i += 1) {
    const testCase = generateCase(`cover-${i}`);
    const text = JSON.stringify(testCase);
    for (const part of missing) if (text.includes(part)) missing.delete(part);
    const bins = Object.values(testCase.packages).map((versions) => new Set(
      Object.values(versions).flatMap(({ bin }) => (typeof bin === 'object' ? Object.keys(bin) : [])),
    ));
    if (bins.some((a, at) => bins.slice(at + 1).some((b) => [...a].some((bin) => b.has(bin))))) colliding += 1;
    assert.equal(testCase.steps[0].run[0], 'ci');
    assert.ok(testCase.steps.some(({ run }) => run[0] === 'install'), testCase.seed);
  }
  assert.deepEqual([...missing], []);
  assert.ok(colliding > 30, `only ${colliding} projects have packages that claim the same bin`);
});

test('an edit sets, deletes and creates, and drops a section it empties', () => {
  const manifest = { name: 'a', dependencies: { b: '1' } };
  const cases = [
    ['set', { key: ['dependencies', 'c'], value: '2' }, { name: 'a', dependencies: { b: '1', c: '2' } }],
    ['new section', { key: ['devDependencies', 'c'], value: '2' }, { ...manifest, devDependencies: { c: '2' } }],
    ['empties', { key: ['dependencies', 'b'], value: null }, { name: 'a' }],
    ['delete key', { key: ['name'], value: null }, { dependencies: { b: '1' } }],
    ['replace', { key: [], value: { name: 'z' } }, { name: 'z' }],
  ];
  for (const [name, edit, expected] of cases) assert.deepEqual(editManifest(manifest, edit), expected, name);
  assert.deepEqual(manifest, { name: 'a', dependencies: { b: '1' } });
});

test('the registry serves what npm checks', async () => {
  const packages = {
    '@s/a': { '1.0.0': { bin: 'cli.js', scripts: { install: 'x' }, $bundled: { b: '1.0.0' } } },
    b: { '1.0.0': { $bundled: { b: '1.0.0' } }, '2.0.0-beta.1': {} },
  };
  const registry = await new Registry().start();
  try {
    registry.serve({ packages, publicTarballs: false });
    const get = (route, headers = {}) => fetch(new URL(route, registry.url), { headers });
    const corgi = await get('@s%2fa', { accept: 'application/vnd.npm.install-v1+json' });
    const { versions, 'dist-tags': tags } = await corgi.json();
    assert.deepEqual([tags.latest, versions['1.0.0'].hasInstallScript, versions['1.0.0'].scripts], ['1.0.0', true, undefined]);
    assert.equal((await (await get('b')).json())['dist-tags'].latest, '1.0.0');
    const { dist } = versions['1.0.0'];
    const bytes = Buffer.from(await (await fetch(dist.tarball)).arrayBuffer());
    assert.equal(`sha512-${createHash('sha512').update(bytes).digest('base64')}`, dist.integrity);
    const tar = gunzipSync(bytes).toString('latin1');
    assert.ok(tar.includes('package/node_modules/b/package.json') && !tar.includes('b/node_modules/b'));
    assert.equal((await get('missing')).status, 404);
    registry.serve({ packages, publicTarballs: true });
    const mirrored = (await (await get('b')).json()).versions['1.0.0'].dist.tarball;
    assert.equal(mirrored, 'https://registry.npmjs.org/b/-/b-1.0.0.tgz');
  } finally {
    await registry.stop();
  }
});

const failing = (run, text, kind = 'node_modules') => ({
  status: 'different',
  lockfile: null,
  steps: [{ run, path: { status: 'done' }, known: [], differences: [{ kind, text, intermittent: false }] }],
});

test('a failure shrinks to what causes it and keeps its kind', async () => {
  let testCase;
  // The "bug": `npm install` with a dependency on a package that has a peer dependency.
  const culprit = ({ packages, files }) =>
    Object.keys(files['package.json'].dependencies ?? {}).find((name) =>
      Object.values(packages[name] ?? {}).some(({ peerDependencies }) => peerDependencies),
    );
  const run = async (candidate) => {
    if (candidate.steps.at(-1).run[0] !== 'install' || !culprit(candidate)) {
      // Another failure must not replace the one being shrunk.
      if (Object.keys(candidate.packages).length < 2) return failing(['install'], 'exit 0 -> 1', 'exit');
      return { status: 'identical', steps: [] };
    }
    return failing(['install'], `- d node_modules/${culprit(candidate)} 0755`);
  };
  for (let i = 0; !testCase; i += 1) {
    const candidate = generateCase(`shrink-${i}`);
    candidate.steps = candidate.steps.filter(({ run: [command] }) => command === 'install').slice(0, 1);
    if (culprit(candidate) && Object.keys(candidate.packages).length > 6) testCase = candidate;
  }
  const { testCase: small } = await shrink(testCase, await run(testCase), { run, deadline: Infinity });
  assert.ok(culprit(small));
  assert.equal(small.steps.length, 1);
  assert.deepEqual(small.steps[0].edits, []);
  assert.equal(Object.keys(small.packages).length, 2);
  assert.deepEqual(Object.keys(small.files), ['package.json']);
  assert.ok(JSON.stringify(small).length < JSON.stringify(testCase).length / 3);
  assert.equal((await shrink(testCase, await run(testCase), { run, deadline: 0 })).testCase.seed, testCase.seed);
});

test('a project that npm deletes ends the comparison, not the run', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-'));
  t.after(() => fs.rmSync(workDir, { recursive: true, force: true }));
  const testCase = { npmrc: {}, files: { 'package.json': { name: 'project' } }, steps: [step('done'), step('done')].map(({ run }) => ({ edits: [], run })) };
  const compare = (deletedBy, exits = {}) => {
    const sandbox = {
      workDir,
      checkout: path.join(workDir, 'project'),
      logs: path.join(workDir, 'logs'),
      tmp: path.join(workDir, 'tmp'),
      remove: async (...names) => names.forEach((name) => fs.rmSync(path.join(workDir, name), { recursive: true, force: true })),
      npmIn: async ({ dir, hook }, checkout, { log }) => {
        if (deletedBy.includes(log)) fs.rmSync(checkout, { recursive: true });
        const stderr = hook ? '[npm-reflink] fast-path status=done\n' : '';
        return { exit: exits[log] ?? 0, stdout: '', stderr, tree: fs.existsSync(checkout) ? 'f package.json 0644 1 a links=1\n' : '', locks: {} };
      },
    };
    return new CaseRunner({ sandbox, registry: { serve() {} }, npmVersion: '10.9.11', npmMajor: 10 }).run(testCase);
  };
  assert.deepEqual([(await compare([])).status, (await compare([])).steps.length], ['identical', 2]);
  const both = await compare(['1.npm', '1.reflink']);
  assert.deepEqual([both.status, both.steps.length], ['identical', 1]);
  assert.equal((await compare(['1.reflink', '1.reflink-again'])).status, 'different');
  for (const again of ['1.npm-again', '1.reflink-again']) {
    const { status, steps } = await compare([again], { '2.reflink': 1 });
    assert.deepEqual([status, steps.length, steps[1].differences.every((d) => d.intermittent)], ['different', 2, true], again);
  }
});

test('repeats npm 10 more often when a bundle holds another bundle', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-parity-'));
  t.after(() => fs.rmSync(workDir, { recursive: true, force: true }));
  const nested = { a: { '1.0.0': { bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } }, b: { '1.0.0': { bundleDependencies: ['c'], $bundled: { c: '1.0.0' } } } };
  const flat = { a: nested.a, b: { '1.0.0': {} } };
  // Plain npm leaves out a file, except in its `rare`-th run.
  const compare = async (rare, { packages = nested, npmMajor = 10, exit = 0 } = {}) => {
    let plainRuns = 0;
    const sandbox = {
      workDir,
      checkout: path.join(workDir, 'project'),
      logs: path.join(workDir, 'logs'),
      tmp: path.join(workDir, 'tmp'),
      remove: async (...names) => names.forEach((name) => fs.rmSync(path.join(workDir, name), { recursive: true, force: true })),
      npmIn: async ({ dir, hook }) => {
        if (dir.startsWith('npm')) plainRuns += 1;
        const isRare = !hook && plainRuns === rare;
        const extra = hook || isRare ? 'f node_modules/c/index.js 0644 1 a links=1\n' : '';
        return { exit: isRare ? exit : 0, stdout: '', stderr: hook ? '[npm-reflink] fast-path status=done\n' : '', tree: `f package.json 0644 1 a links=1\n${extra}`, locks: {} };
      },
    };
    const testCase = { packages, npmrc: {}, files: { 'package.json': { name: 'project' } }, steps: [{ edits: [], run: ['ci'] }] };
    const { status } = await new CaseRunner({ sandbox, registry: { serve() {} }, npmVersion: `${npmMajor}.0.0`, npmMajor }).run(testCase);
    return [status, plainRuns];
  };
  assert.deepEqual(await compare(12), ['identical', 12], 'stops once plain npm did the same');
  assert.deepEqual(await compare(Infinity), ['different', 32], 'plain npm never does');
  for (const rare of [2, 12]) assert.deepEqual(await compare(rare, { exit: 'timeout' }), ['different', 32], 'a run cut short proves nothing');
  assert.deepEqual(await compare(12, { npmMajor: 11 }), ['different', 2]);
  assert.deepEqual(await compare(12, { packages: flat }), ['different', 2]);
});

test('a signature names the kind of difference, not the project', () => {
  const kind = (text, group) => signatureOf(failing(['ci'], text, group))[0];
  const same = [
    ['added 1 package, and audited 2 packages in <time>', 'added 7 packages, and audited 9 packages in <time>', 'stdout'],
    ['- l node_modules/.bin/a -> ../a/x', '- l node_modules/.bin/b -> ../b/y', 'bin-links'],
    ['x: ["packages"]["node_modules/a"]["dev"]: true -> (absent)', 'x: ["packages"]["node_modules/b"]["dev"]: (absent) -> true', 'package-lock'],
  ];
  for (const [a, b, group] of same) assert.equal(kind(a, group), kind(b, group), a);
  const other = [
    ['- d node_modules/a 0755', '+ d node_modules/a 0755', 'node_modules'],
    ['x: ["packages"]["node_modules/a"]["dev"]: true -> (absent)', 'x: ["packages"]["node_modules/a"]["peer"]: true -> (absent)', 'package-lock'],
    ['exit 0 -> 1', 'exit 1 -> 0', 'exit'],
  ];
  for (const [a, b, group] of other) assert.notEqual(kind(a, group), kind(b, group), a);
});

test('skips exactly what a known difference explains', () => {
  const audited = '\nadded 1 package, and audited 2 packages in 1s\n\nfound 0 vulnerabilities\n';
  const funding = '\n1 package is looking for funding\n  run `npm fund` for details\n';
  assert.deepEqual(known({ stdout: audited }, {}), [['no audit on the Fast-Path'], 0, false]);
  assert.deepEqual(known({ stdout: audited }, {}, { status: 'done-after-resolve' })[0], [], 'npm resolved it');
  assert.deepEqual(known({ stdout: audited.replace('added 1', 'added 2') }, {}).slice(0, 2), [['no audit on the Fast-Path'], 3], 'another count');
  assert.deepEqual(known({ stdout: `\nadded 1 package in 1s\n${funding}` }, {})[0], [], '#258 fixed the funding summary');

  const file = (location) => `d ${location} 0755\nf ${location}/package.json 0644 1 ${HASH} links=1\n`;

  const resolved = { status: 'noop', reason: 'manifest is out of sync', run: ['install'] };
  const flagged = (hidden, saved) => ({
    packages: { 'node_modules/a': saved },
    hidden: JSON.stringify({ packages: { 'node_modules/a': hidden } }),
  });
  const [stale, fresh] = [flagged({ dev: true }, {}), flagged({}, {})];
  assert.deepEqual(known(fresh, stale, resolved), [['old flags in the Hidden Lockfile'], 0, true]);
  const repeated = { ...resolved, reason: null };
  assert.deepEqual(known(fresh, stale, repeated), [['old flags in the Hidden Lockfile'], 0, true]);
  assert.deepEqual(known(fresh, stale, { ...repeated, run: ['ci'] })[0], [], 'npm ci');
  const withBundle = (run) => ({
    ...run,
    packages: { ...run.packages, 'node_modules/b/node_modules/c': { inBundle: true } },
    tree: file('node_modules/b/node_modules/c'),
  });
  assert.deepEqual(known(withBundle(fresh), withBundle(stale), repeated)[0], [], 'a bundle stays');
  const optional = { devOptional: true };
  const devOptional = [flagged(optional, optional), flagged({ dev: true }, optional)];
  assert.deepEqual(known(...devOptional, repeated)[1], 0, 'still a dev dependency');
  const notDev = [flagged(optional, optional), flagged({}, optional)];
  assert.deepEqual(known(...notDev, repeated)[0], [], 'was no dev dependency');
  assert.deepEqual(known(...notDev, resolved), [['old flags in the Hidden Lockfile'], 0, true]);
  assert.deepEqual(known(flagged({}, { dev: true }), flagged({ dev: true }, { dev: true }), resolved)[0], [], 'npm saved another flag');
  const unneeded = (extraneous) => ({ packages: { 'node_modules/a': {} }, hidden: JSON.stringify({ packages: { 'node_modules/a': { extraneous } } }) });
  assert.deepEqual(known(unneeded(), unneeded(true), resolved), [['old flags in the Hidden Lockfile'], 0, true]);

  const spare = (extraneous, inBundle = true) => ({
    packages: { 'node_modules/a': { inBundle } },
    hidden: JSON.stringify({ packages: { 'node_modules/a': { extraneous } } }),
  });
  assert.deepEqual(known(spare(true), spare(), resolved), [[271], 0, true]);
  assert.deepEqual(known(spare(true, false), spare(undefined, false), resolved)[0], [], 'not bundled');
  const saved = (flags) => ({ packages: { 'node_modules/a': { inBundle: true, ...flags } } });
  assert.deepEqual(known(saved({ extraneous: true }), saved({ optional: true }), resolved), [[271], 0, true]);
  assert.deepEqual(known(saved({}), saved({ optional: true }), resolved)[0], [], 'something needs it');

  const claims = { packages: { 'node_modules/a': { optional: true, os: ['win32'], bin: { tool: 'cli.js' } } } };
  const linked = (name) => ({ ...claims, tree: `l node_modules/.bin/${name} -> ../b/cli.js\n` });
  assert.deepEqual(known(claims, linked('tool'), { npmMajor: 10 }), [['bin of a skipped package'], 0, true]);
  assert.deepEqual(known(claims, linked('other'), { npmMajor: 10 })[0], []);
  assert.deepEqual(known(claims, linked('tool'), { npmVersion: '11.6.1' })[0], ['bin of a skipped package']);
  assert.deepEqual(known(claims, linked('tool'), { npmVersion: '11.6.2' })[0], [], 'fixed in npm');

  const warnings = (...names) => ({ stderr: names.map((name) => `npm warn ${name}\n`).join('') });
  const [early, late] = [warnings('tarball t', 'deprecated d', 'ERESOLVE e'), warnings('deprecated d', 'tarball t', 'ERESOLVE e')];
  assert.deepEqual(known(early, late, { npmMajor: 10 }), [['order of tarball warnings'], 0, false]);
  assert.deepEqual(known(early, warnings('tarball t', 'ERESOLVE e', 'deprecated d'), { npmMajor: 10 })[0], []);
  const twice = warnings('deprecated d', 'deprecated c', 'tarball t');
  assert.deepEqual(known(warnings('tarball t', 'deprecated c', 'deprecated d'), twice, { npmMajor: 10 })[0], ['order of tarball warnings']);
  assert.deepEqual(known(early, late)[0], [], 'npm 11 only with linked');
  assert.deepEqual(known(early, late, { testCase: { npmrc: { 'install-strategy': 'linked' } } })[0], ['order of tarball warnings']);

  const folder = 'd packages/a/node_modules 0755\n';
  assert.deepEqual(known({ tree: folder }, {}), [['empty node_modules of a workspace'], 0, true]);
  assert.deepEqual(known({ tree: folder + file('packages/a/node_modules/b') }, {})[0], [], 'it was not empty');
  assert.deepEqual(known({ tree: 'd node_modules/a 0755\n' }, {}, { npmVersion: '11.6.1' })[0], [], 'not in a workspace');
});

test('a rule for a bundled package leaves the other packages alone', () => {
  const packages = {
    'node_modules/a': { resolved: 'a.tgz', bundleDependencies: ['b'] },
    'node_modules/a/node_modules/b': { inBundle: true, version: '1.0.0', bin: { run: 'run.js' } },
    'node_modules/a/node_modules/c': { version: '1.0.0', bin: { run: 'run.js' } },
    'node_modules/d': { resolved: 'd.tgz', version: '1.0.0', bin: { run: 'run.js' } },
  };
  const bin = (at, mode, link = '') => ({ packages, tree: `f ${at}/run.js ${mode} 1 ${HASH} links=1\n${link}` });
  const modeOf = (at, link) => known(bin(at, '0755', link), bin(at, '0644', link));
  assert.deepEqual(modeOf('node_modules/a/node_modules/b'), [['mode of a bundled bin without a link'], 0, true]);
  assert.deepEqual(modeOf('node_modules/a/node_modules/c')[0], ['mode of a bundled bin without a link'], 'npm forgot inBundle');
  assert.deepEqual(modeOf('node_modules/a/node_modules/b', 'l node_modules/a/node_modules/.bin/run -> ../b/run.js\n')[0], [], 'linked');
  assert.deepEqual(modeOf('node_modules/d')[0], [], 'not bundled');
  const at = 'node_modules/a/node_modules/b';
  assert.deepEqual(known(bin(at, '0644'), bin(at, '0755'))[0], [], 'the other way round');

  const warns = (name) => ({ packages, stderr: `npm warn deprecated ${name}@1.0.0: old\n` });
  const resolved = { status: 'done-after-resolve', run: ['install'] };
  assert.deepEqual(known(warns('c'), { packages }, resolved), [['deprecated package in a bundle'], 0, false]);
  assert.deepEqual(known(warns('d'), { packages }, resolved)[0], [], 'not bundled');
  assert.deepEqual(known(warns('c'), { packages })[0], [], 'npm did not resolve it');
  const twice = { ...packages, 'node_modules/c': { resolved: 'c.tgz', version: '1.0.0' } };
  const [npm, once] = [`${warns('c').stderr}${warns('c').stderr}`, warns('c').stderr].map((stderr) => ({ packages: twice, stderr }));
  assert.deepEqual(known(npm, once, resolved)[0], ['deprecated package in a bundle']);
  assert.deepEqual(known(once, { packages: twice }, resolved)[0], [], 'no warning for the one from the registry');

  const added = (count, inBundle) => ({
    packages,
    stdout: `\nadded ${count} packages in 2s\n`,
    hidden: JSON.stringify({ packages: { 'node_modules/a': packages['node_modules/a'], 'node_modules/a/node_modules/c': { inBundle } } }),
  });
  assert.deepEqual(known(added(4), added(3), resolved), [['bundled package counted as added'], 0, false]);
  assert.deepEqual(known(added(4), added(3, true)), [['bundled package counted as added'], 0, true], 'from the lockfile');
  assert.deepEqual(known(added(5), added(3), resolved)[0], [], 'more than it bundles');
  const marked = (at, resolvedTo, inBundle) => ({
    hidden: JSON.stringify({ packages: { 'node_modules/a': packages['node_modules/a'], [at]: { resolved: resolvedTo, inBundle } } }),
  });
  for (const [at, resolvedTo] of [['node_modules/d'], ['node_modules/a/node_modules/d', 'd.tgz']]) {
    assert.deepEqual(known(marked(at, resolvedTo), marked(at, resolvedTo, true))[0], [], `${at} is in no bundle`);
  }

  const bundles = (...names) => ({ hidden: JSON.stringify({ packages: { 'node_modules/a': { bundleDependencies: names } } }) });
  assert.deepEqual(known(bundles('c', 'b'), bundles('b', 'c')), [['order of bundleDependencies in the Hidden Lockfile'], 0, true]);
  assert.deepEqual(known(bundles('c', 'b'), bundles('b'))[0], [], 'another list');
});

test('skips an empty folder only when it belongs to an omitted package', () => {
  const [parent, at] = ['node_modules/a', 'node_modules/a/node_modules/@s/b'];
  const tree = (...folders) => `f ${parent}/package.json 0644 1 ${HASH} links=1\n${folders.map((folder) => `d ${folder} 0755\n`).join('')}`;
  const run = (flags, ...folders) => ({ packages: { [parent]: {}, [at]: flags }, tree: tree(...folders) });
  const parents = [`${parent}/node_modules`, `${parent}/node_modules/@s`];
  const before = { edits: [], run: ['install'], exit: 0 };
  const update = (npmVersion, ...command) => ({ npmVersion, run: command, history: [before, { ...before, run: command }] });
  const omit = update('11.6.1', 'install', '--omit=optional');
  const rule = ['empty folder of an omitted package'];
  const optional = { optional: true };
  assert.deepEqual(known(run(optional, ...parents, at), run(optional), omit), [rule, 0, true]);
  const bundler = { ...optional, bundleDependencies: ['c'] };
  assert.deepEqual(known(run(bundler, ...parents, at, `${at}/node_modules`), run(bundler), omit), [rule, 0, true]);
  assert.equal(known(run(optional, ...parents, at, `${parent}/node_modules/c`), run(optional), omit)[1], 1, 'an unrelated folder');
  assert.equal(known(run(optional, ...parents, at, `${at}/node_modules`), run(optional), omit)[1], 1, 'it bundles nothing');
  assert.deepEqual(known(run({}, ...parents, at), run({}), omit)[0], [], 'nothing omits it');
  const others = [
    update('11.6.0', 'install', '--omit=optional'),
    update('11.6.2', 'install', '--omit=optional'),
    update('11.6.1', 'ci', '--omit=optional'),
    update('11.6.1', 'install', '--omit=dev'),
    { ...omit, history: [before] },
  ];
  for (const other of others) assert.deepEqual(known(run(optional, ...parents, at), run(optional), other)[0], [], JSON.stringify(other));
});

test('skips the packages of an omitted link that npm installs again', () => {
  const at = 'lk/node_modules/a';
  const tree = `f ${at}/package.json 0644 1 ${HASH} links=1\n`;
  const packages = { 'node_modules/lk': { link: true, resolved: 'lk' }, lk: { dev: true }, [at]: { dev: true } };
  const summary = (text) => `\n${text} in 1s\n`;
  const before = { edits: [], run: ['ci'], exit: 0 };
  const runs = (npmVersion, ...run) => ({ npmVersion, status: 'noop', run, history: [before, { ...before, run }] });
  const omit = runs('11.17.0', 'install', '--omit=dev');
  const check = (options, { files = tree, locked = packages, npm = 'added 1 package' } = {}) =>
    known({ packages: locked, tree: files, stdout: summary(npm) }, { packages: locked, tree: files, stdout: summary('up to date') }, options)[0];
  assert.deepEqual(check(omit), ['packages of an omitted link']);
  const audited = (text) => ({ packages, tree, stdout: summary(`${text} audited 6 packages`) });
  assert.deepEqual(known(audited('added 1 package, and'), audited('up to date,'), { ...omit, reason: 'npm resolved it' })[0], ['packages of an omitted link']);
  assert.deepEqual(check(omit, { npm: 'added 2 packages' }), [], 'more than the folder has');
  assert.deepEqual(check(omit, { npm: 'removed 1 package' }), [], 'another count');
  assert.deepEqual(check(omit, { files: '' }), [], 'neither installed them');
  assert.deepEqual(check(omit, { locked: { ...packages, lk: {} } }), [], 'nothing omits the link');
  const others = [
    runs('11.18.0', 'install', '--omit=dev'),
    runs('11.17.0', 'ci', '--omit=dev'),
    runs('11.17.0', 'install', '--omit=optional'),
    { ...omit, status: 'done' },
    { ...omit, history: [before] },
  ];
  for (const other of others) assert.deepEqual(check(other), [], JSON.stringify(other));
});

test('skips an empty folder on npm 10 only below a package with a command', () => {
  const [at, skipped] = ['node_modules/a', 'node_modules/c'];
  const file = `f ${at}/package.json 0644 1 ${HASH} links=1\n`;
  const run = (folders, { bin = { tool: 'a.js' }, bundler = { bundleDependencies: ['d'] }, more = '', sharing = { 'node_modules/b': {} } } = {}) => ({
    packages: { ...sharing, [at]: { bin }, [skipped]: { optional: true, os: ['win32'], ...bundler } },
    tree: `${file}${folders.map((folder) => `d ${folder} 0755\n`).join('')}${more}`,
  });
  const installed = { edits: [], run: ['install'], exit: 0 };
  const packages = { a: { '1.0.0': { bin: { tool: 'a.js' } } }, b: { '1.0.0': { bin: { tool: 'b.js' } } } };
  const update = { npmMajor: 10, status: 'done-after-resolve', run: ['install'], history: [installed, installed], packages };
  const rule = ['package with a shared command before npm 11.6.2'];
  const folders = [`${at}/node_modules`, `${at}/node_modules/@s`];
  assert.deepEqual(known(run(folders), run([]), update), [rule, 0, true]);
  assert.deepEqual(known(run(folders), run([]), { ...update, npmMajor: 11 })[0], [], 'npm 11');
  assert.deepEqual(known(run(folders), run([]), { ...update, status: 'done' })[0], [], 'npm did not resolve it');
  assert.deepEqual(known(run([], {}), run(folders), update)[0], [], 'npm-reflink has the folder');
  assert.deepEqual(known(run(folders), run([]), { ...update, history: [installed] })[0], [], 'the first install');
  assert.deepEqual(known(run(folders), run([]), { ...update, history: [{ ...installed, exit: 1 }, installed] })[0], [], 'the install before failed');
  for (const other of [{}, { b: { '1.0.0': { bin: { other: 'b.js' } } } }]) {
    assert.deepEqual(known(run(folders), run([]), { ...update, packages: { a: packages.a, ...other } })[0], [], 'no other package has the command');
  }
  for (const [what, value] of [['bin', null], ['bundler', {}], ['sharing', {}]]) {
    assert.deepEqual(known(run(folders, { [what]: value }), run([], { [what]: value }), update)[0], [], `without ${what}`);
  }
  assert.deepEqual(known(run([...folders, `${at}/node_modules/b`]), run([]), update)[0], [], 'the folder of a package');
  const extra = { more: `f ${at}/index.js 0644 1 ${HASH} links=1\n` };
  assert.deepEqual(known(run(folders, extra), run([]), update)[0], [], 'a file is missing too');
  const says = (summary) => ({ ...run([]), stdout: `\n${summary} in 2s\n` });
  assert.deepEqual(known(says('changed 2 packages'), says('changed 1 package'), update), [rule, 0, false]);
  for (const [npm, ours] of [[3, 1], [1, 0]]) assert.deepEqual(known(says(`changed ${npm} packages`), says(ours ? 'changed 1 package' : 'up to date'), update)[0], []);
  const older = { ...update, npmMajor: 11, npmVersion: '11.6.1' };
  assert.deepEqual(known(says('changed 2 packages'), says('changed 1 package'), older)[0], rule);
  assert.deepEqual(known(says('added 1 package, and changed 2 packages'), says('changed 1 package'), older)[0], [], 'npm lists no skipped package');
  assert.deepEqual(known(run(folders), run([]), older)[0], [], 'an empty folder on npm 11');
});

test('skips what npm writes about linked packages in the Hidden Lockfile, and no other entry', () => {
  const at = 'node_modules/.store/a@1.0.0-x/node_modules/a';
  const packages = { 'node_modules/a': { version: '1.0.0', integrity: 'sha512-a' } };
  const lists = (entries, tree = '') => ({ packages, tree, hidden: JSON.stringify({ packages: entries }) });
  const installed = { edits: [], run: ['install'], exit: 0 };
  const testCase = { npmrc: { 'install-strategy': 'linked' }, packages: { a: { '1.0.0': { bundleDependencies: ['b'] }, '2.0.0': {} } } };
  const resolved = { status: 'noop', reason: 'out of sync', run: ['install'], history: [installed, installed], testCase };
  const adds = (integrity, version = '1.0.0') => [lists({ [at]: { version, integrity } }), lists({ [at]: { version } })];
  const integrityRule = ['integrity in the Hidden Lockfile with linked'];
  assert.deepEqual(known(...adds('sha512-a'), resolved), [integrityRule, 0, true]);
  for (const other of [['sha512-b'], ['sha512-a', '2.0.0']]) assert.deepEqual(known(...adds(...other), resolved)[0], [], 'not that package in package-lock.json');
  for (const other of [{ reason: null }, { testCase: {} }]) assert.deepEqual(known(...adds('sha512-a'), { ...resolved, ...other })[0], []);

  const removedRule = ['removed package in the Hidden Lockfile with linked'];
  const keeps = (tree, version = '1.0.0') => [lists({ [at]: { version } }, tree), lists({}, tree)];
  assert.deepEqual(known(...keeps(''), resolved), [removedRule, 0, true]);
  assert.deepEqual(known(...keeps(`d ${at} 0755\n`), resolved)[0], [], 'the package is still there');
  for (const other of [{ history: [installed] }, { testCase: {} }, { npmMajor: 10 }, { version: '2.0.0' }]) assert.deepEqual(known(...keeps('', other.version), { ...resolved, ...other })[0], []);
});

test('skips a deprecation warning on npm 10 only below a skipped package', () => {
  const compare = (npmMajor, excludes, warned = '2.0.0') => {
    const packages = {
      'node_modules/a': { version: '1.0.0', optional: true, dependencies: { b: '2.0.0' }, ...excludes },
      'node_modules/a/node_modules/b': { version: '2.0.0', optional: true, deprecated: 'old' },
    };
    return known({ packages, stderr: `npm warn deprecated b@${warned}: old\n` }, { packages }, { npmMajor });
  };
  const rule = ['deprecated package below a skipped one on npm 10'];
  for (const excludes of [{ os: ['win32'] }, { engines: { node: '>=99' } }]) {
    assert.deepEqual(compare(10, excludes), [rule, 0, false]);
    assert.deepEqual(compare(11, excludes)[0], [], 'npm 11');
    assert.deepEqual(compare(10, excludes, '3.0.0')[0], [], 'another version');
  }
  assert.deepEqual(compare(10, { engines: { node: '>=1' } })[0], [], 'npm did not skip it');

  const packages = {
    'node_modules/a': { version: '1.0.0', optional: true, dependencies: { b: '1.0.0' }, engines: { node: '>=99' } },
    'node_modules/b': { version: '1.0.0', optional: true, deprecated: 'old' },
    'node_modules/c': { version: '1.0.0', optional: true, dependencies: { b: '1.0.0' } },
  };
  const tree = ['b', 'c'].map((name) => `f node_modules/${name}/package.json 0644 1 ${HASH} links=1\n`).join('');
  const shared = known({ packages, tree, stderr: 'npm warn deprecated b@1.0.0: old\n' }, { packages, tree }, { npmMajor: 10 });
  assert.deepEqual(shared[0], [], 'an installed package needs it too');
});

test('skips the bundled package that `--omit` deletes, and no other', () => {
  const at = 'node_modules/a/node_modules/b';
  const entry = { version: '1.0.0', extraneous: true, inBundle: true };
  const run = (b, installed) => {
    const packages = {
      'node_modules/a': { optional: true, bundleDependencies: ['b'], dependencies: { b: '1.0.0' } },
      [at]: b,
      'node_modules/skip': { optional: true, os: ['win32'], optionalDependencies: { a: '1.0.0' } },
    };
    const files = ['node_modules/a', ...(installed ? [at] : [])].map((folder) => `d ${folder} 0755\nf ${folder}/package.json 0644 1 ${HASH} links=1\n`);
    return { packages, hidden: JSON.stringify({ packages: installed ? { [at]: b } : {} }), tree: files.join('') };
  };
  const omits = ['install', '--omit=dev'];
  const again = {
    npmMajor: 10,
    status: 'noop',
    run: omits,
    testCase: { files: { 'package.json': { workspaces: ['packages/*'] } } },
    history: [{ edits: [], run: ['install'], exit: 0 }, { edits: [], run: omits, exit: 0 }],
  };
  const names = (b, extra) => known(run(b, false), run(b, true), { ...again, ...extra })[0];
  assert.deepEqual(known(run(entry, false), run(entry, true), again), [['bundled package only a skipped one needs'], 0, true]);
  assert.deepEqual(names(entry, { npmVersion: '11.2.0' }), ['bundled package only a skipped one needs']);
  assert.deepEqual(names(entry, { npmVersion: '11.3.0' }), [], 'fixed in npm');
  assert.deepEqual(names(entry, { run: ['install'] }), [], 'nothing is omitted');
  assert.deepEqual(names(entry, { run: ['ci', '--omit=dev'] }), [], 'npm ci');
  assert.deepEqual(names(entry, { history: again.history.slice(1) }), [], 'the first install');
  const manifest = (fields, npmrc = {}) => ({ testCase: { npmrc, files: { 'package.json': fields } } });
  const peers = { peerDependencies: { c: '1.0.0' } };
  assert.equal(names(entry, manifest({ dependencies: { c: '1.0.0' }, devDependencies: { c: '1.0.0' } })).length, 1, 'in both sections');
  assert.equal(names(entry, manifest(peers, { 'legacy-peer-deps': 'true' })).length, 1, 'legacy peers');
  assert.deepEqual(names(entry, manifest({ dependencies: { c: '1.0.0' }, devDependencies: { d: '1.0.0' } })), [], 'no package in both');
  assert.deepEqual(names(entry, manifest(peers)), [], 'peers without legacy-peer-deps');
  assert.deepEqual(names(entry, manifest({}, { 'legacy-peer-deps': 'true' })), [], 'legacy-peer-deps without peers');
  const printed = (before, after) => known({ ...run(entry, false), stdout: `\n${before} in 1s\n` }, { ...run(entry, true), stdout: `\n${after} in 1s\n` }, again)[1];
  assert.equal(printed('removed 1 package', 'up to date'), 0);
  assert.equal(printed('removed 2 packages', 'up to date'), 2, 'more than npm deletes');
  assert.equal(printed('removed 1 package', 'added 1 package'), 2, 'another count');
  assert.notEqual(printed('removed 1 package', 'up to date (unexpected output)'), 0, 'other text on the line');
  assert.deepEqual(names({ ...entry, extraneous: undefined, optional: true }), [], 'npm still knows who needs it');
  assert.deepEqual(names({ ...entry, inBundle: undefined }), [], 'not bundled');
});

test('skips the copy that npm drops from a workspace, and no other', () => {
  const project = (rule, range = '1.0.0') => ({
    npmVersion: '11.10.0',
    testCase: { files: { 'package.json': { overrides: { a: rule } } } },
    packages: {
      'node_modules/a': { version: '1.1.0' },
      'node_modules/d': { link: true },
      'packages/d': { version: '1.0.0', dependencies: { a: range, c: '1.0.0' } },
      'packages/d/node_modules/a': { version: '1.0.0', bin: { a: 'cli.js' } },
      'packages/d/node_modules/c': { version: '1.0.0' },
    },
  });
  const file = (at) => `d ${at} 0755\nf ${at}/package.json 0644 1 ${HASH} links=1\n`;
  const copy = `d packages/d/node_modules 0755\n${file('packages/d/node_modules/a')}${file('packages/d/node_modules/a/node_modules/b')}`;
  const bins = 'd packages/d/node_modules/.bin 0755\nl packages/d/node_modules/.bin/a -> ../a/cli.js\n';
  const check = ({ packages, ...run }, tree = copy + bins, extra = {}) =>
    known({ packages, stdout: '\nadded 2 packages in 1s\n' }, { packages, stdout: '\nadded 3 packages in 1s\n', tree }, { ...run, ...extra });
  assert.deepEqual(check(project({ b: '1.0.0' })), [['workspace copy of an overridden package'], 0, true]);
  assert.deepEqual(check(project({ b: '1.0.0' }), copy + bins, { run: ['install'] })[0], ['workspace copy of an overridden package']);
  for (const npmVersion of ['11.2.0', '11.14.0', '10.9.11']) {
    assert.deepEqual(check(project({ b: '1.0.0' }), copy, { npmVersion })[0], [], npmVersion);
  }
  assert.deepEqual(check(project('1.0.0'))[0], [], 'the override sets a version');
  assert.deepEqual(check(project({ '.': '1.0.0', b: '1.0.0' }))[0], [], 'so does this one');
  assert.deepEqual(check(project({ b: '1.0.0' }, '^1.0.0'))[0], [], "the root's version fits");
  assert.equal(check(project({ b: '1.0.0' }), copy + file('packages/d/node_modules/c'))[1], 2, 'another package');

  const flagged = (entry) => {
    const run = project({ b: '1.0.0' });
    Object.assign(run.packages['packages/d/node_modules/a'], entry);
    return run;
  };
  const omitDev = { run: ['ci', '--omit=dev'] };
  assert.deepEqual(check(flagged({ dev: true }))[0], ['workspace copy of an overridden package']);
  assert.deepEqual(check(flagged({ dev: true }), copy + bins, omitDev)[0], [], '--omit leaves it out');
  assert.deepEqual(check(flagged({ optional: true, os: ['win32'] }))[0], [], 'it is for another platform');
  assert.deepEqual(check(flagged({ optional: true, engines: { node: '>=99' } }))[0], [], 'its engines rule it out');
  assert.deepEqual(check(project({ b: '1.0.0' }), 'd packages/d/node_modules 0755\n')[0], [], 'npm-reflink lacks the copy too');
  const { packages, ...run } = project({ b: '1.0.0' });
  const unexplained = (before, after) => known({ packages, stdout: before }, { packages, stdout: after, tree: copy + bins }, run)[1];
  const summary = (text) => `\n${text} in 1s\n`;
  assert.equal(unexplained(summary('up to date'), summary('added 1 package')), 0);
  assert.equal(unexplained(summary('removed 2 packages'), summary('added 1 package, and removed 2 packages')), 0);
  assert.equal(unexplained(summary('added 2 packages'), summary('removed 97 packages')), 2, 'removed');
  assert.equal(unexplained(summary('added 2 packages'), summary('added 1 package')), 2, 'fewer');
  assert.equal(unexplained(summary('added 2 packages'), summary('added 9 packages')), 2, 'more than the copy');
});

test('skips what older npm writes about packages it skipped', () => {
  const listed = (...names) => {
    const entries = {
      'node_modules/a': { version: '1.0.0', ideallyInert: true },
      'node_modules/a/node_modules/b': { version: '1.0.0' },
      'node_modules/b': { version: '2.0.0' },
    };
    return { hidden: JSON.stringify({ packages: Object.fromEntries(names.map((at) => [`node_modules/${at}`, entries[`node_modules/${at}`]])) }) };
  };
  const warns = (version) => ({ stderr: `npm warn deprecated b@${version}: old\n` });
  const nested = listed('a', 'a/node_modules/b', 'b');
  assert.deepEqual(known(nested, listed('b')), [['ideallyInert packages'], 0, true]);
  const prints = (summary) => ({ stdout: `\n${summary} in 2s\n` });
  const both = { ...nested, ...prints('added 3 packages') };
  assert.deepEqual(known(both, { ...listed('b'), ...prints('added 1 package') }).slice(0, 2), [['ideallyInert packages'], 0]);
  assert.deepEqual(known({ ...nested, ...prints('added 2 packages') }, { ...listed('b'), ...prints('up to date') }).slice(0, 2), [['ideallyInert packages'], 0]);
  assert.equal(known(both, { ...listed('b'), ...prints('changed 1 package') })[1], 2, 'not a count of added packages');
  const audited = [{ ...nested, ...prints('added 2 packages, and audited 4 packages') }, { ...listed('b'), ...prints('up to date, audited 4 packages') }];
  assert.equal(known(...audited, { status: 'noop', reason: 'out of sync' })[1], 0, 'npm resolved first');
  const asks = { stdout: `${prints('added 3 packages').stdout}\n1 package is looking for funding\n  run \`npm fund\` for details\n` };
  assert.ok(known({ ...nested, ...asks }, { ...listed('b'), ...prints('added 1 package') })[1] > 0, 'no skipped package has funding');
  assert.deepEqual(known({ ...nested, ...prints('up to date') }, { ...nested, ...prints('added 1 package') })[0], [], 'both list them');
  assert.deepEqual(known({ ...nested, ...warns('1.0.0') }, listed('b')).slice(0, 2), [['ideallyInert packages'], 0]);
  assert.equal(known({ ...nested, ...warns('2.0.0') }, listed('b'))[1], 1, 'npm installed that version');
  assert.equal(known(nested, listed())[1], 1, 'b is not below a skipped package');

  const failed = (stderr) => ({ exit: 1, stderr: `${stderr}npm error code ENOENT\n` });
  const linked = { npmMajor: 10, status: 'fallback', testCase: { npmrc: { 'install-strategy': 'linked' } } };
  const tar = "npm warn tar ENOENT: Cannot cd into 'node_modules/a'\n";
  assert.deepEqual(known(failed(tar), failed(''), linked), [['links left by a failed install with linked'], 0, false]);
  assert.deepEqual(known({ stderr: tar }, {}, linked)[0], [], 'the install did not fail');
});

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

test('adds up the skipped and the bundled packages that npm counts', () => {
  const packages = { 'node_modules/a': { bundleDependencies: ['b'] }, 'node_modules/a/node_modules/c': {} };
  const adds = (added, hidden) => ({ packages, stdout: `\nadded ${added} packages in 2s\n`, hidden: JSON.stringify({ packages: hidden }) });
  const skipped = { 'node_modules/s': { ideallyInert: true } };
  const rules = ['ideallyInert packages', 'bundled package counted as added'];
  assert.deepEqual(known(adds(5, skipped), adds(3, {})), [rules, 0, true]);
  assert.ok(known(adds(6, skipped), adds(3, {}))[1] > 0, 'one more than both');

  const linked = { status: 'done-after-resolve', testCase: { npmrc: { 'install-strategy': 'linked' } } };
  const says = (counts) => ({ stdout: `\n${counts}udited 5 packages in 2s\n` });
  assert.deepEqual(known(says('added 1 package, and a'), says('up to date, a'), linked), [['added count with linked'], 0, false]);
  assert.deepEqual(known(says('up to date, a'), says('added 1 package, and a'), linked)[0], [], 'npm-reflink counts more');
  assert.deepEqual(known(says('added 1 package, and changed 1 package, and a'), says('up to date, a'), linked)[0], [], 'npm changed one too');
});

test('skips npm ci only when it rejects what npm wrote', () => {
  const packages = {
    'node_modules/a': { bundleDependencies: ['b'] },
    'node_modules/a/node_modules/b': { inBundle: true, dependencies: { c: 'latest', d: '^1.0.0' } },
  };
  const rejects = (...complaints) => ({
    exit: 1,
    stdout: '',
    packages,
    stderr: ['npm error code EUSAGE', ...complaints.map((text) => `npm error ${text}`), ''].join('\n'),
  });
  const installed = { packages, tree: 'd node_modules/a 0755\n' };
  const testCase = { files: { 'package.json': { overrides: { x: '1.0.0' } } } };
  const rule = ['npm ci rejects its own lockfile'];
  assert.deepEqual(known(rejects('Missing: c@2.0.0 from lock file'), installed), [rule, 0, true]);
  assert.deepEqual(known(rejects('Missing: x@ from lock file'), installed, { testCase }), [rule, 0, true]);
  assert.deepEqual(known(rejects('Missing: d@1.0.0 from lock file'), installed)[0], [], 'no dist-tag');
  assert.deepEqual(known(rejects('Missing: c@2.0.0 from lock file', 'Missing: d@1.0.0 from lock file'), installed)[0], [], 'one of two');
  assert.deepEqual(known(rejects('Missing: x@ from lock file'), installed)[0], [], 'no override');
  const drop = { edits: [{ file: 'package.json', key: ['overrides'], value: null }], run: ['install'], exit: 0 };
  const ci = { edits: [], run: ['ci'], exit: 1 };
  const missing = [rejects('Missing: x@ from lock file'), installed];
  assert.deepEqual(known(...missing, { testCase, history: [drop, ci] })[0], [], 'the override is gone');
  assert.deepEqual(known(...missing, { testCase, history: [{ ...ci, edits: [{ ...drop.edits[0], value: { x: '2.0.0' } }] }] })[0], [], 'npm did not write it');
});

test('skips the damaged lockfile warning only for a tree with a bundle that npm resolved', () => {
  const warning = ['invalid or damaged lockfile detected', 'please re-try this operation once it completes'];
  const run = (packages, lines = []) => ({ packages, stderr: lines.map((line) => `npm warn reify ${line}\n`).join('') });
  const bundled = { 'node_modules/a/node_modules/b': { inBundle: true } };
  const resolved = { status: 'done-after-resolve', run: ['install'] };
  assert.deepEqual(known(run(bundled, warning), run(bundled), resolved), [['damaged lockfile warning'], 0, false]);
  assert.deepEqual(known(run(bundled), run(bundled, warning), resolved)[0], [], 'only npm-reflink warns');
  assert.deepEqual(known(run({}, warning), run({}), resolved)[0], [], 'no bundle');
  assert.deepEqual(known(run(bundled, warning), run(bundled), { ...resolved, status: 'done' })[0], [], 'npm did not resolve');
});

test('every rule has a project that shows it, and names its docs section', () => {
  const rules = RULES.map(({ known: name }) => name);
  assert.deepEqual(KNOWN_CASES.map(({ known: name }) => name).sort(), rules.sort());
  const platforms = fs.readFileSync(new URL('../../docs/platforms.md', import.meta.url), 'utf8');
  for (const { known: name, docs } of RULES) {
    if (docs) assert.ok(platforms.includes(`### ${/"(.+)"/.exec(docs)[1]}\n`), `${name}: ${docs}`);
  }
  const inert = KNOWN_CASES.find(({ known: name }) => name === 'ideallyInert packages');
  const applies = ['10.9.0', '11.2.9', '11.3.0', '11.6.1', '11.6.2', '11.10.0'].map((version) => appliesTo(inert, version));
  assert.deepEqual(applies, [false, false, true, true, false, false]);
  const later = KNOWN_CASES.find(({ known: name }) => name === 'mode of a bundled bin without a link');
  assert.deepEqual(['10.9.11', '11.6.2', '11.6.3', '12.0.0'].map((version) => appliesTo(later, version)), [true, false, true, true]);
});

test('a known difference stops only when the comparison finished without it', () => {
  const ran = (status, ...names) => ({ status, steps: [{ known: names }] });
  assert.equal(hasStopped({ known: 271 }, ran('identical')), true);
  assert.equal(hasStopped({ known: 271 }, ran('identical', 271)), false);
  assert.equal(hasStopped({ known: 271 }, ran('skipped')), false);
  assert.equal(hasStopped({ known: 271, timing: true }, ran('identical')), false);
  assert.equal(hasStopped({}, ran('identical')), false);
});

test('a replay counts only when it fails like the original', () => {
  const ran = (status, ...kinds) => ({
    status,
    steps: [{ run: ['ci'], path: { status: 'done' }, differences: kinds.map((kind) => ({ kind, text: 'exit 1 -> 0' })) }],
  });
  const original = ran('different', 'exit', 'stdout');
  assert.equal(failsLike(original, ran('different', 'exit')), true);
  assert.equal(failsLike(original, ran('different', 'stderr')), false);
  assert.equal(failsLike(original, ran('different', 'exit', 'stderr')), false);
  assert.equal(failsLike(original, ran('identical')), false);
});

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
    fell('cache-miss', true), fell('cache-miss', false), fell('existing-tree', false),
    { seed: 'known-271', npm: '11.1.0', known: 271, status: 'stopped', steps: [step('done')], failure: stopped },
  ]);
  assert.match(more, /\| cache-miss \| yes \| 1 \|/);
  assert.match(more, /\| cache-miss \| \*\*no\*\* \| 1 \|/);
  assert.match(more, /\| existing-tree \| yes \| 1 \|/);
  assert.match(more, /did 0 of the 3 installs/, 'a known case does not count for the share');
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
