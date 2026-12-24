// Fetches a corpus project and runs npm on it without running any of its code.
//
// Every process gets an environment built here from nothing, so no token or npm config of the
// caller reaches it, and an isolated HOME, npm cache and Package Store under the work directory.
//
// `--ignore-scripts` alone doesn't keep third-party code from running: npm 10 still runs a Git
// dependency's `prepare` script, and a project's `.npmrc` can name another `git` command.
// `script-shell` therefore points at a shell that does nothing, `git` is pinned, and
// `ignore-scripts` is also in the environment for the npm processes npm starts itself.

import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

const E2E_DIR = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'e2e');
const MANIFEST = path.join(E2E_DIR, 'tree-manifest.cjs');
const INSTALL_NPM = path.join(E2E_DIR, 'install-npm.sh');
// More than one install of the largest corpus project writes.
const MIN_FREE_BYTES = 2 * 1024 ** 3;
const MIN_FREE_INODES = 100_000;
const REMOVE_ATTEMPTS = 10;

// Process groups that are running. They are detached, so a Ctrl-C doesn't reach them by itself.
const running = new Set();

/** Runs a command with its output in files. Kills its whole process group after `timeoutMs`. */
function run(command, args, { cwd, env, stdout, stderr, timeoutMs }) {
  const files = [stdout, stderr].map((file) => fs.openSync(file, 'w'));
  return new Promise((resolve, reject) => {
    let timedOut = false;
    const child = spawn(command, args, { cwd, env, detached: true, stdio: ['ignore', ...files] });
    const killGroup = () => {
      try {
        process.kill(-child.pid, 'SIGKILL');
      } catch {
        // The group has already exited.
      }
    };
    running.add(killGroup);
    const timer = setTimeout(() => {
      timedOut = true;
      killGroup();
    }, timeoutMs);
    const finish = () => {
      clearTimeout(timer);
      running.delete(killGroup);
      for (const file of files) fs.closeSync(file);
    };
    child.once('error', (error) => {
      finish();
      reject(error);
    });
    child.once('exit', (code, signal) => {
      finish();
      resolve(timedOut ? 'timeout' : (code ?? signal));
    });
  });
}

/** `read()`, or `missing` when the path is gone. */
function unlessGone(read, missing) {
  try {
    return read();
  } catch (error) {
    if (error.code === 'ENOENT') return missing;
    throw error;
  }
}

/**
 * Mode, owner, size and mtime of every file in the Store Entries of a Package Store. After npm
 * exits, npm-reflink can still be writing or deleting an entry it hasn't published.
 */
function storeFiles(store) {
  const files = new Map();
  const walk = (dir) => {
    for (const entry of unlessGone(() => fs.readdirSync(dir, { withFileTypes: true }), [])) {
      const file = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (!entry.name.startsWith('.tmp-')) walk(file);
      } else if (entry.isFile()) {
        const stat = unlessGone(() => fs.lstatSync(file), null);
        if (!stat) continue;
        const { mode, uid, gid, size, mtimeMs } = stat;
        files.set(file, [(mode & 0o7777).toString(8), uid, gid, size, mtimeMs].join(' '));
      }
    }
  };
  for (const entries of ['packages', 'writable-packages']) {
    walk(path.join(store, 'v2', entries));
  }
  return files;
}

const pick = (...parts) => createHash('sha256').update(parts.join('\0')).digest().readUInt32BE(0);

/**
 * Leaves the store as a power loss before the first sync could: every entry is in doubt, some files
 * are empty, some records are gone. New files replace the damaged ones, so hardlinks elsewhere keep
 * their contents.
 */
async function losePower(store, round) {
  const v2 = path.join(store, 'v2');
  const sync = path.join(v2, 'sync');
  if (!fs.existsSync(sync)) return { entries: 0, damaged: 0, records: 0 };
  fs.rmSync(path.join(v2, 'check.lock'), { force: true });
  await delay(100);
  for (const name of fs.readdirSync(sync)) fs.rmSync(path.join(sync, name), { force: true });
  fs.writeFileSync(path.join(sync, 'boot-lost'), '');
  const count = { entries: 0, damaged: 0, records: 0 };
  for (const kind of ['packages', 'writable-packages']) {
    const dir = path.join(v2, kind);
    // compare-trees.cjs recognizes a stored file in a checkout by its other links.
    if (fs.existsSync(dir)) spawnSync('cp', ['-al', dir, path.join(store, `kept-${kind}-${round}`)]);
    for (const shard of unlessGone(() => fs.readdirSync(dir), [])) {
      if (shard.startsWith('.tmp-')) continue;
      for (const name of fs.readdirSync(path.join(dir, shard))) {
        const entry = path.join(dir, shard, name);
        if (name.startsWith('.tmp-') || !fs.lstatSync(entry).isDirectory()) continue;
        count.entries += 1;
        if (pick(round, entry) % 3 !== 0) continue;
        const files = fs
          .readdirSync(entry, { recursive: true, withFileTypes: true })
          .filter((file) => file.isFile())
          .map((file) => path.join(file.parentPath, file.name))
          .sort();
        if (files.length === 0) continue;
        const file = files[pick(round, entry, 'file') % files.length];
        const { mode } = fs.lstatSync(file);
        const parent = path.dirname(file);
        const parentMode = fs.lstatSync(parent).mode;
        fs.chmodSync(parent, parentMode | 0o700);
        fs.rmSync(file);
        if (pick(round, entry, 'gone') % 4 !== 0) {
          fs.writeFileSync(file, '');
          fs.chmodSync(file, mode & 0o7777);
        }
        fs.chmodSync(parent, parentMode & 0o7777);
        count.damaged += 1;
      }
    }
  }
  if (pick(round, 'records') % 5 === 0) {
    const records = path.join(v2, 'records');
    const files = unlessGone(() => fs.readdirSync(records, { recursive: true, withFileTypes: true }), [])
      .filter((file) => file.isFile())
      .map((file) => path.join(file.parentPath, file.name));
    const fresh = path.join(v2, 'new-records');
    if (fs.existsSync(fresh)) files.push(fresh);
    for (const at of files) {
      fs.truncateSync(at, Math.floor(fs.statSync(at).size / 2));
      count.records += 1;
    }
  }
  return count;
}

export class Sandbox {
  // Package Store -> its files when the last install that used it ended.
  #stores = new Map();

  /** `env` adds to the environment of every npm process. */
  constructor({ workDir, bin, npmBinDir, env = {} }) {
    fs.mkdirSync(workDir, { recursive: true });
    // npm mishandles a cache reached through a symlink, such as macOS's /tmp.
    this.workDir = fs.realpathSync(workDir);
    this.bin = path.resolve(bin);
    this.env = env;
    this.logs = path.join(this.workDir, 'logs');
    this.source = path.join(this.workDir, 'source');
    this.checkout = path.join(this.workDir, 'project');
    this.home = path.join(this.workDir, 'home');
    this.tmp = path.join(this.workDir, 'tmp');
    this.noShell = path.join(this.workDir, 'no-shell');
    this.npmrc = path.join(this.workDir, 'empty-npmrc');
    for (const dir of [this.logs, this.home, this.tmp]) fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(this.noShell, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
    fs.writeFileSync(this.npmrc, '');
    this.git = (process.env.PATH ?? '')
      .split(path.delimiter)
      .map((dir) => path.join(dir, 'git'))
      .find((file) => fs.existsSync(file));
    if (!this.git) throw new Error('git is required on PATH');
    this.useNpm(npmBinDir);
  }

  useNpm(binDir) {
    this.path = [binDir, path.dirname(process.execPath), process.env.PATH]
      .filter(Boolean)
      .join(path.delimiter);
  }

  baseEnv() {
    return {
      PATH: this.path,
      HOME: this.home,
      TMPDIR: this.tmp,
      LANG: 'C.UTF-8',
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_TERMINAL_PROMPT: '0',
    };
  }

  /**
   * `dir` holds the npm cache and Package Store. `debug` prints the path the hook takes.
   * `revalidate` makes npm ask the registry for package metadata it has cached.
   */
  npmEnv({ dir, hook, debug, revalidate }) {
    const env = {
      ...this.baseEnv(),
      npm_config_cache: path.join(this.workDir, dir, 'cache'),
      npm_config_userconfig: this.npmrc,
      npm_config_globalconfig: `${this.npmrc}-global`,
      npm_config_update_notifier: 'false',
      ...(process.env.NR_BUILDS
        ? { npm_config_ignore_scripts: 'false', ...(this.npmMajor >= 12 && { npm_config_dangerously_allow_all_scripts: 'true' }) }
        : { npm_config_ignore_scripts: 'true', npm_config_script_shell: this.noShell }),
      npm_config_git: this.git,
      ...this.env,
    };
    if (revalidate) env.npm_config_prefer_online = 'true';
    if (hook) {
      env.NPM_REFLINK_DIR = path.join(this.workDir, dir, 'store');
      if (debug) env.NPM_REFLINK_DEBUG = '1';
      // Without it the hook leaves a new npm major alone, and the night would compare npm with npm.
      env.NPM_REFLINK_UNTESTED_NPM = '1';
      env.NODE_OPTIONS = `--require ${this.hook}`;
    }
    return env;
  }

  /** Runs a command that has to succeed and returns its stdout. */
  async tool(command, args, { cwd = this.workDir, env = this.baseEnv(), timeoutMs = 300_000 } = {}) {
    const [stdout, stderr] = ['tool.stdout', 'tool.stderr'].map((name) => path.join(this.logs, name));
    const exit = await run(command, args, { cwd, env, stdout, stderr, timeoutMs });
    if (exit !== 0) {
      const detail = fs.readFileSync(stderr, 'utf8').trim().split('\n').at(-1);
      throw new Error(`${path.basename(command)} ${args[0]}: exit ${exit}: ${detail}`);
    }
    return fs.readFileSync(stdout, 'utf8');
  }

  /** Installs `npm@<spec>` under the work directory unless a bin directory was given. */
  async installNpm(spec) {
    const prefix = path.join(this.workDir, 'npm-under-test');
    this.useNpm((await this.tool(INSTALL_NPM, [spec, prefix])).trim());
  }

  /** Writes the hook into the isolated HOME and returns the versions under test. */
  async prepare() {
    this.hook = (await this.tool(this.bin, ['hook', 'path'])).trim();
    if (!this.hook.startsWith(`${this.home}${path.sep}`)) {
      throw new Error(`hook '${this.hook}' is outside the isolated HOME`);
    }
    return {
      npm: (await this.tool('npm', ['--version'])).trim(),
      node: process.version,
      reflink: (await this.tool(this.bin, ['--version'])).trim(),
    };
  }

  /**
   * Why the disk has too little room for an install, or null. npm's output doesn't always tell: on
   * a full disk its error message can't be written either.
   */
  lowDisk() {
    const { bavail, bsize, files, ffree } = fs.statfsSync(this.workDir);
    if (bavail * bsize < MIN_FREE_BYTES) return 'less than 2 GiB of free disk space';
    // Btrfs has no inode limit and reports 0 of 0.
    if (files > 0 && ffree < MIN_FREE_INODES) return `less than ${MIN_FREE_INODES} free inodes`;
    return null;
  }

  /**
   * Deletes paths in the work directory. Read-only folders of Store Entries become writable first.
   * Files keep their modes: a checkout's files can be hardlinks to a store that stays.
   * An Entry Check can still add read-only folders to a store. It ends once its `check.lock` is
   * gone, so that goes first, and a deletion that failed meanwhile starts over.
   */
  async remove(...names) {
    const paths = names.map((name) => path.join(this.workDir, name));
    const stopCheck = ['-path', '*/v2/check.lock', '-exec', 'rm', '-f', '{}', ';'];
    const writable = ['-type', 'd', '-exec', 'chmod', 'u+rwx', '{}', '+'];
    for (let attempt = 1; ; attempt += 1) {
      const targets = paths.filter((p) => fs.existsSync(p));
      if (targets.length === 0) return;
      await run('find', [...targets, ...stopCheck, '-o', ...writable], {
        cwd: this.workDir,
        env: this.baseEnv(),
        stdout: path.join(this.logs, 'remove.stdout'),
        stderr: path.join(this.logs, 'remove.stderr'),
        timeoutMs: 300_000,
      });
      try {
        for (const target of targets) fs.rmSync(target, { recursive: true, force: true, maxRetries: 5 });
        return;
      } catch (error) {
        if (attempt === REMOVE_ATTEMPTS || !['EACCES', 'ENOTEMPTY'].includes(error.code)) throw error;
        await delay(100);
      }
    }
  }

  /** Kills what is running and deletes the work directory, for a signal handler. */
  stop() {
    for (const kill of running) kill();
    spawnSync('chmod', ['-R', 'u+rwX', this.workDir], { stdio: 'ignore' });
    fs.rmSync(this.workDir, { recursive: true, force: true, maxRetries: 5 });
  }

  /**
   * Throws when a stored file changed since the last install that used the store ended. Checkouts
   * hold hardlinks to it, so a careless step here could change what the next install starts from
   * and hide a difference or invent one.
   */
  checkStore(store) {
    const before = this.#stores.get(store);
    if (!before || !fs.existsSync(store)) return;
    const after = storeFiles(store);
    for (const [file, stat] of before) {
      const now = after.get(file);
      if (now !== undefined && now !== stat) {
        throw new Error(`the harness changed the stored file ${file}: ${stat} -> ${now}`);
      }
    }
  }

  recordStore(store) {
    this.#stores.set(store, storeFiles(store));
  }

  /** Checks the pinned commit out into `source`, without its history. */
  async fetch({ repo, commit }) {
    await this.remove('source');
    fs.mkdirSync(this.source);
    const git = (...args) => this.tool(this.git, args, { cwd: this.source });
    await git('init', '--quiet');
    await git('fetch', '--quiet', '--depth=1', `https://github.com/${repo}.git`, commit);
    await git('checkout', '--quiet', '--detach', 'FETCH_HEAD');
    const head = (await git('rev-parse', 'HEAD')).trim();
    if (head !== commit) throw new Error(`fetched ${head}, not ${commit}`);
    fs.rmSync(path.join(this.source, '.git'), { recursive: true, force: true });
  }

  /**
   * One npm process on a fresh copy of the checkout. Every run uses the same project path, so
   * paths in npm's output can't differ.
   */
  async npm(side, project, { args, removeLockfile, timeoutMs, log }) {
    await this.remove('project');
    await this.tool('cp', ['-RPp', this.source, this.checkout]);
    const cwd = path.join(this.checkout, project.path);
    if (removeLockfile) fs.rmSync(path.join(cwd, 'package-lock.json'));
    return this.npmIn(side, cwd, { args, timeoutMs, log });
  }

  /** One npm process in `cwd`, a folder of the checkout, as earlier installs left it. */
  async npmIn(side, cwd, { args, timeoutMs, log }) {
    const store = side.hook ? path.join(this.workDir, side.dir, 'store') : null;
    if (store) {
      this.checkStore(store);
      this.round = (this.round ?? 0) + 1;
      const lost = process.env.NR_DAMAGE ? await losePower(store, this.round) : { entries: 0 };
      if (lost.entries > 0) fs.appendFileSync(process.env.POWER_LOG, `${JSON.stringify(lost)}\n`);
    }
    const [stdout, stderr] = ['stdout', 'stderr'].map((name) => path.join(this.logs, `${log}.${name}`));
    const started = Date.now();
    const exit = await run('npm', args, { cwd, env: this.npmEnv(side), stdout, stderr, timeoutMs });
    const ms = Date.now() - started;
    if (store) this.recordStore(store);
    if (store && process.env.BUILD_LOG) {
      const count = (text) => fs.readFileSync(stderr, 'utf8').split(text).length - 1;
      fs.appendFileSync(process.env.BUILD_LOG, `${JSON.stringify({ hits: count('build hit '), misses: count('build miss '), saves: count('build save ') - count('build save skipped') - count('build save failed'), skipped: count('build save skipped'), fastPath: count('fast-path status=done') })}\n`);
    }

    const locks = {};
    for (const name of ['package-lock.json', 'node_modules/.package-lock.json']) {
      const file = path.join(cwd, name);
      if (fs.existsSync(file)) {
        locks[path.relative(this.checkout, file)] = fs.readFileSync(file, 'utf8');
      }
    }
    return {
      exit,
      ms,
      stdout: fs.readFileSync(stdout, 'utf8'),
      stderr: fs.readFileSync(stderr, 'utf8'),
      // npm 10 with `install-strategy=linked` can delete the whole project.
      tree: fs.existsSync(this.checkout) ? await this.tool(process.execPath, [MANIFEST, this.checkout]) : '',
      locks,
    };
  }
}
