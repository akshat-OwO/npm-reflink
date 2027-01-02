// Runs the steps of one generated case with plain npm and with npm-reflink and compares every step.

import fs from 'node:fs';
import path from 'node:path';
import { compareRuns, inconclusive, installPath, settle } from '../nightly-parity/compare.mjs';
import { checkLifecycle, isLifecycleCase } from './lifecycle.mjs';
import { splitKnown } from './known-issues.mjs';
import { applyEdits, writeProject } from './project.mjs';
import { FAST_PATHS } from './summary.mjs';

const PLAIN = { dir: 'npm', hook: false };
const REFLINK = { dir: 'reflink', hook: true };

// npm 10 sometimes leaves out a package three bundles deep: 3 of 40 installs of one project had it.
// One repeat rarely shows that. After 30, nine in ten such differences have shown up.
const NESTED_BUNDLE_REPEATS = 30;

const changesFiles = ({ kind }) => !['stdout', 'stderr'].includes(kind);

/** Whether a tarball in the registry bundles a package that has a bundle of its own. */
export function hasNestedBundle({ packages = {} }) {
  const versions = Object.values(packages).flatMap((of) => Object.values(of));
  return versions.some(({ $bundled = {} }) =>
    Object.entries($bundled).some(([name, version]) => packages[name]?.[version]?.bundleDependencies),
  );
}

/** Regular files under any `node_modules/` folder whose link count exceeds 1. */
export function sharedNodeModulesFiles(tree) {
  const shared = new Map();
  for (const line of tree.split('\n')) {
    if (!line.startsWith('f ')) continue;
    const parts = line.slice(2).split(' ');
    const linksField = parts.pop();
    if (!linksField?.startsWith('links=')) continue;
    const links = Number.parseInt(linksField.slice('links='.length), 10);
    parts.pop();
    parts.pop();
    parts.pop();
    const filePath = parts.join(' ');
    if (links > 1 && /(?:^|\/)node_modules\//.test(filePath)) {
      shared.set(filePath, links);
    }
  }
  return shared;
}

export class CaseRunner {
  /** `control` runs plain npm on both sides, to show what the harness itself makes different. */
  constructor({
    sandbox,
    registry,
    npmVersion,
    npmMajor,
    timeoutMs = 120_000,
    control = false,
    isBaseline = false,
    assertNoHardlinks = false,
  }) {
    Object.assign(this, {
      sandbox,
      registry,
      npmVersion,
      npmMajor,
      timeoutMs,
      isBaseline,
      assertNoHardlinks,
    });
    this.other = control ? { ...REFLINK, hook: false } : REFLINK;
    this.control = control;
  }

  /** The lockfile the project starts with, or null when npm rejects the project. */
  async #lockfile(testCase) {
    const { sandbox } = this;
    await sandbox.remove('project', 'lock');
    writeProject(sandbox.checkout, testCase);
    const { exit } = await sandbox.npmIn({ dir: 'lock', hook: false }, sandbox.checkout, {
      // Not `--package-lock-only`: npm 12 then refuses packages with bundled dependencies.
      args: ['install', '--no-audit'],
      timeoutMs: this.timeoutMs,
      log: '0.lock',
    });
    const file = path.join(sandbox.checkout, 'package-lock.json');
    const lockfile = exit === 0 && fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : null;
    await sandbox.remove('lock');
    return lockfile;
  }

  /**
   * Every step on one side, on one checkout, from an empty npm cache and Package Store. Ends early
   * when npm deletes the project, or after `count` steps.
   */
  async #play(testCase, lockfile, side, { again = false, count = Infinity } = {}) {
    const { sandbox } = this;
    const dir = again ? `${side.dir}-again` : side.dir;
    await sandbox.remove('project', dir);
    writeProject(sandbox.checkout, testCase);
    if (lockfile) fs.writeFileSync(path.join(sandbox.checkout, 'package-lock.json'), lockfile);
    const runs = [];
    const lifecycle = isLifecycleCase(testCase);
    for (const [index, { edits, run, npmScripts }] of testCase.steps.slice(0, count).entries()) {
      await applyEdits(sandbox.checkout, edits, (name) => sandbox.remove(path.join('project', name)));
      runs.push(
        await sandbox.npmIn({ ...side, dir, debug: !again, lifecycle, npmScripts }, sandbox.checkout, {
          args: run,
          timeoutMs: this.timeoutMs,
          log: `${index + 1}.${dir}`,
        }),
      );
      if (!fs.existsSync(sandbox.checkout)) break;
    }
    return runs;
  }

  /**
   * What differs from plain npm's `first` run of a step in repeated `runs`. Nothing when one of them
   * was cut short up to there: what it hadn't installed yet is not a difference npm has with itself.
   */
  plainDifferences(first, runs, index) {
    const played = runs.slice(0, index + 1);
    const wasCutShort = (run) => run.exit === 'timeout' || inconclusive(run, { plain: true });
    if (played.length <= index || played.some(wasCutShort)) return new Map();
    return compareRuns(first, played[index], this.sandbox.workDir).found;
  }

  /** Replays plain npm up to `count` steps against `testCase`, for stability verification. */
  async replayPlain(testCase, { lockfile, count = Infinity } = {}) {
    this.registry.serve(testCase);
    return this.#play(testCase, lockfile, PLAIN, { again: true, count });
  }

  /**
   * `{ status, steps }`. Steps end at the first real difference, because the projects differ from
   * there on. Without `repeat`, a difference that plain npm wouldn't reproduce counts as real.
   */
  async run(testCase, { repeat = true } = {}) {
    const { sandbox } = this;
    this.registry.serve(testCase);
    await sandbox.remove('logs', 'tmp');
    for (const dir of [sandbox.logs, sandbox.tmp]) fs.mkdirSync(dir);
    const lockfile = await this.#lockfile(testCase);
    const plain = await this.#play(testCase, lockfile, PLAIN);
    const reflink = await this.#play(testCase, lockfile, this.other);

    const compare = (index, run) => {
      const { found } = compareRuns(plain[index], run, sandbox.workDir);
      // Skip post-install tree-sharing assertions on steps plain npm rejected (exit !== 0),
      // because npm never modified node_modules on those steps.
      if (this.assertNoHardlinks && !this.control && plain[index].exit === 0) {
        const plainShared = sharedNodeModulesFiles(plain[index].tree);
        for (const [filePath, links] of sharedNodeModulesFiles(run.tree)) {
          if (plainShared.has(filePath)) continue;
          found.set(`hardlinks\0${filePath}`, {
            kind: 'hardlinks',
            text: `~ ${filePath}: unexpected hardlink (links=${links}) with NPM_REFLINK_HARDLINKS=0`,
          });
        }
      }
      return splitKnown({
        found,
        plain: plain[index],
        reflink: run,
        before: plain[index - 1],
        // The repeated run isn't in debug mode and doesn't say which path it took.
        path: installPath(reflink[index].stderr),
        workDir: sandbox.workDir,
        npmVersion: this.npmVersion,
        npmMajor: this.npmMajor,
        run: testCase.steps[index].run,
        history: testCase.steps.slice(0, index + 1).map((step, at) => ({ ...step, exit: plain[at].exit })),
        testCase,
      });
    };
    let repeated;
    let plainFlakes = 0;
    const steps = [];
    for (const [index, step] of testCase.steps.slice(0, Math.min(plain.length, reflink.length)).entries()) {
      const reason = inconclusive(plain[index], { plain: true });
      if (reason || plain[index].exit === 'timeout') {
        return { status: 'skipped', reason: `plain npm: ${reason ?? 'timeout'}`, steps, lockfile, plainFlakes };
      }
      const taken = installPath(reflink[index].stderr);
      const { unknown, known, diverged } = compare(index, reflink[index]);
      const code = /^npm (?:error|ERR!) code (\S+)$/m.exec(plain[index].stderr)?.[1];
      const result = { run: step.run, exit: plain[index].exit, ...(code && { code }), path: taken, known, differences: [], discarded: 0 };
      const diffKeys = new Map();
      steps.push(result);
      if (isLifecycleCase(testCase)) {
        result.lifecycle = { plain: plain[index].trace, other: reflink[index].trace };
        const checkRunner = !this.control && !this.isBaseline && FAST_PATHS.includes(taken.status);
        const difference = checkLifecycle(testCase.seed, plain[index], reflink[index], {
          requireNative: checkRunner && !step.npmScripts,
          requireNpm: checkRunner && step.npmScripts,
        });
        if (difference) {
          result.differences.push(difference);
          diffKeys.set('lifecycle\0', difference);
        }
      }
      if (taken.status === 'not-loaded' && !this.control) {
        const hookDiff = { kind: 'hook', text: 'the hook did not load', intermittent: false };
        result.differences.push(hookDiff);
        diffKeys.set('hook\0', hookDiff);
      }
      if (unknown.size > 0 && repeat) {
        repeated ??= {
          plain: await this.#play(testCase, lockfile, PLAIN, { again: true }),
          reflink: await this.#play(testCase, lockfile, this.other, { again: true }),
        };
      }
      // When npm deletes the project earlier in a repeated run, that run has no such step to compare.
      if (unknown.size > 0 && repeated?.plain[index] && repeated.reflink[index]) {
        const plainRepeat = this.plainDifferences(plain[index], repeated.plain, index);
        const reflinkRepeat = compare(index, repeated.reflink[index]).unknown;
        let settled = settle(unknown, plainRepeat, reflinkRepeat);
        const more = this.npmMajor === 10 && hasNestedBundle(testCase) ? NESTED_BUNDLE_REPEATS : 0;
        for (let i = 0; settled.differences.length > 0 && i < more; i += 1) {
          const runs = await this.#play(testCase, lockfile, PLAIN, { again: true, count: index + 1 });
          for (const [key, difference] of this.plainDifferences(plain[index], runs, index)) {
            plainRepeat.set(key, difference);
          }
          settled = settle(unknown, plainRepeat, reflinkRepeat);
        }
        for (const [key, difference] of unknown) {
          const debugOnly = !reflinkRepeat.has(key) && difference.text.startsWith('+ npm-reflink');
          if (plainRepeat.has(key)) {
            plainFlakes += 1;
          } else if (!debugOnly) {
            diffKeys.set(key, { ...difference, intermittent: !reflinkRepeat.has(key) });
          }
        }
        result.differences.push(...settled.differences);
        result.discarded = settled.discarded;
      } else {
        const intermittent = Boolean(repeated);
        for (const [key, difference] of unknown) {
          const entry = { ...difference, intermittent };
          result.differences.push(entry);
          diffKeys.set(key, entry);
        }
      }
      if (result.differences.length > 0) {
        return {
          status: 'different',
          steps,
          lockfile,
          plainFlakes,
          diffKeys,
          plainRuns: plain,
          workDir: sandbox.workDir,
        };
      }
      if (diverged || [...unknown.values()].some(changesFiles)) break;
    }
    return { status: 'identical', steps, lockfile, plainFlakes, plainRuns: plain, workDir: sandbox.workDir };
  }

  /** Deletes what the last case left behind. */
  async clean() {
    const { dir } = this.other;
    await this.sandbox.remove('project', 'npm', 'npm-again', dir, `${dir}-again`, 'tmp', 'logs');
    for (const name of ['tmp', 'logs']) fs.mkdirSync(path.join(this.sandbox.workDir, name));
  }
}
