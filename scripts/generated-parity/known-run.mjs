// Two made-up installs, and what the known differences explain between them. For the tests.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { compareRuns } from '../nightly-parity/compare.mjs';
import { splitKnown } from './known-issues.mjs';

export const WORK = '/work';

function install({ exit = 0, stdout = '\nadded 1 package in 2s\n', stderr = '', tree = '', packages = {}, hidden = '{}', trace } = {}) {
  const locks = { 'package-lock.json': JSON.stringify({ packages }), 'node_modules/.package-lock.json': hidden };
  const files = Object.entries(locks).map(([file, text]) => `f ${file} 0644 1 ${createHash('sha256').update(text).digest('hex')} links=1\n`);
  return { exit, stdout, stderr, trace, locks, tree: files.join('') + tree };
}

export function known(plain, reflink, { npmMajor = 11, npmVersion = `${npmMajor}.99.0`, status = 'done', reason = null, run = ['ci'], packages = {}, testCase = {}, before, history = [{ edits: [], run, exit: 0 }] } = {}) {
  const { found } = compareRuns(install(plain), install(reflink), WORK);
  assert.ok(found.size > 0, 'the case has a difference');
  const { unknown, known: names, diverged } = splitKnown({
    found,
    plain: install(plain),
    reflink: install(reflink),
    before: before && install(before),
    path: { status, reason },
    workDir: WORK,
    npmVersion,
    npmMajor,
    run,
    history,
    testCase: { packages, ...testCase },
  });
  return [names, unknown.size, diverged];
}
