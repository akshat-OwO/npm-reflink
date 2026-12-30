// Only these complete projects may run scripts. A seed or flag in a replay file grants nothing.
import fs from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { generateCase } from './generate.mjs';
import { Sandbox } from '../nightly-parity/sandbox.mjs';

const version = '1.0.0';
const record = '"$PARITY_NODE" "$PARITY_RECORDER" "two words"';
const pass = record + ' 0';
const fail = record + ' 17';
// Both failures record themselves before either exits, so that both sides really have two.
const failTogether = (code) => `${record} ${code} 2`;
const phases = { preinstall: pass, install: pass, postinstall: pass };

/** The seed of the known case in known-cases.mjs whose two required scripts fail at once. */
export const SEVERAL_FAILURES = 'known-several-failed-install-scripts';

export function lifecycleCase(seed) {
  if (seed === 'scripts-shadowed-bundle') {
    const project = generateCase('shadowed-bundle');
    project.seed = seed;
    project.files['package.json'].allowScripts = { leaf: true };
    project.packages.leaf['2.0.0'].scripts = { install: fail };
    project.steps[2].npmScripts = true;
    for (const step of project.steps) step.run = ['install', '--no-audit', '--no-rebuild-bundle'];
    return project;
  }
  const root = { name: 'project', version, private: true };
  const files = { 'package.json': root };
  const packages = {};
  const run = ['ci', '--no-audit', '--no-fund'];
  if (seed === 'scripts-linked-repeat' || seed === 'scripts-blocked-repeat') {
    const linked = seed === 'scripts-linked-repeat';
    root.dependencies = { first: version, second: version };
    if (linked) root.scripts = { ...phases, prepare: pass };
    const dependency = linked ? {} : { scripts: { install: fail } };
    packages.first = { [version]: dependency };
    packages.second = { [version]: linked ? {} : { scripts: { postinstall: pass } } };
    if (!linked) {
      root.dependencies['gyp-install'] = version;
      root.dependencies['gyp-postinstall'] = version;
      packages['gyp-install'] = { [version]: { $bindingGyp: true, scripts: { install: fail } } };
      packages['gyp-postinstall'] = { [version]: { $bindingGyp: true, scripts: { postinstall: pass } } };
    }
    const step = () => ({ edits: [], run: ['install', '--no-audit', '--no-fund'] });
    return {
      seed, npm: linked ? [10, 11, 12] : [12], npmrc: linked ? { 'install-strategy': 'linked' } : {},
      packages, files, steps: linked ? [{ edits: [], run }, step(), { ...step(), npmScripts: true }] : [step(), step()],
    };
  }
  if (seed === 'scripts-foreground') {
    root.scripts = { ...phases, prepare: pass };
    root.workspaces = ['packages/*'];
    files['packages/ws/package.json'] = { name: 'ws', version, scripts: { prepare: pass } };
    root.dependencies = { builder: version };
    root.optionalDependencies = { optional: version };
    root.allowScripts = { builder: true, optional: true };
    packages.builder = { [version]: { scripts: { ...phases } } };
    packages.optional = { [version]: { scripts: { install: fail } } };
    run.push('--foreground-scripts');
  } else if (seed === 'scripts-required') {
    root.dependencies = { required: version };
    root.allowScripts = { required: true };
    packages.required = { [version]: { scripts: { install: fail } } };
  } else if (seed === SEVERAL_FAILURES) {
    root.dependencies = { first: version, second: version };
    root.allowScripts = { first: true, second: true };
    packages.first = { [version]: { scripts: { install: failTogether(17) } } };
    packages.second = { [version]: { scripts: { install: failTogether(18) } } };
  } else {
    return null;
  }
  return { seed, npmrc: {}, packages, files, steps: [{ edits: [], run }] };
}

export function isLifecycleCase(testCase) {
  // A known case also says which rule it is for, and which npm and how many CPUs it needs.
  const { known, npm, cpus, publicTarballs, ...project } = testCase;
  const extra = testCase.seed === SEVERAL_FAILURES ? project : testCase;
  return isDeepStrictEqual(extra, lifecycleCase(testCase.seed));
}

// Never evaluate a package-provided command unless it is the exact generated invocation in
// the expected package directory. The lockfile install still uses the nightly sandbox.
const shell = `#!/bin/sh
[ "$#" = 2 ] && [ "$1" = -c ] || exit 125
case "$(pwd -P)" in
  "$PARITY_ROOT"|"$PARITY_ROOT/packages/ws"|"$PARITY_ROOT/node_modules/builder")
    [ "$2" = '${pass}' ] || exit 125 ;;
  "$PARITY_ROOT/node_modules/optional"|"$PARITY_ROOT/node_modules/required"|"$PARITY_ROOT/node_modules/outer/node_modules/leaf")
    [ "$2" = '${fail}' ] || exit 125 ;;
  "$PARITY_ROOT/node_modules/first")
    [ "$2" = '${failTogether(17)}' ] || exit 125 ;;
  "$PARITY_ROOT/node_modules/second")
    [ "$2" = '${failTogether(18)}' ] || exit 125 ;;
  *) exit 125 ;;
esac
exec /bin/sh "$@"
`;

const recorder = `const fs = require('node:fs');
const { npm_package_name, npm_lifecycle_event } = process.env;
const event = npm_package_name + ':' + npm_lifecycle_event;
const observation = { event, cwd: process.cwd(), args: process.argv.slice(2), env: process.env };
const trace = __dirname + '/trace';
fs.appendFileSync(trace, JSON.stringify(observation) + '\\n');
const together = Number(process.argv[4] || 0);
const deadline = Date.now() + 10000;
while (fs.readFileSync(trace, 'utf8').split('\\n').length <= together && Date.now() < deadline) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);
}
console.log(event);
process.exitCode = Number(process.argv[3]);
`;

export class GeneratedSandbox extends Sandbox {
  npmEnv(side) {
    const env = super.npmEnv(side);
    if (!side.lifecycle) return env;
    const scriptShell = path.join(this.workDir, 'script-shell');
    const script = path.join(this.workDir, 'record.cjs');
    fs.writeFileSync(scriptShell, shell, { mode: 0o755 });
    fs.writeFileSync(script, recorder);
    return {
      ...env,
      ...(side.npmScripts ? { NPM_REFLINK_NATIVE_SCRIPTS: '0' } : {}),
      PARITY_NODE: process.execPath,
      PARITY_ROOT: this.checkout,
      PARITY_RECORDER: script,
      npm_config_ignore_scripts: 'false',
      npm_config_script_shell: scriptShell,
    };
  }

  async npmIn(side, cwd, options) {
    if (!side.lifecycle) return super.npmIn(side, cwd, options);
    const trace = path.join(this.workDir, 'trace');
    fs.writeFileSync(trace, '');
    const run = await super.npmIn(side, cwd, options);
    const normalize = (text) => text
      .replaceAll(this.path, '<PATH>')
      .replaceAll(path.join(this.workDir, side.dir, 'cache'), '<cache>')
      .replaceAll(this.workDir, '<work>');
    run.trace = fs.readFileSync(trace, 'utf8').split('\n').filter(Boolean).map((line) => {
      const observation = JSON.parse(line);
      observation.cwd = normalize(observation.cwd);
      for (const key of Object.keys(observation.env)) observation.env[key] = normalize(observation.env[key]);
      return observation;
    });
    if (side.hook) {
      // Scripts inherit the hook inputs and its recursion guard. Check their exact values.
      const env = super.npmEnv(side);
      run.hookEnv = { NPM_REFLINK_ACTIVE_DIRS: normalize(this.checkout) };
      for (const key of ['NODE_OPTIONS', 'NPM_REFLINK_DIR', 'NPM_REFLINK_UNTESTED_NPM', 'NPM_REFLINK_DEBUG']) {
        if (env[key] !== undefined) run.hookEnv[key] = normalize(env[key]);
      }
    }
    return run;
  }
}

// A disabled script on both sides must never make a project pass. npm versions disagree
// about when root preinstall runs, so only npm supplies the reference order.
export function checkLifecycle(seed, plain, other, { requireNative = false, requireNpm = false } = {}) {
  const several = seed === SEVERAL_FAILURES;
  const required = several || seed === 'scripts-required';
  const failures = several ? ['first:install', 'second:install'] : ['required:install'];
  const replacement = seed === 'scripts-shadowed-bundle';
  const linked = seed === 'scripts-linked-repeat';
  const blocked = seed === 'scripts-blocked-repeat';
  const expected = replacement ? ['leaf:install'] : required ? failures : [
    'builder:preinstall', 'builder:install', 'builder:postinstall', 'optional:install',
    'ws:prepare', 'project:preinstall', 'project:install', 'project:postinstall', 'project:prepare',
  ];
  const events = plain.trace.map(({ event }) => event);
  const foreground = plain.stdout.split('\n').includes('builder:install');
  const keptOptional = replacement ? /^d node_modules\/outer\/node_modules\/leaf /m.test(plain.tree)
    : /^d node_modules\/optional /m.test(plain.tree);
  const exits = several ? [17, 18] : [required ? 17 : 0];
  let complete = isDeepStrictEqual([...events].sort(), expected.sort());
  if (linked) {
    complete = [...Object.keys(phases), 'prepare'].every((event) => events.includes(`project:${event}`));
  }
  if (blocked) {
    complete = events.length === 0 && ['first', 'second', 'gyp-install', 'gyp-postinstall'].every((name) =>
      plain.stderr.split('\n').some((line) => line.includes('install-scripts') && line.includes(`${name}@${version}`)));
  }
  if (!exits.includes(plain.exit) || !complete
      || (!required && !linked && !blocked && ((!replacement && !foreground) || keptOptional))) {
    throw new Error(`${seed}: incomplete plain npm lifecycle, exit ${plain.exit}, events ${events.join(', ')}\n${plain.stderr}`);
  }
  if (requireNpm && !other.stderr?.includes('scripts: npm runs them (')) {
    return { kind: 'lifecycle', text: `${seed}: expected npm-backed script runner` };
  }
  if (requireNative && !blocked && process.platform !== 'win32') {
    const stderr = other.stderr ?? '';
    const ranNatively = stderr.includes('scripts run natively');
    const fellBack = stderr.includes('npm load:') || stderr.includes('scripts: npm runs them');
    if (!ranNatively || fellBack) {
      return {
        kind: 'lifecycle',
        text: `${seed}: expected native script runner, fell back to npm`,
      };
    }
  }
  // Scripts that run at once record themselves in any order.
  const inOrder = ({ trace }) => (several ? trace.toSorted((a, b) => (a.event < b.event ? -1 : 1)) : trace);
  const [before, after] = [plain, other].map(inOrder);
  for (let i = 0; i < Math.max(before.length, after.length); i += 1) {
    const a = before[i];
    const b = after[i];
    if (a?.event !== b?.event) {
      return { kind: 'lifecycle', text: `event ${i + 1}: ${a?.event ?? 'missing'} -> ${b?.event ?? 'missing'}` };
    }
    const fields = ['cwd', 'args'].filter((key) => !isDeepStrictEqual(a[key], b[key]));
    const env = { ...a.env, ...other.hookEnv };
    for (const key of new Set([...Object.keys(env), ...Object.keys(b.env)])) {
      if (env[key] !== b.env[key]) fields.push(key);
    }
    if (fields.length) return { kind: 'lifecycle', text: `${a.event} differs in ${fields.join(', ')}` };
    const expectedKeys = Object.keys(a.env);
    const actualKeys = Object.keys(b.env).filter((key) => !Object.hasOwn(other.hookEnv ?? {}, key));
    const at = expectedKeys.findIndex((key, index) => key !== actualKeys[index]);
    if (at !== -1) {
      return {
        kind: 'lifecycle',
        text: `${a.event} environment order at key ${at + 1}: ${expectedKeys[at]} -> ${actualKeys[at]}`,
      };
    }
  }
}
