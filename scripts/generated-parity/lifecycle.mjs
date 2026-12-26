// Only these complete projects may run scripts. A seed or flag in a replay file grants nothing.
import fs from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { Sandbox } from '../nightly-parity/sandbox.mjs';

const version = '1.0.0';
const record = '"$PARITY_NODE" "$PARITY_RECORDER" "two words"';
const pass = record + ' 0';
const fail = record + ' 17';
const phases = { preinstall: pass, install: pass, postinstall: pass };

export function lifecycleCase(seed) {
  const root = { name: 'project', version, private: true };
  const files = { 'package.json': root };
  const packages = {};
  const run = ['ci', '--no-audit', '--no-fund'];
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
  } else {
    return null;
  }
  return { seed, npmrc: {}, packages, files, steps: [{ edits: [], run }] };
}

export function isLifecycleCase(testCase) {
  return isDeepStrictEqual(testCase, lifecycleCase(testCase.seed));
}

// Never evaluate a package-provided command unless it is the exact generated invocation in
// the expected package directory. The lockfile install still uses the nightly sandbox.
const shell = `#!/bin/sh
[ "$#" = 2 ] && [ "$1" = -c ] || exit 125
case "$(pwd -P)" in
  "$PARITY_ROOT"|"$PARITY_ROOT/packages/ws"|"$PARITY_ROOT/node_modules/builder")
    [ "$2" = '${pass}' ] || exit 125 ;;
  "$PARITY_ROOT/node_modules/optional"|"$PARITY_ROOT/node_modules/required")
    [ "$2" = '${fail}' ] || exit 125 ;;
  *) exit 125 ;;
esac
exec /bin/sh "$@"
`;

const recorder = `const fs = require('node:fs');
const { npm_package_name, npm_lifecycle_event } = process.env;
const event = npm_package_name + ':' + npm_lifecycle_event;
const observation = { event, cwd: process.cwd(), args: process.argv.slice(2), env: process.env };
fs.appendFileSync(__dirname + '/trace', JSON.stringify(observation) + '\\n');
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
export function checkLifecycle(seed, plain, other, { requireNative = false } = {}) {
  const required = seed === 'scripts-required';
  const expected = required ? ['required:install'] : [
    'builder:preinstall', 'builder:install', 'builder:postinstall', 'optional:install',
    'ws:prepare', 'project:preinstall', 'project:install', 'project:postinstall', 'project:prepare',
  ];
  const events = plain.trace.map(({ event }) => event);
  const foreground = plain.stdout.split('\n').includes('builder:install');
  const keptOptional = /^d node_modules\/optional /m.test(plain.tree);
  if (plain.exit !== (required ? 17 : 0) || !isDeepStrictEqual([...events].sort(), expected.sort())
      || (!required && (!foreground || keptOptional))) {
    throw new Error(`${seed}: incomplete plain npm lifecycle, exit ${plain.exit}, events ${events.join(', ')}\n${plain.stderr}`);
  }
  if (requireNative && process.platform !== 'win32') {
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
  for (let i = 0; i < Math.max(plain.trace.length, other.trace.length); i += 1) {
    const a = plain.trace[i];
    const b = other.trace[i];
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
