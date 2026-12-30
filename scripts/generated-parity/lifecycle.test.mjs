import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { Sandbox } from '../nightly-parity/sandbox.mjs';
import { checkLifecycle, GeneratedSandbox, isLifecycleCase, lifecycleCase } from './lifecycle.mjs';

test('only an intact generated project can enable its scripts', () => {
  const original = lifecycleCase('scripts-foreground');
  assert.ok(isLifecycleCase(JSON.parse(JSON.stringify(original))));
  for (const [label, change] of [
    ['root', (c) => { c.files['package.json'].scripts.prepare = 'exit 1'; }],
    ['dependency', (c) => { c.packages.builder['1.0.0'].scripts.install = 'exit 1'; }],
    ['extra package', (c) => { c.packages.another = { '1.0.0': {} }; }],
    ['shell override', (c) => { c.steps[0].run.push('--script-shell=sh'); }],
    ['edits', (c) => { c.steps[0].edits.push({ remove: 'package.json' }); }],
  ]) {
    const changed = structuredClone(original);
    change(changed);
    assert.equal(isLifecycleCase(changed), false, label);
  }
});

test('the generated shell refuses other commands and packages, and nightly never selects it', (t) => {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'generated-scripts-'));
  t.after(() => fs.rmSync(workDir, { recursive: true, force: true }));
  const options = { workDir, bin: process.execPath };
  const side = { dir: 'npm', lifecycle: true };
  const nightly = new Sandbox(options);
  const generated = new GeneratedSandbox(options);
  for (const [sandbox, lifecycle] of [[nightly, true], [generated, false]]) {
    const env = sandbox.npmEnv({ ...side, lifecycle });
    assert.equal(env.npm_config_ignore_scripts, 'true');
    assert.equal(env.npm_config_script_shell, sandbox.noShell);
  }
  const env = generated.npmEnv(side);
  const run = (cwd, command) => spawnSync(env.npm_config_script_shell, ['-c', command], { cwd, env }).status;
  const other = path.join(generated.checkout, 'node_modules', 'other');
  fs.mkdirSync(other, { recursive: true });
  const command = lifecycleCase('scripts-foreground').files['package.json'].scripts.install;
  assert.equal(run(generated.checkout, command), 0);
  assert.equal(run(generated.checkout, command + '; exit 0'), 125);
  assert.equal(run(other, command), 125);
});

test('lifecycle checks reject empty controls and identify changes inside a script', () => {
  const seed = 'scripts-required';
  const env = { PATH: 'bin', npm_config_cache: 'cache', npm_config_prefix: 'prefix' };
  const trace = [{ event: 'required:install', cwd: 'required', args: ['two words', '17'], env }];
  const plain = { exit: 17, stdout: '', trace };
  assert.throws(() => checkLifecycle(seed, { ...plain, trace: [] }, plain), /incomplete plain npm lifecycle/);
  assert.equal(checkLifecycle(seed, plain, structuredClone(plain)), undefined);
  const hooked = structuredClone(plain);
  hooked.hookEnv = { NPM_REFLINK_ACTIVE_DIRS: 'project' };
  assert.match(checkLifecycle(seed, plain, hooked).text, /NPM_REFLINK_ACTIVE_DIRS/);
  hooked.trace[0].env = { ...hooked.hookEnv, ...env };
  assert.equal(checkLifecycle(seed, plain, hooked), undefined);
  for (const [field, changed] of [
    ['cwd', { cwd: 'elsewhere' }],
    ['args', { args: ['two', 'words', '17'] }],
    ['PATH', { env: {} }],
    ['environment order', { env: { PATH: 'bin', npm_config_prefix: 'prefix', npm_config_cache: 'cache' } }],
    ['event 1', { event: 'required:postinstall' }],
  ]) {
    const diff = checkLifecycle(seed, plain, { trace: [{ ...trace[0], ...changed }] });
    assert.ok(diff?.text.includes(field), field);
  }
  const npmRunner = { ...hooked, stderr: 'scripts: npm runs them (NPM_REFLINK_NATIVE_SCRIPTS=0)' };
  assert.equal(checkLifecycle(seed, plain, npmRunner, { requireNpm: true }), undefined);
  assert.match(checkLifecycle(seed, plain, hooked, { requireNpm: true }).text, /expected npm-backed/);
  assert.match(checkLifecycle(seed, plain, { ...npmRunner, trace: [] }, { requireNpm: true }).text, /missing/);
  if (process.platform !== 'win32') {
    const native = { ...hooked, stderr: '[npm-reflink] hook npm load skipped: 1 of 1 scripts run natively\n' };
    assert.equal(checkLifecycle(seed, plain, native, { requireNative: true }), undefined);
    for (const [label, stderr] of [
      ['no debug line', ''],
      ['runner fallback', '[npm-reflink] hook npm load: 1 of 1 scripts still run (run-scripts exited with 1)\n'],
      ['policy fallback', '[npm-reflink] hook scripts: npm runs them (NPM_REFLINK_NATIVE_SCRIPTS=0)\n'],
      ['both lines', 'scripts run natively\nnpm load: 1 of 1 scripts still run\n'],
    ]) {
      const diff = checkLifecycle(seed, plain, { ...hooked, stderr }, { requireNative: true });
      assert.match(diff?.text ?? '', /expected native script runner/, label);
    }
  }
});

test('repeat installs compare duplicate root events and require all blocked warnings', () => {
  for (const seed of ['scripts-linked-repeat', 'scripts-blocked-repeat']) {
    const project = lifecycleCase(seed);
    assert.ok(isLifecycleCase(project));
    project.steps.at(-1).run.push('--script-shell=sh');
    assert.equal(isLifecycleCase(project), false);
  }
  const trace = ['preinstall', 'install', 'postinstall', 'postinstall', 'prepare']
    .map((phase) => ({ event: `project:${phase}`, env: {} }));
  const plain = { exit: 0, trace, stdout: '', stderr: '' };
  const fewer = { ...plain, trace: trace.filter((_, i) => i !== 3) };
  assert.match(checkLifecycle('scripts-linked-repeat', plain, fewer).text, /event 4/);
  const blocked = { ...plain, trace: [], stderr: 'install-scripts first@1.0.0' };
  assert.throws(() => checkLifecycle('scripts-blocked-repeat', blocked, blocked), /incomplete plain npm/);
  blocked.stderr += '\ninstall-scripts second@1.0.0';
  assert.throws(() => checkLifecycle('scripts-blocked-repeat', blocked, blocked), /incomplete plain npm/);
  blocked.stderr += '\ninstall-scripts gyp-install@1.0.0\ninstall-scripts gyp-postinstall@1.0.0';
  assert.equal(checkLifecycle('scripts-blocked-repeat', blocked, blocked), undefined);
  assert.equal(checkLifecycle('scripts-blocked-repeat', blocked, plain).kind, 'lifecycle');
});
