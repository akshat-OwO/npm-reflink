// Tests for the parts of the nightly parity run that decide what is a difference and what is
// published. Run: node --test scripts/nightly-parity/nightly-parity.test.mjs

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { generateCase } from '../generated-parity/generate.mjs';
import { Registry } from '../generated-parity/registry.mjs';
import { compareRuns, inconclusive, installPath, normalizeOutput, settle } from './compare.mjs';
import { readCorpus, shardOf } from './corpus.mjs';
import { planShards } from './plan.mjs';
import { mergeState, parseState, renderIssue, renderSummary, updateIssue } from './report.mjs';
import { compareScenarios, projectStatus } from './run.mjs';
import { nightlySandbox, Sandbox } from './sandbox.mjs';

const WORK = '/work';
const HASH = 'a'.repeat(64);
const LOCK = JSON.stringify({ packages: { 'node_modules/a': { version: '1.0.0', dev: true } } });
const HIDDEN = 'node_modules/.package-lock.json';

function run(changes = {}) {
  return {
    exit: 0,
    stdout: '\nadded 1 package in 2s\n',
    stderr: '',
    tree: `f package-lock.json 0644 10 ${HASH} links=1\nf node_modules/a/x.js 0644 5 ${HASH} links=1\n`,
    locks: { 'package-lock.json': LOCK },
    ...changes,
  };
}

function kinds(a, b) {
  return [...compareRuns(a, b, WORK).found.values()].map(({ kind, text }) => `${kind}: ${text}`);
}

test('reports each part of an install that differs, and nothing else', () => {
  const other = 'b'.repeat(64);
  const cases = [
    ['same install', {}, []],
    ['time and debug lines', { stdout: '\nadded 1 package in 340ms\n', stderr: '[npm-reflink] hook x\n' }, []],
    ['debug-only notice', { stderr: 'npm-reflink: copy-on-write fallback for devices (1, 1): x\n' }, []],
    ['internal error', { stderr: 'npm-reflink fast-path internal error: x\n' }, ['stderr: + npm-reflink fast-path internal error: x']],
    ['exit code', { exit: 1 }, ['exit: exit 0 -> 1']],
    ['hang', { exit: 'timeout' }, ['exit: exit 0 -> timeout']],
    ['lost warning', { stderr: 'npm warn x\n' }, ['stderr: + npm warn x']],
    ['repeated line', { stdout: '\n\nadded 1 package in 2s\n' }, ['stdout: + ']],
    [
      'package missing',
      { tree: `f package-lock.json 0644 10 ${HASH} links=1\n` },
      [`node_modules: - f node_modules/a/x.js 0644 5 ${HASH} links=1`],
    ],
    [
      'mode',
      { tree: run().tree.replace('x.js 0644', 'x.js 0755') },
      ['node_modules: ~ node_modules/a/x.js: mode 0644 -> 0755'],
    ],
    ['read-only hardlink', { tree: run().tree.replace('x.js 0644', 'x.js 0444').replace(/links=1\n$/, 'links=2\n') }, []],
    [
      'lockfile field',
      { tree: run().tree.replace(HASH, other), locks: { 'package-lock.json': LOCK.replace('true', 'false') } },
      ['package-lock: package-lock.json: ["packages"]["node_modules/a"]["dev"]: true -> false'],
    ],
    [
      'lockfile bytes',
      { tree: run().tree.replace(HASH, other), locks: { 'package-lock.json': `${LOCK}\n` } },
      ['package-lock: package-lock.json: same JSON, different key order or formatting'],
    ],
  ];
  for (const [name, changes, expected] of cases) assert.deepEqual(kinds(run(), run(changes)), expected, name);
});

test('accepts an unchanged yarn.lock only with the warning about it', () => {
  const warning = 'npm warn npm-reflink found yarn.lock. Updating it is not supported, so it was left as it is';
  const withYarnLock = (hash, changes = {}, file = 'yarn.lock', mode = '0644') =>
    run({ tree: `${run().tree}f ${file} ${mode} 5 ${hash} links=1\n`, ...changes });
  const plain = withYarnLock('b'.repeat(64));
  const warned = { stderr: `${warning}\n`, keptYarnLock: 'yarn.lock' };
  const contents = (file) => `project-files: ~ ${file}: contents differ (5 ${'b'.repeat(64)} -> 5 ${HASH})`;
  const cases = [
    ['kept and warned', plain, withYarnLock(HASH, warned), []],
    ['npm had nothing to update', withYarnLock(HASH), withYarnLock(HASH, warned), []],
    ['kept without the warning', plain, withYarnLock(HASH, { keptYarnLock: 'yarn.lock' }), [contents('yarn.lock')]],
    [
      'warned but changed',
      plain,
      withYarnLock(HASH, { ...warned, keptYarnLock: null }),
      [contents('yarn.lock'), `stderr: + ${warning}`],
    ],
    ['warned twice', plain, withYarnLock(HASH, { ...warned, stderr: `${warning}\n`.repeat(2) }), [`stderr: + ${warning}`]],
    ['another mode', plain, withYarnLock(HASH, warned, 'yarn.lock', '0755'), ['project-files: ~ yarn.lock: mode 0644 -> 0755']],
    [
      'a yarn.lock in another folder',
      withYarnLock('b'.repeat(64), {}, 'app/yarn.lock'),
      withYarnLock(HASH, warned, 'app/yarn.lock'),
      [contents('app/yarn.lock')],
    ],
  ];
  for (const [name, a, b, expected] of cases) assert.deepEqual(kinds(a, b), expected, name);
});

test('names bin links and the Hidden Lockfile, also in a subfolder', () => {
  const tree = (target, hash) =>
    `l app/node_modules/.bin/a -> ${target}\nf app/${HIDDEN} 0644 5 ${hash} links=1\n`;
  const a = run({ tree: tree('../a/x', HASH), locks: { [`app/${HIDDEN}`]: '{"a":1}' } });
  const b = run({ tree: tree('../b/x', 'b'.repeat(64)), locks: { [`app/${HIDDEN}`]: '{}' } });
  assert.deepEqual(kinds(a, b), [
    'bin-links: ~ app/node_modules/.bin/a: symlink target ../a/x -> ../b/x',
    `hidden-lockfile: app/${HIDDEN}: ["a"]: 1 -> (absent)`,
  ]);
});

test('compares adjacent npm extraction warnings by text and count on stderr', () => {
  const deprecated = 'npm warn deprecated old@1.0.0: unsupported';
  const fallback = 'npm warn gitignore-fallback No .npmignore file found, using .gitignore for file exclusion. Consider creating a .npmignore file to explicitly control published files.';
  const tarWarn = 'npm warn tar TAR_ENTRY_ERROR TAR_SYMLINK_ERROR: Cannot extract through symbolic link';
  const warnings = (...lines) => run({ stderr: lines.join('\n') });
  const mixed = warnings(fallback, deprecated, tarWarn, fallback);
  assert.deepEqual(kinds(mixed, warnings(tarWarn, deprecated, fallback, fallback)), []);
  assert.deepEqual(kinds(mixed, warnings(deprecated, tarWarn, fallback)), [`stderr: - ${fallback}`]);
  assert.deepEqual(kinds(warnings(tarWarn, deprecated), warnings(deprecated)), [`stderr: - ${tarWarn}`]);
  assert.deepEqual(kinds(warnings(fallback), warnings(fallback + '!')), [
    `stderr: - ${fallback}`, `stderr: + ${fallback}!`,
  ]);
  for (const boundary of ['npm warn ERESOLVE conflict', 'npm error failed', 'script output']) {
    const moved = kinds(warnings(fallback, boundary, deprecated), warnings(deprecated, boundary, fallback));
    assert.match(moved.join(), /^stderr: same lines, other order/, boundary);
    const movedTar = kinds(warnings(tarWarn, boundary, deprecated), warnings(deprecated, boundary, tarWarn));
    assert.match(movedTar.join(), /^stderr: same lines, other order/, boundary);
  }
  const stdout = (...lines) => run({ stdout: lines.join('\n') });
  assert.match(kinds(stdout(fallback, deprecated), stdout(deprecated, fallback)).join(), /^stdout: same lines, other order/);
  assert.match(kinds(stdout(tarWarn, deprecated), stdout(deprecated, tarWarn)).join(), /^stdout: same lines, other order/);
});

test('ignores the order of neighbouring deprecations and engine warning blocks', () => {
  const lines = (...names) => run({ stderr: names.map((name) => `npm warn ${name}\n`).join('') });
  assert.deepEqual(kinds(lines('deprecated a', 'deprecated b'), lines('deprecated b', 'deprecated a')), []);
  // The lines of one message, one of them empty.
  assert.deepEqual(kinds(lines('deprecated b', 'deprecated', 'deprecated a'), lines('deprecated a', 'deprecated b', 'deprecated')), []);
  assert.deepEqual(kinds(lines('deprecated a', 'deprecated b'), lines('deprecated a')), [
    'stderr: - npm warn deprecated b',
  ]);
  const engine = (name, node = '1.x') =>
    ['Unsupported engine {', `  package: '${name}',`, `  required: { node: '${node}' }`, '}'].map((line) => `EBADENGINE ${line}`);
  assert.deepEqual(kinds(lines(...engine('a'), ...engine('b')), lines(...engine('b'), ...engine('a'))), []);
  // The same lines, but each package with the other one's range.
  const swapped = kinds(lines(...engine('a', '1.x'), ...engine('b', '2.x')), lines(...engine('a', '2.x'), ...engine('b', '1.x')));
  assert.match(swapped.join(), /^stderr: same lines, other order/);
  const [moved] = kinds(lines('ERESOLVE a', 'EBADENGINE b'), lines('EBADENGINE b', 'ERESOLVE a'));
  assert.match(moved, /^stderr: same lines, other order from line 1/);
});

test('hides times and the paths that name a cache, a log or a temporary clone', () => {
  const line = (side, id) =>
    `npm error in ${WORK}/${side}/cache/_logs/2026-12-22T00_00_0${id}Z-debug-0.log and ${WORK}/${side}/cache/_logs/2026-12-22T00_00_0${id}Z-eresolve-report.txt and ${WORK}/${side}/cache/_cacache/tmp/git-clone${id}/x with a date before 1/${id}/2026, 1:00:00 AM.`;
  assert.deepEqual(normalizeOutput(line('npm', 1), WORK), normalizeOutput(line('reflink-again', 2), WORK));
});

test('discards only what plain npm does not reproduce', () => {
  const found = (changes) => compareRuns(run(), run(changes), WORK).found;
  const both = { exit: 1, stderr: 'npm warn x\n' };
  const settled = settle(found(both), found({ stderr: 'npm warn x\n' }), found(both));
  assert.deepEqual(settled, {
    differences: [{ kind: 'exit', text: 'exit 0 -> 1', intermittent: false }],
    discarded: 1,
  });
  const debug = found({ stderr: 'npm-reflink fast-path internal error: x\n' });
  assert.deepEqual(settle(debug, found({}), found({})), { differences: [], discarded: 1 }, 'debug only');
  assert.equal(settle(debug, found({}), debug).differences.length, 1, 'users see it too');
  const [difference] = settle(found({ exit: 1 }), found({}), found({})).differences;
  assert.equal(difference.intermittent, true);
});

test('tells failures of the network, the disk or npm itself from results', () => {
  const cases = [
    [1, 'npm error code E503\n', 'E503'],
    [1, 'npm ERR! code ECONNRESET\n', 'ECONNRESET'],
    [1, 'npm error code 128\nnpm error fatal: Could not resolve host: github.com\n', 'Could not resolve host'],
    [1, 'npm error code EADDRNOTAVAIL\nnpm error request to https://r/x failed, reason: \n', 'request to https://r/x failed'],
    [1, 'npm error Exit handler never called!\n', 'Exit handler never called'],
    [1, 'npm error code E404\n', null],
    [1, 'npm error code ERESOLVE\n', null],
    [1, 'npm error code EINTEGRITY\n', null],
    [0, 'npm warn code E503\n', null],
    [1, 'npm error code ENOSPC\n', 'ENOSPC'],
    [0, 'npm-reflink fast-path internal error: write: No space left on device (os error 28)\n', 'No space left on device'],
  ];
  for (const [exit, stderr, expected] of cases) assert.equal(inconclusive({ exit, stderr }), expected, stderr);
  const killed = { exit: 'SIGKILL', stderr: '' };
  assert.equal(inconclusive(killed, { plain: true }), 'killed by SIGKILL');
  assert.equal(inconclusive(killed), null, 'a killed npm-reflink install is a difference');
});

test('names the path an install took', () => {
  const line = (text) => `[npm-reflink] ${text}\n`;
  const fallback = line('fast-path status=fallback reason="missing \\"x\\" lockfile" plan=1ms');
  const cases = [
    ['', { status: 'not-loaded' }],
    [line('hook x'), { status: 'none', reason: null, extract: null }],
    [line('fast-path status=prefetch') + line('fast-path status=done'), { status: 'done', reason: null, extract: null }],
    [
      fallback + line('hook extract hook: hits=3 (2 prefetched) misses=1 bypassed=0'),
      { status: 'fallback', reason: 'missing \\"x\\" lockfile', extract: { hits: 3, misses: 1 } },
    ],
    [
      line('fast-path status=prefetch') + 'npm-reflink fast-path internal error: bad gzip\n' + line('hook fallback: fast-path exited with status 1'),
      { status: 'error', reason: 'bad gzip', extract: null },
    ],
    [
      line('fast-path status=prefetch') + line('hook fallback: prefetch failed (fetch error)'),
      { status: 'fallback', reason: 'prefetch failed (fetch error)', extract: null },
    ],
    [
      fallback + line('hook fallback: status=fallback reason=missing "x" lockfile') + line('hook fallback: 2 reasons in all (`x`):') + line('hook fallback:   - other') +
        line('fast-path status=prefetch') + line('hook post-resolve fast-path: fallback: status=fallback reason=git-miss'),
      { status: 'fallback-after-resolve', reason: 'git-miss', extract: null },
    ],
    [
      line('fast-path status=prefetch') + line('hook fallback: prefetch failed (x)') + line('fast-path status=done'),
      { status: 'done-after-resolve', reason: 'prefetch failed (x)', extract: null },
    ],
    [
      line('in-process resolver: left to npm (it has `a` time=1) time=0.25ms') + fallback,
      { status: 'fallback', reason: 'missing \\"x\\" lockfile', extract: null, resolver: 'left to npm (it has `a` time=1)' },
    ],
    [fallback + line('fast-path status=done'), { status: 'done-after-resolve', reason: 'missing \\"x\\" lockfile', extract: null }],
  ];
  for (const [stderr, expected] of cases) assert.deepEqual(installPath(stderr), expected);
});

test('every project meets npm 10, 11 and latest within three nights', () => {
  const corpus = readCorpus();
  const met = new Map(corpus.map(({ id }) => [id, new Set()]));
  for (const day of [20_000, 20_001, 20_002]) {
    const jobs = planShards({ projects: corpus.length, npm: 'rotate', day });
    for (const { shard, shards, npm_spec: npm } of jobs) {
      for (const { id } of shardOf(corpus, shard, shards)) met.get(id).add(npm);
    }
  }
  for (const [id, npms] of met) assert.deepEqual([...npms].sort(), ['10', '11', 'latest'], id);
});

const CORPUS = ['a', 'b'].map((name) => ({ id: `o/${name}`, repo: `o/${name}`, commit: name.repeat(40), path: '', traits: [] }));

function result(index, status, npm, text = 'exit 0 -> 1') {
  const differences = status === 'different' ? [{ kind: 'exit', text, intermittent: false }] : [];
  const scenario = { scenario: 'ci-warm', status, differences, differenceCount: differences.length };
  const extra = status === 'skipped' ? { reason: 'no result from plain npm: E503' } : { path: { status: 'done', reason: null } };
  return { ...CORPUS[index], versions: { npm, node: 'v24.0.0' }, status, scenarios: [{ ...scenario, ...extra }] };
}

const keys = ({ state }) => state.map(({ id, npm }) => `${id} ${npm}`);

test('a difference stays open until the same project and npm major match again', () => {
  const night = (previous, ...results) => mergeState(previous, results, CORPUS, '2026-01-02');
  const { state } = night([], result(0, 'different', '10.9.0'));
  const cases = [
    ['other npm matches', [result(0, 'identical', '11.0.0')], ['o/a 10.9.0']],
    ['skipped', [result(0, 'skipped', '10.9.1')], ['o/a 10.9.0']],
    ['no results at all', [], ['o/a 10.9.0']],
    ['newer latest', [result(1, 'identical', '13.0.0')], ['o/a 10.9.0']],
    ['same major matches', [result(0, 'identical', '10.9.1')], []],
  ];
  for (const [name, results, expected] of cases) assert.deepEqual(keys(night(state, ...results)), expected, name);

  const old = night([], result(0, 'different', '12.0.0')).state;
  assert.deepEqual(keys(night(old, result(1, 'identical', '13.0.0'))), [], 'major nothing tests any more');
  assert.deepEqual(keys(night(old, result(1, 'identical', '11.0.0'))), ['o/a 12.0.0'], 'latest had no result');
  assert.deepEqual(night([{ ...state[0], commit: 'c'.repeat(40) }]).gone, ['o/a npm 10'], 'project repinned');
});

test('matching lock errors cannot clear a previous repeat difference', async () => {
  const previous = result(0, 'different', '11.21.3');
  previous.scenarios[0].scenario = 'install-repeat';
  const { state } = mergeState([], [previous], CORPUS, '2026-01-01');
  const sandbox = {
    workDir: WORK,
    remove() {},
    lowDisk: () => null,
    installs({ hook }, project, { name }) {
      const stderr = hook ? '[npm-reflink] hook x\n' : '';
      return name === 'install-lock'
        ? [run({ exit: 1, stdout: '', stderr: stderr + 'npm error code ERESOLVE\n' })]
        : [run({ stderr })];
    },
  };
  const scenarios = await compareScenarios(sandbox, CORPUS[0], {});
  const status = projectStatus(scenarios);
  const next = mergeState(state, [{ ...previous, status, scenarios }], CORPUS, '2026-01-02');
  assert.deepEqual(keys(next), ['o/a 11.21.3']);
  assert.equal(scenarios.find((s) => s.scenario === 'install-lock').status, 'identical');
  assert.equal(scenarios.find((s) => s.scenario === 'install-repeat').status, 'skipped');
});

test('an issue body carries its state and cannot be broken by project text', () => {
  const hostile = 'x --> <!-- nightly-parity-state example --> <!-- @someone ``` | \u001b[31m‮\nsecond';
  const results = [result(0, 'different', '10.9.0', hostile)];
  const { state } = mergeState([], results, CORPUS, '2026-01-02');
  const body = renderIssue(state, CORPUS, 'https://run');
  assert.deepEqual(parseState(body), state);
  assert.equal(body.split('```').length % 2, 1, 'every fence is closed');
  assert.ok(body.includes('node scripts/nightly-parity/run.mjs --npm 10.9.0 --project o/a'));
  for (const text of [body, renderSummary(results, [])]) assert.doesNotMatch(text, /[\u001b‮]/);
});

test('an issue that got too long still knows every open difference', () => {
  const corpus = readCorpus();
  const failing = ['10.9.11', '11.21.3', '12.2.3'].flatMap((npm) =>
    corpus.map((project) => ({ ...result(0, 'different', npm, 'y'.repeat(500)), ...project })),
  );
  let state = mergeState([], failing, corpus, '2026-01-02').state;
  const everything = keys({ state });
  assert.equal(everything.length, corpus.length * 3);
  for (let night = 0; night < 2; night += 1) {
    const body = renderIssue(state, corpus, 'https://run');
    assert.ok(body.length <= 65_536, `${body.length} characters`);
    assert.match(body, /\d+ more didn't fit/);
    state = mergeState(parseState(body), [], corpus, '2026-01-03').state;
    assert.deepEqual(keys({ state }), everything);
  }
});

test('the second install sees the first tree and reports the missing command again', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nightly-parity-test-'));
  const sandbox = nightlySandbox({ workDir, bin: 'npm-reflink' });
  t.after(() => sandbox.remove('.'));
  const registry = await new Registry().start();
  t.after(() => registry.stop());
  const fixture = generateCase('missing-bin');
  registry.serve(fixture);
  fs.mkdirSync(sandbox.source);
  fs.writeFileSync(path.join(sandbox.source, 'package.json'), JSON.stringify(fixture.files['package.json']));
  const [first, repeat] = await sandbox.installs({ dir: 'npm' }, { path: '.' }, {
    name: 'install-lock', repeat: 'install-repeat', suffix: 'npm',
    args: ['install', '--ignore-scripts', '--no-audit', '--no-fund', `--registry=${registry.url}`],
    timeoutMs: 30_000,
  });
  assert.equal(first.exit, 0, first.stderr);
  assert.equal(repeat.exit, 0, repeat.stderr);
  assert.match(first.stdout, /added 1 package/);
  assert.match(repeat.stdout, /changed 1 package/);
  assert.match(repeat.tree, /^d node_modules\/\.bin /m);
  assert.doesNotMatch(repeat.tree, /^l node_modules\/\.bin\/tool /m);
});

test('nightly parity preserves npm’s default retry count and reports a persistent registry failure', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nightly-parity-test-'));
  const sandbox = nightlySandbox({ workDir, bin: 'npm-reflink' });
  t.after(() => sandbox.remove('.'));
  for (const hook of [false, true]) {
    const env = sandbox.npmEnv({ dir: 'npm', hook });
    assert.equal(env.npm_config_fetch_retries, undefined);
    assert.equal(env.npm_config_fetch_retry_mintimeout, '1000');
    assert.equal(env.npm_config_fetch_retry_maxtimeout, '2000');
  }

  const registry = createServer((_req, res) => {
    res.writeHead(503).end('unavailable');
  });
  registry.listen(0, '127.0.0.1');
  await once(registry, 'listening');
  t.after(() => registry.close());
  fs.mkdirSync(sandbox.checkout);
  fs.writeFileSync(path.join(sandbox.checkout, 'package.json'), '{"dependencies":{"fixture":"1.0.0"}}');
  const result = await sandbox.npmIn({ dir: 'npm' }, sandbox.checkout, {
    args: ['install', '--ignore-scripts', '--no-audit', '--no-fund',
      `--registry=http://127.0.0.1:${registry.address().port}`],
    timeoutMs: 30_000,
    log: 'registry',
  });
  assert.equal(inconclusive(result, { plain: true }), 'E503', result.stderr);
});

test('deleting a checkout leaves the Package Store files it links to unchanged', async () => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nightly-parity-test-'));
  const sandbox = new Sandbox({ workDir, bin: 'npm-reflink' });
  try {
    const store = path.join(sandbox.workDir, 'store');
    const stored = path.join(store, 'v2', 'packages', 'aa', 'file');
    const locked = path.join(sandbox.checkout, 'locked');
    for (const dir of [path.dirname(stored), locked]) fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(stored, 'x');
    fs.linkSync(stored, path.join(locked, 'file'));
    fs.chmodSync(stored, 0o454);
    fs.chmodSync(locked, 0o555);
    sandbox.recordStore(store);
    await sandbox.remove('project');
    sandbox.checkStore(store);
    assert.equal(fs.existsSync(sandbox.checkout), false);
    assert.equal((fs.statSync(stored).mode & 0o777).toString(8), '454');
    const unpublished = path.join(store, 'v2', 'packages', 'aa', '.tmp-1', 'file');
    fs.mkdirSync(path.dirname(unpublished));
    fs.writeFileSync(unpublished, 'x');
    sandbox.recordStore(store);
    fs.writeFileSync(unpublished, 'longer');
    sandbox.checkStore(store);
    for (const change of [() => fs.chmodSync(stored, 0o654), () => fs.utimesSync(stored, 1, 1)]) {
      sandbox.recordStore(store);
      change();
      assert.throws(() => sandbox.checkStore(store), /the harness changed the stored file/);
    }
  } finally {
    await sandbox.remove('.');
  }
});

test('deletes a store while an Entry Check still adds read-only folders to it', async (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nightly-parity-test-'));
  const sandbox = new Sandbox({ workDir, bin: 'npm-reflink' });
  const version = path.join(sandbox.workDir, 'store', 'v2');
  fs.mkdirSync(path.join(version, 'packages'), { recursive: true });
  fs.writeFileSync(path.join(version, 'check.lock'), '');
  const check = spawn(process.execPath, ['-e', `
    const fs = require('node:fs');
    for (let i = 0; fs.existsSync('check.lock'); i += 1) {
      try {
        fs.mkdirSync('packages/' + i);
        fs.writeFileSync('packages/' + i + '/file', 'x');
        fs.chmodSync('packages/' + i, 0o555);
      } catch {}
      if (i === 20) console.log('busy');
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1);
    }
  `], { cwd: version, stdio: ['ignore', 'pipe', 'inherit'] });
  t.after(() => check.kill());
  const ended = once(check, 'exit');
  await once(check.stdout, 'data');
  await sandbox.remove('store');
  assert.equal(fs.existsSync(path.join(sandbox.workDir, 'store')), false);
  await ended;
  await sandbox.remove('.');
});

test('opens one issue, updates it, and closes it when nothing is left', async () => {
  const issues = [{ number: 1, body: '<!-- nightly-parity-state [] -->', user: { login: 'someone' } }];
  const calls = [];
  const api = async (method, route, body) => {
    calls.push(`${method} ${route.split('?')[0]}`);
    if (method === 'GET') return issues.filter((issue) => issue.state !== 'closed');
    if (route === '/issues') issues.push({ number: 2, user: { login: 'github-actions[bot]' }, ...body });
    else if (method === 'PATCH') Object.assign(issues[1], body);
    return issues[1];
  };
  const night = (...results) => updateIssue(results, CORPUS, 'https://run', '2026-01-02', api);
  assert.equal(await night(result(0, 'identical', '10.9.0')), 'no differences and no open issue');
  assert.equal(await night(result(0, 'different', '10.9.0')), 'opened #2');
  assert.equal(await night(result(0, 'different', '10.9.0')), 'updated #2: 0 new, 0 gone');
  assert.equal(await night(result(1, 'different', '11.0.0')), 'updated #2: 1 new, 0 gone');
  assert.equal(await night(result(0, 'identical', '10.9.0'), result(1, 'identical', '11.0.0')), 'closed #2');
  assert.equal(calls.filter((call) => call === 'POST /issues').length, 1);
  assert.equal(calls.filter((call) => call === 'POST /issues/2/comments').length, 2);
});

test('a summary never counts a project without a result as passed', () => {
  const summary = renderSummary([result(0, 'skipped', '10.9.0')], [CORPUS[1]]);
  assert.match(summary, /\*\*0 identical, 0 different, 1 skipped\*\*, 1 without a result/);
  assert.match(summary, /o\/a.*no result from plain npm: E503/);
  assert.match(summary, /o\/b.*the job wrote no result/);
});
