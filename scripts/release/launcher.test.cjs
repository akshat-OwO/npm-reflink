'use strict';

// Tests for the npm launcher (npm/npm-reflink/bin/npm-reflink.js).
// Run: node --test scripts/release/launcher.test.cjs

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const LAUNCHER = path.join(__dirname, '..', '..', 'npm', 'npm-reflink', 'bin', 'npm-reflink.js');
const PACKAGE_JSON = path.join(__dirname, '..', '..', 'npm', 'npm-reflink', 'package.json');
const { TARGETS, rustTarget } = require(LAUNCHER);

test('maps every supported platform to its Rust target', () => {
  assert.equal(rustTarget('darwin', 'arm64', false), 'aarch64-apple-darwin');
  assert.equal(rustTarget('darwin', 'x64', false), 'x86_64-apple-darwin');
  assert.equal(rustTarget('linux', 'arm64', true), 'aarch64-unknown-linux-gnu');
  assert.equal(rustTarget('linux', 'x64', true), 'x86_64-unknown-linux-gnu');
  assert.equal(rustTarget('linux', 'arm64', false), 'aarch64-unknown-linux-musl');
  assert.equal(rustTarget('linux', 'x64', false), 'x86_64-unknown-linux-musl');
});

test('ships no Windows or other targets', () => {
  assert.equal(rustTarget('win32', 'x64', false), undefined);
  assert.equal(rustTarget('linux', 'ia32', true), undefined);
  assert.equal(rustTarget('freebsd', 'x64', false), undefined);
  assert.equal(Object.keys(TARGETS).length, 6);
});

test('package.json os and cpu cover exactly the launcher targets', () => {
  const pkg = JSON.parse(fs.readFileSync(PACKAGE_JSON, 'utf8'));
  const platforms = new Set(Object.keys(TARGETS).map((k) => k.split('-')[0]));
  const arches = new Set(Object.keys(TARGETS).map((k) => k.split('-')[1]));
  assert.deepEqual([...pkg.os].sort(), [...platforms].sort());
  assert.deepEqual([...pkg.cpu].sort(), [...arches].sort());
  assert.equal(pkg.version, '0.0.0', 'main carries the placeholder version');
  assert.equal(pkg.bin['npm-reflink'], 'bin/npm-reflink.js');
});

/** Copies the launcher into a fake package whose vendored binary is a shell script. */
function fakePackage(script) {
  const target = rustTarget(process.platform, process.arch, process.platform !== 'linux' || isGlibc());
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-launcher-'));
  fs.mkdirSync(path.join(root, 'bin'));
  fs.copyFileSync(LAUNCHER, path.join(root, 'bin', 'npm-reflink.js'));
  if (target) {
    fs.mkdirSync(path.join(root, 'vendor', target), { recursive: true });
    fs.writeFileSync(path.join(root, 'vendor', target, 'npm-reflink'), script, { mode: 0o755 });
  }
  return { root, target, launcher: path.join(root, 'bin', 'npm-reflink.js') };
}

function isGlibc() {
  return Boolean(process.report.getReport().header.glibcVersionRuntime);
}

test('forwards arguments, stdio, and the exit code', (t) => {
  const pkg = fakePackage('#!/bin/sh\necho "args:$*"\necho "err" >&2\nexit 7\n');
  t.after(() => fs.rmSync(pkg.root, { recursive: true, force: true }));
  if (!pkg.target) {
    t.skip(`no target for ${process.platform}-${process.arch}`);
    return;
  }
  const res = spawnSync(process.execPath, [pkg.launcher, 'doctor', '--flag', 'a b'], {
    encoding: 'utf8',
  });
  assert.equal(res.status, 7);
  assert.equal(res.stdout, 'args:doctor --flag a b\n');
  assert.equal(res.stderr, 'err\n');
});

test('dies from the signal that killed the binary', (t) => {
  const pkg = fakePackage('#!/bin/sh\nkill -TERM $$\n');
  t.after(() => fs.rmSync(pkg.root, { recursive: true, force: true }));
  if (!pkg.target) {
    t.skip(`no target for ${process.platform}-${process.arch}`);
    return;
  }
  const res = spawnSync(process.execPath, [pkg.launcher], { encoding: 'utf8' });
  assert.equal(res.signal, 'SIGTERM');
});

test('reports a missing binary and exits 1', (t) => {
  const pkg = fakePackage('');
  t.after(() => fs.rmSync(pkg.root, { recursive: true, force: true }));
  if (!pkg.target) {
    t.skip(`no target for ${process.platform}-${process.arch}`);
    return;
  }
  fs.rmSync(path.join(pkg.root, 'vendor'), { recursive: true });
  const res = spawnSync(process.execPath, [pkg.launcher, '--version'], { encoding: 'utf8' });
  assert.equal(res.status, 1);
  assert.match(res.stderr, /npm-reflink: could not run .*vendor/);
});
