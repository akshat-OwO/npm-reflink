#!/usr/bin/env node
// The `git-deps` suite of scripts/bench.sh: lockfile installs of a project with Git dependencies,
// comparing plain `npm ci` with `npm ci` under two npm-reflink builds (a baseline, such as `main`,
// and the build under test), interleaved round by round.
//
//   node scripts/bench-git-deps.mjs --work-dir <dir> --bin <npm-reflink> --baseline-bin <npm-reflink>
//     [--rounds 8] [--scenario all|cold|registry-bump|git-bump] [--rtt-ms 50]
//     [--bandwidth-mbit 200] [--port 48731] [--bump-count 20] [--out benchmarks]
//
// The project: the registry packages of scripts/bench-fixtures/git-deps (a pinned lockfile of
// about 1,300 packages), plus five Git dependencies served from local repositories:
// - `hosted-build` and `hosted-plain`, `github:` shorthands. pacote downloads the host's tarball
//   for a hosted repository; a stub (`--require`d into every npm, like the tests' codeload stub)
//   serves `git archive` tarballs of the local repositories in its place, after a delay of two
//   round trips;
// - `tsc-lib`, `plain-a` and `plain-b`, `git+file:` repositories, which pacote clones.
// `hosted-build` and `tsc-lib` have a real `prepare`: pacote installs their dev dependencies
// (esbuild, TypeScript) and builds them. `plain-a` depends on `react`, which the tree already has.
//
// Registry requests go to scripts/bench-registry.mjs: one pass records every response (plain
// npm and both builds, cold, plus the runs that print each build's Fast-Path decision), then the
// timed runs replay them over the emulated link. A request the mirror never recorded fails the
// suite.
//
// Scenarios, each with its own npm cache and Package Store per tool:
// - cold: empty npm cache, empty Package Store, no Git Memo;
// - registry-bump: everything installed once, then `--bump-count` registry packages removed from
//   the Package Store and the npm cache before each run, as after a lockfile change that bumps
//   them;
// - git-bump: everything installed once; each run's lockfile moves `tsc-lib` to a commit no
//   earlier run has seen.
// Each round runs every scenario once per tool, the tools in random order. Results go to
// `<out>/benchmark_<date>_git-deps.{json,md}`. The suite passes when, in every scenario, the build
// under test has a lower median than the baseline or the two ranges overlap.

import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..');
const FIXTURE_DIR = path.join(SCRIPT_DIR, 'bench-fixtures', 'git-deps');
const UPSTREAM = 'https://registry.npmjs.org/';
const TOOLS = ['npm-ci', 'npm-reflink-baseline', 'npm-reflink'];
const SCENARIOS = ['cold', 'registry-bump', 'git-bump'];
const WORK_DIR_MARKER = '.npm-reflink-bench-git-deps';

function parseArgs(argv) {
  const opts = {
    workDir: '',
    bin: '',
    baselineBin: '',
    rounds: 8,
    scenario: 'all',
    rttMs: 50,
    bandwidthMbit: 200,
    port: 48731,
    bumpCount: 20,
    out: path.join(REPO_ROOT, 'benchmarks'),
  };
  for (let i = 0; i < argv.length; i += 2) {
    const [flag, value] = [argv[i], argv[i + 1]];
    switch (flag) {
      case '--work-dir': opts.workDir = path.resolve(value); break;
      case '--bin': opts.bin = path.resolve(value); break;
      case '--baseline-bin': opts.baselineBin = path.resolve(value); break;
      case '--rounds': opts.rounds = Number(value); break;
      case '--scenario': opts.scenario = value; break;
      case '--rtt-ms': opts.rttMs = Number(value); break;
      case '--bandwidth-mbit': opts.bandwidthMbit = Number(value); break;
      case '--port': opts.port = Number(value); break;
      case '--bump-count': opts.bumpCount = Number(value); break;
      case '--out': opts.out = path.resolve(value); break;
      default: throw new Error(`unknown option ${flag}`);
    }
  }
  if (!opts.workDir || !opts.bin || !opts.baselineBin) {
    throw new Error('--work-dir, --bin and --baseline-bin are required');
  }
  for (const bin of [opts.bin, opts.baselineBin]) {
    if (!fs.existsSync(bin)) {
      throw new Error(`no npm-reflink binary at ${bin}`);
    }
  }
  if (opts.scenario !== 'all' && !SCENARIOS.includes(opts.scenario)) {
    throw new Error(`--scenario must be all or one of ${SCENARIOS.join(', ')}`);
  }
  for (const key of ['rounds', 'rttMs', 'bandwidthMbit', 'port', 'bumpCount']) {
    if (!Number.isInteger(opts[key]) || opts[key] < 0) {
      throw new Error(`--${key} takes a whole number`);
    }
  }
  return opts;
}

// Deletes a tree whose directories may be read-only (Store Entries). An Entry Check that outlived
// npm may add a file meanwhile. It ends once it sees the store go, so try again.
function removeTree(target) {
  const writable = (p) => {
    const st = fs.lstatSync(p);
    if (!st.isDirectory()) {
      return;
    }
    fs.chmodSync(p, (st.mode & 0o7777) | 0o700);
    for (const name of fs.readdirSync(p)) {
      writable(path.join(p, name));
    }
  };
  for (let attempt = 1; fs.existsSync(target); attempt += 1) {
    try {
      if (attempt > 1) {
        writable(target);
      }
      fs.rmSync(target, { recursive: true, force: true });
    } catch (error) {
      if (attempt === 10) {
        throw error;
      }
      if (attempt > 1) {
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
      }
    }
  }
}

function run(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, ...options });
  if (res.error) {
    throw res.error;
  }
  return res;
}

function check(res, what) {
  if (res.status !== 0) {
    throw new Error(`${what} failed (status ${res.status}):\n${(res.stderr || '').slice(-4000)}`);
  }
  return res;
}

// `git` with a fixed identity and clock, so the same content gives the same commits.
let gitClock = Date.parse('2026-01-01T00:00:00Z') / 1000;
function git(cwd, args) {
  gitClock += 1;
  const date = `${gitClock} +0000`;
  const res = run('git', ['-c', 'init.defaultBranch=main', '-c', 'core.autocrlf=false', ...args], {
    cwd,
    env: {
      ...process.env,
      GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_AUTHOR_NAME: 'bench',
      GIT_AUTHOR_EMAIL: 'bench@example.com',
      GIT_COMMITTER_NAME: 'bench',
      GIT_COMMITTER_EMAIL: 'bench@example.com',
      GIT_AUTHOR_DATE: date,
      GIT_COMMITTER_DATE: date,
    },
  });
  return check(res, `git ${args.join(' ')}`).stdout.trim();
}

function writeFiles(dir, files) {
  for (const [rel, content] of Object.entries(files)) {
    const file = path.join(dir, rel);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, content);
  }
}

const TSC_SOURCE = (n) =>
  `export interface Point { x: number; y: number }\n` +
  `export const revision = ${n};\n` +
  `export function distance(a: Point, b: Point): number {\n` +
  `  return Math.hypot(a.x - b.x, a.y - b.y);\n}\n`;

// The five Git dependencies. `bump` gets a new commit for every git-bump run.
const GIT_DEPS = [
  {
    name: 'hosted-build',
    hosted: true,
    files: {
      'package.json': `${JSON.stringify(
        {
          name: 'hosted-build',
          version: '1.0.0',
          main: 'dist/index.js',
          files: ['dist'],
          scripts: { prepare: 'node build.mjs' },
          devDependencies: { esbuild: '0.24.2' },
        },
        null,
        2,
      )}\n`,
      'build.mjs':
        "import { build } from 'esbuild';\n" +
        "await build({ entryPoints: ['src/index.js'], bundle: true, platform: 'node', outfile: 'dist/index.js' });\n",
      'src/index.js': "import { helper } from './helper.js';\nexport const value = helper(21);\n",
      'src/helper.js': 'export const helper = (n) => n * 2;\n',
      '.gitignore': 'dist\nnode_modules\n',
    },
  },
  {
    name: 'hosted-plain',
    hosted: true,
    files: {
      'package.json': `${JSON.stringify({ name: 'hosted-plain', version: '1.0.0', main: 'index.js' }, null, 2)}\n`,
      'index.js': "module.exports = 'hosted-plain';\n",
    },
  },
  {
    name: 'tsc-lib',
    hosted: false,
    bump: true,
    files: {
      'package.json': `${JSON.stringify(
        {
          name: 'tsc-lib',
          version: '1.0.0',
          main: 'dist/index.js',
          types: 'dist/index.d.ts',
          files: ['dist'],
          scripts: { prepare: 'tsc -p .' },
          devDependencies: { typescript: '5.7.3' },
        },
        null,
        2,
      )}\n`,
      'tsconfig.json': `${JSON.stringify(
        {
          compilerOptions: {
            target: 'ES2020',
            module: 'commonjs',
            declaration: true,
            outDir: 'dist',
            strict: true,
          },
          include: ['src'],
        },
        null,
        2,
      )}\n`,
      'src/index.ts': TSC_SOURCE(0),
      '.gitignore': 'dist\nnode_modules\n',
    },
  },
  {
    name: 'plain-a',
    hosted: false,
    files: {
      'package.json': `${JSON.stringify(
        { name: 'plain-a', version: '1.0.0', main: 'index.js', dependencies: { react: '^18.0.0' } },
        null,
        2,
      )}\n`,
      'index.js': "module.exports = require('react').version;\n",
    },
  },
  {
    name: 'plain-b',
    hosted: false,
    files: {
      'package.json': `${JSON.stringify({ name: 'plain-b', version: '1.0.0', main: 'index.js' }, null, 2)}\n`,
      'index.js': "module.exports = 'plain-b';\n",
    },
  },
];

// Stands in for codeload.github.com in pacote's `RemoteFetcher`: serves
// `$BENCH_CODELOAD_DIR/<owner>/<repo>/<sha>.tgz` after `$BENCH_CODELOAD_DELAY_MS`.
const CODELOAD_STUB = `'use strict';
const fs = require('node:fs');
const path = require('node:path');
let entry = '';
try {
  entry = fs.realpathSync(process.argv[1] || '');
} catch {}
if (entry.endsWith('/npm/bin/npm-cli.js') || entry.endsWith('/npm/lib/cli.js')) {
  const npmDir = path.dirname(path.dirname(entry));
  const pacoteMain = require.resolve('pacote', { paths: [npmDir] });
  const { RemoteFetcher } = require(pacoteMain);
  const minipass = require(require.resolve('minipass', { paths: [path.dirname(pacoteMain)] }));
  const Minipass = minipass.Minipass || minipass;
  const key = Symbol.for('pacote.Fetcher._tarballFromResolved');
  const original = RemoteFetcher.prototype[key];
  RemoteFetcher.prototype[key] = function benchCodeload() {
    const url = String(this.resolved);
    const m = /^https:\\/\\/codeload\\.github\\.com\\/([^/]+)\\/([^/]+)\\/tar\\.gz\\/([0-9a-f]+)$/.exec(url);
    if (!m) {
      return original.call(this);
    }
    const stream = new Minipass();
    const file = path.join(process.env.BENCH_CODELOAD_DIR, m[1], m[2], m[3] + '.tgz');
    setTimeout(() => {
      fs.createReadStream(file).on('error', (er) => stream.emit('error', er)).pipe(stream);
    }, Number(process.env.BENCH_CODELOAD_DELAY_MS || 0));
    return stream;
  };
}
`;

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function stats(values) {
  const mean = values.reduce((a, b) => a + b, 0) / values.length;
  const variance = values.reduce((a, b) => a + (b - mean) ** 2, 0) / Math.max(1, values.length - 1);
  return {
    runs: values.length,
    median: median(values),
    mean,
    stddev: Math.sqrt(variance),
    min: Math.min(...values),
    max: Math.max(...values),
  };
}

function shuffle(items) {
  const out = [...items];
  for (let i = out.length - 1; i > 0; i -= 1) {
    const j = crypto.randomInt(i + 1);
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const scenarios = opts.scenario === 'all' ? SCENARIOS : [opts.scenario];
  const work = opts.workDir;
  // The suite deletes what it left in `work` before, so it only takes a directory it created.
  const marker = path.join(work, WORK_DIR_MARKER);
  if (fs.existsSync(work) && !fs.existsSync(marker) && fs.readdirSync(work).length > 0) {
    throw new Error(
      `${work} exists, is not empty, and was not created by this suite: pick a new --work-dir`,
    );
  }
  fs.mkdirSync(work, { recursive: true });
  fs.writeFileSync(marker, '');
  const dirs = {
    repos: path.join(work, 'repos'),
    codeload: path.join(work, 'codeload'),
    mirror: path.join(work, 'mirror'),
    projects: path.join(work, 'projects'),
    state: path.join(work, 'state'),
    runs: path.join(work, 'runs'),
    logs: path.join(work, 'logs'),
    isolation: path.join(work, 'isolation'),
  };
  for (const dir of [dirs.repos, dirs.codeload, dirs.projects, dirs.state, dirs.runs]) {
    removeTree(dir);
  }
  for (const dir of Object.values(dirs)) {
    fs.mkdirSync(dir, { recursive: true });
  }
  const npmVersion = check(run('npm', ['--version']), 'npm --version').stdout.trim();
  const npmMajor = Number(npmVersion.split('.')[0]);
  const origin = `http://127.0.0.1:${opts.port}`;

  // Hooks for both builds, written under the scratch directory.
  const hooks = {};
  for (const [tool, bin] of [
    ['npm-reflink-baseline', opts.baselineBin],
    ['npm-reflink', opts.bin],
  ]) {
    const home = path.join(work, 'hooks', tool, 'home');
    fs.mkdirSync(home, { recursive: true });
    hooks[tool] = check(run(bin, ['hook', 'path'], { env: { ...process.env, HOME: home } }), `${tool} hook path`)
      .stdout.trim();
  }
  const stub = path.join(work, 'codeload-stub.cjs');
  fs.writeFileSync(stub, CODELOAD_STUB);

  // The Git repositories: a work tree and a bare clone each, and for a hosted one the tarball
  // the host would serve.
  const shas = {};
  const bumpShas = [];
  const gitconfig = [];
  const archive = (dep, bare, sha) => {
    const dir = path.join(dirs.codeload, 'bench', dep.name);
    fs.mkdirSync(dir, { recursive: true });
    git(bare, [
      'archive',
      '--format=tar.gz',
      `--prefix=${dep.name}-${sha}/`,
      '-o',
      path.join(dir, `${sha}.tgz`),
      sha,
    ]);
  };
  for (const dep of GIT_DEPS) {
    const src = path.join(dirs.repos, `${dep.name}-src`);
    const bare = path.join(dirs.repos, `${dep.name}.git`);
    fs.mkdirSync(src, { recursive: true });
    writeFiles(src, dep.files);
    git(src, ['init', '-q']);
    git(src, ['add', '-A']);
    git(src, ['commit', '-qm', 'init']);
    git(dirs.repos, ['clone', '-q', '--bare', src, bare]);
    shas[dep.name] = git(src, ['rev-parse', 'HEAD']);
    if (dep.hosted) {
      archive(dep, bare, shas[dep.name]);
      for (const url of [
        `https://github.com/bench/${dep.name}.git`,
        `ssh://git@github.com/bench/${dep.name}.git`,
        `git@github.com:bench/${dep.name}.git`,
      ]) {
        gitconfig.push(`[url "file://${bare}"]\n\tinsteadOf = ${url}\n`);
      }
    }
    if (dep.bump) {
      // One new commit per timed round, and one for the decision probe.
      for (let n = 1; n <= opts.rounds + 1; n += 1) {
        fs.writeFileSync(path.join(src, 'src/index.ts'), TSC_SOURCE(n));
        git(src, ['commit', '-qam', `revision ${n}`]);
        git(src, ['push', '-q', bare, 'HEAD:main']);
        bumpShas.push(git(src, ['rev-parse', 'HEAD']));
      }
    }
  }
  const gitconfigFile = path.join(work, 'gitconfig');
  fs.writeFileSync(gitconfigFile, gitconfig.join(''));

  // Every npm run: no user or global config, the mirror as registry, the stub, local Git.
  fs.writeFileSync(path.join(dirs.isolation, 'user-npmrc'), '');
  fs.writeFileSync(path.join(dirs.isolation, 'global-npmrc'), '');
  const baseEnv = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (/^npm_config_/i.test(k) || /^NPM_REFLINK/.test(k) || k === 'NODE_OPTIONS') {
      continue;
    }
    baseEnv[k] = v;
  }
  Object.assign(baseEnv, {
    npm_config_userconfig: path.join(dirs.isolation, 'user-npmrc'),
    npm_config_globalconfig: path.join(dirs.isolation, 'global-npmrc'),
    npm_config_update_notifier: 'false',
    npm_config_audit: 'false',
    npm_config_fund: 'false',
    npm_config_registry: `${origin}/`,
    GIT_CONFIG_GLOBAL: gitconfigFile,
    GIT_CONFIG_NOSYSTEM: '1',
    BENCH_CODELOAD_DIR: dirs.codeload,
    BENCH_CODELOAD_DELAY_MS: String(2 * opts.rttMs),
  });
  const quote = (p) => `"${p.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  const toolEnv = (tool, { cache, store, debug = false, extra = {} }) => {
    const env = { ...baseEnv, npm_config_cache: cache, ...extra };
    if (tool === 'npm-ci') {
      env.NODE_OPTIONS = `--require ${quote(stub)}`;
    } else {
      env.NODE_OPTIONS = `--require ${quote(hooks[tool])} --require ${quote(stub)}`;
      env.NPM_REFLINK_DIR = store;
      if (debug) {
        env.NPM_REFLINK_DEBUG = '1';
      }
    }
    return env;
  };

  // The mirror.
  let mirror = null;
  const startMirror = async (mode, rtt, bw) => {
    const child = spawn(
      process.execPath,
      [
        path.join(SCRIPT_DIR, 'bench-registry.mjs'),
        '--dir', dirs.mirror,
        '--port', String(opts.port),
        '--mode', mode,
        '--rtt-ms', String(rtt),
        '--bandwidth-mbit', String(bw),
      ],
      { stdio: ['ignore', 'pipe', 'inherit'] },
    );
    await new Promise((resolve, reject) => {
      let out = '';
      child.stdout.on('data', (chunk) => {
        out += chunk;
        if (/^ready /m.test(out)) {
          resolve();
        }
      });
      child.on('exit', (code) => reject(new Error(`the mirror exited (${code})`)));
    });
    mirror = child;
  };
  const stopMirror = async () => {
    if (!mirror) {
      return;
    }
    const child = mirror;
    mirror = null;
    child.removeAllListeners('exit');
    await new Promise((resolve) => {
      child.on('exit', resolve);
      child.kill('SIGTERM');
    });
  };
  const missesLog = path.join(dirs.mirror, 'misses.log');
  const misses = () =>
    fs.existsSync(missesLog) ? fs.readFileSync(missesLog, 'utf8').split('\n').filter(Boolean).length : 0;

  const result = { decisions: {}, scenarios: {} };
  try {
    await startMirror('record', 0, 0);

    // The lockfiles: the fixture's registry packages pointed at the mirror, plus the Git
    // dependencies, resolved by plain npm. One per `tsc-lib` commit for git-bump.
    const manifest = JSON.parse(fs.readFileSync(path.join(FIXTURE_DIR, 'package.json'), 'utf8'));
    const specs = (tscSha) => {
      const deps = {};
      for (const dep of GIT_DEPS) {
        const sha = dep.bump && tscSha ? tscSha : shas[dep.name];
        deps[dep.name] = dep.hosted
          ? `github:bench/${dep.name}#${sha}`
          : `git+file://${path.join(dirs.repos, `${dep.name}.git`)}#${sha}`;
      }
      return deps;
    };
    const npmrc = npmMajor >= 12 ? 'allow-git=all\n' : '';
    const baseLock = fs
      .readFileSync(path.join(FIXTURE_DIR, 'package-lock.json'), 'utf8')
      .split(UPSTREAM)
      .join(`${origin}/`);
    const lockCache = path.join(work, 'lock-cache');
    const makeTemplate = (name, tscSha, fromLock) => {
      const dir = path.join(dirs.projects, name);
      fs.mkdirSync(dir, { recursive: true });
      const pkg = { ...manifest, dependencies: { ...manifest.dependencies, ...specs(tscSha) } };
      fs.writeFileSync(path.join(dir, 'package.json'), `${JSON.stringify(pkg, null, 2)}\n`);
      fs.writeFileSync(path.join(dir, 'package-lock.json'), fromLock);
      fs.writeFileSync(path.join(dir, '.npmrc'), npmrc);
      check(
        run('npm', ['install', '--package-lock-only', '--ignore-scripts'], {
          cwd: dir,
          env: toolEnv('npm-ci', { cache: lockCache }),
        }),
        `npm install --package-lock-only (${name})`,
      );
      return dir;
    };
    console.log('==> Resolving the lockfiles');
    const base = makeTemplate('base', null, baseLock);
    const baseLockfile = fs.readFileSync(path.join(base, 'package-lock.json'), 'utf8');
    // npm keeps a locked Git dependency whose spec names another commit, so each bumped
    // lockfile starts without `tsc-lib`, as after `npm install <spec>`.
    const withoutTscLib = JSON.parse(baseLockfile);
    delete withoutTscLib.packages['node_modules/tsc-lib'];
    const bumped = bumpShas.map((sha, i) => {
      const dir = makeTemplate(`bump-${i}`, sha, `${JSON.stringify(withoutTscLib, null, 2)}\n`);
      const entry = JSON.parse(fs.readFileSync(path.join(dir, 'package-lock.json'), 'utf8')).packages[
        'node_modules/tsc-lib'
      ];
      if (!String(entry?.resolved).endsWith(`#${sha}`)) {
        throw new Error(`the bump-${i} lockfile does not lock tsc-lib at ${sha}`);
      }
      return dir;
    });
    removeTree(lockCache);
    const lock = JSON.parse(baseLockfile);
    const registryEntries = Object.entries(lock.packages).filter(
      ([loc, e]) => loc && typeof e.integrity === 'string' && e.integrity.startsWith('sha512-') &&
        String(e.resolved || '').startsWith(origin),
    );
    const gitEntries = Object.entries(lock.packages).filter(([, e]) => /^git\+/.test(String(e.resolved || '')));
    if (gitEntries.length !== GIT_DEPS.length) {
      throw new Error(`expected ${GIT_DEPS.length} Git entries in the lockfile, found ${gitEntries.length}`);
    }
    // The registry packages a registry-bump run takes away: evenly spaced, without install
    // scripts.
    const candidates = registryEntries.filter(([, e]) => !e.hasInstallScript && !e.optional);
    const unique = [...new Map(candidates.map(([loc, e]) => [e.integrity, [loc, e]])).values()];
    const step = Math.max(1, Math.floor(unique.length / Math.max(1, opts.bumpCount)));
    const evicted = unique.filter((_, i) => i % step === 0).slice(0, opts.bumpCount);

    const evict = (store, cache) => {
      for (const [, entry] of evicted) {
        const hex = Buffer.from(entry.integrity.slice('sha512-'.length), 'base64').toString('hex');
        if (store) {
          // Current and pre-0007 entries directories, so releases on either side of it compare.
          for (const kind of ['packages', 'writable-packages', 'entries', 'writable-entries']) {
            removeTree(path.join(store, 'v2', kind, hex.slice(0, 2), hex.slice(2)));
          }
        }
        const cacache = path.join(cache, '_cacache');
        fs.rmSync(path.join(cacache, 'content-v2', 'sha512', hex.slice(0, 2), hex.slice(2, 4), hex.slice(4)), {
          force: true,
        });
        const key = crypto
          .createHash('sha256')
          .update(`make-fetch-happen:request-cache:${entry.resolved}`)
          .digest('hex');
        fs.rmSync(path.join(cacache, 'index-v5', key.slice(0, 2), key.slice(2, 4), key.slice(4)), {
          force: true,
        });
      }
    };

    // One `npm ci` in a fresh copy of `template`. Resolves to its wall time in seconds.
    let runCount = 0;
    const install = (tool, template, state, label, options = {}) => {
      runCount += 1;
      const dir = path.join(dirs.runs, `${runCount}-${tool}`);
      fs.mkdirSync(dir, { recursive: true });
      for (const name of ['package.json', 'package-lock.json', '.npmrc']) {
        fs.copyFileSync(path.join(template, name), path.join(dir, name));
      }
      const env = toolEnv(tool, { ...state, ...options });
      const started = process.hrtime.bigint();
      const res = run('npm', ['ci'], { cwd: dir, env, stdio: ['ignore', 'ignore', 'pipe'] });
      const seconds = Number(process.hrtime.bigint() - started) / 1e9;
      const log = path.join(dirs.logs, `${label}-${tool}.log`);
      fs.writeFileSync(log, res.stderr || '');
      check(res, `${label}: ${tool} npm ci (log: ${log})`);
      removeTree(dir);
      return { seconds, stderr: res.stderr || '' };
    };
    const stateFor = (tool, kind) => ({
      cache: path.join(dirs.state, kind, tool, 'cache'),
      store: path.join(dirs.state, kind, tool, 'store'),
    });
    const resetState = (state) => {
      removeTree(state.cache);
      removeTree(state.store);
    };
    const decision = (stderr) =>
      stderr
        .split('\n')
        .filter((line) => /fast-path status=|hook fallback|hook prefetch:|hook git prepared/.test(line))
        .map((line) => line.replace(/ plan=.*$/, '').replace(/^\[npm-reflink\] /, ''));

    // Record: every tool cold, then each build's path through each scenario (shown in the
    // report). Debug output costs nothing measurable, but these runs aren't timed anyway.
    console.log('==> Recording registry responses and each build\'s decisions');
    for (const tool of TOOLS) {
      const state = stateFor(tool, 'record');
      resetState(state);
      const extra = { NPM_REFLINK_RESOLVE_PREFETCH_DRAIN: '1' };
      const cold = install(tool, base, state, 'record-cold', { debug: true, extra });
      if (tool === 'npm-ci') {
        resetState(state);
        continue;
      }
      result.decisions[tool] = { cold: decision(cold.stderr) };
      evict(state.store, state.cache);
      result.decisions[tool]['registry-bump'] = decision(
        install(tool, base, state, 'record-registry-bump', { debug: true, extra }).stderr,
      );
      result.decisions[tool]['git-bump'] = decision(
        install(tool, bumped[bumped.length - 1], state, 'record-git-bump', { debug: true, extra }).stderr,
      );
      resetState(state);
    }
    await stopMirror();

    // Replay: seed the warm states, then the timed rounds.
    await startMirror('replay', opts.rttMs, opts.bandwidthMbit);
    const recordedMisses = misses();
    if (scenarios.some((s) => s !== 'cold')) {
      console.log('==> Seeding warm states');
      for (const tool of TOOLS) {
        const state = stateFor(tool, 'warm');
        resetState(state);
        install(tool, base, state, 'seed');
      }
    }
    const times = {};
    for (const scenario of scenarios) {
      times[scenario] = Object.fromEntries(TOOLS.map((tool) => [tool, []]));
    }
    for (let round = 0; round < opts.rounds; round += 1) {
      for (const scenario of scenarios) {
        for (const tool of shuffle(TOOLS)) {
          let res;
          if (scenario === 'cold') {
            const state = stateFor(tool, 'cold');
            resetState(state);
            res = install(tool, base, state, `cold-${round}`);
            resetState(state);
          } else if (scenario === 'registry-bump') {
            const state = stateFor(tool, 'warm');
            evict(tool === 'npm-ci' ? null : state.store, state.cache);
            res = install(tool, base, state, `registry-bump-${round}`);
          } else {
            const state = stateFor(tool, 'warm');
            res = install(tool, bumped[round], state, `git-bump-${round}`);
          }
          times[scenario][tool].push(res.seconds);
          console.log(`  round ${round + 1}/${opts.rounds} ${scenario.padEnd(13)} ${tool.padEnd(20)} ${res.seconds.toFixed(2)} s`);
        }
      }
    }
    const replayMisses = misses() - recordedMisses;
    await stopMirror();
    if (replayMisses > 0) {
      throw new Error(`${replayMisses} requests missed the mirror (${missesLog})`);
    }

    let pass = true;
    for (const scenario of scenarios) {
      const byTool = Object.fromEntries(TOOLS.map((tool) => [tool, stats(times[scenario][tool])]));
      const change = byTool['npm-reflink'];
      const baseline = byTool['npm-reflink-baseline'];
      const overlap = change.min <= baseline.max && baseline.min <= change.max;
      const ok = change.median <= baseline.median || overlap;
      pass &&= ok;
      result.scenarios[scenario] = { times: times[scenario], stats: byTool, ok, overlap };
    }
    result.pass = pass;
    result.meta = {
      date: new Date().toISOString(),
      rounds: opts.rounds,
      rttMs: opts.rttMs,
      bandwidthMbit: opts.bandwidthMbit,
      bumpCount: evicted.length,
      registryPackages: registryEntries.length,
      registryTarballs: new Set(registryEntries.map(([, e]) => e.integrity)).size,
      gitDependencies: GIT_DEPS.map((d) => ({
        name: d.name,
        source: d.hosted ? 'host tarball' : 'clone',
        prepare: Boolean(JSON.parse(d.files['package.json']).scripts?.prepare),
      })),
      host: {
        os: `${os.type()} ${os.release()}`,
        arch: os.arch(),
        cpu: (os.cpus()[0] || {}).model || 'unknown',
        cores: os.cpus().length,
      },
      versions: {
        node: process.version,
        npm: npmVersion,
        baseline: run(opts.baselineBin, ['--version']).stdout.trim(),
        change: run(opts.bin, ['--version']).stdout.trim(),
      },
      commit: run('git', ['-C', REPO_ROOT, 'rev-parse', 'HEAD']).stdout.trim(),
      treeDirty: run('git', ['-C', REPO_ROOT, 'status', '--porcelain']).stdout.trim() !== '',
    };
    writeReport(opts, result);
    process.exitCode = pass ? 0 : 1;
  } finally {
    await stopMirror();
    removeTree(dirs.runs);
    removeTree(dirs.state);
  }
}

function writeReport(opts, result) {
  fs.mkdirSync(opts.out, { recursive: true });
  const d = new Date(result.meta.date);
  const pad = (n) => String(n).padStart(2, '0');
  const stamp = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}_${pad(d.getHours())}${pad(d.getMinutes())}`;
  const base = path.join(opts.out, `benchmark_${stamp}_git-deps`);
  fs.writeFileSync(`${base}.json`, `${JSON.stringify(result, null, 2)}\n`);
  const m = result.meta;
  const s = (n) => `${n.toFixed(2)} s`;
  const lines = [
    `# Benchmark: lockfile installs with Git dependencies (${stamp.replace('_', ' ')})`,
    '',
    'Generated by `scripts/bench.sh --repo git-deps` (`scripts/bench-git-deps.mjs`).',
    '',
    `- Project: ${m.registryPackages} registry packages (${m.registryTarballs} tarballs) from \`scripts/bench-fixtures/git-deps\`, plus ${m.gitDependencies.length} Git dependencies: ${m.gitDependencies.map((g) => `\`${g.name}\` (${g.source}${g.prepare ? ', `prepare`' : ''})`).join(', ')}.`,
    `- Registry: local mirror, ${m.rttMs} ms round trip, ${m.bandwidthMbit} Mbit/s shared. Host tarballs: local, after two round trips.`,
    `- ${m.rounds} rounds; each round runs every scenario once per tool, tools in random order.`,
    `- Host: ${m.host.os}, ${m.host.arch}, ${m.host.cpu} (${m.host.cores} cores). Node ${m.versions.node}, npm ${m.versions.npm}.`,
    `- npm-reflink-baseline: \`${m.versions.baseline}\`; npm-reflink: \`${m.versions.change}\` (repository at \`${m.commit.slice(0, 12)}\`${m.treeDirty ? ' with uncommitted changes' : ''}).`,
    '',
    'Scenarios:',
    '',
    '- **cold**: empty npm cache, empty Package Store, no Git Memo.',
    `- **registry-bump**: everything installed once, then ${m.bumpCount} registry packages removed from the Package Store and the npm cache before each run.`,
    '- **git-bump**: everything installed once; each run moves `tsc-lib` to a new commit.',
    '',
  ];
  for (const [scenario, data] of Object.entries(result.scenarios)) {
    lines.push(`## ${scenario}`, '', '| Tool | Median | Mean ± σ | Min | Max |', '| --- | ---: | ---: | ---: | ---: |');
    for (const [tool, st] of Object.entries(data.stats)) {
      lines.push(`| ${tool} | ${s(st.median)} | ${st.mean.toFixed(2)} ± ${st.stddev.toFixed(2)} s | ${s(st.min)} | ${s(st.max)} |`);
    }
    const c = data.stats['npm-reflink'];
    const b = data.stats['npm-reflink-baseline'];
    const delta = ((c.median - b.median) / b.median) * 100;
    lines.push(
      '',
      `npm-reflink vs npm-reflink-baseline: median ${delta >= 0 ? '+' : ''}${delta.toFixed(1)}%; ranges ${data.overlap ? 'overlap' : 'do not overlap'}. ${data.ok ? 'Pass.' : '**Fail: slower than the baseline.**'}`,
      '',
    );
  }
  lines.push('## Decisions', '', 'From one debug run of each build per scenario, before the timed runs:', '');
  for (const [tool, byScenario] of Object.entries(result.decisions)) {
    for (const [scenario, decision] of Object.entries(byScenario)) {
      lines.push(`- ${tool}, ${scenario}:`, '', '  ```', ...decision.map((l) => `  ${l}`), '  ```', '');
    }
  }
  lines.push(`Result: ${result.pass ? 'pass' : '**fail**'}.`, '');
  fs.writeFileSync(`${base}.md`, lines.join('\n'));
  console.log(`==> Wrote ${base}.md and ${base}.json`);
}

main().catch((err) => {
  console.error(`ERROR: ${err && err.stack ? err.stack : err}`);
  process.exitCode = 1;
});
