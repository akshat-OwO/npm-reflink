import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { historicalCase, historicalProjects } from './history.mjs';

test('history preserves every original project and its npm release', () => {
  // Hash [npm, seed, original.json] from the twelve results archives in seed order.
  // When generation changes, retain the affected originals before updating the corpus.
  const projects = [...historicalProjects()].map(([seed, npm]) => [npm, seed, historicalCase(seed)]);
  assert.equal(projects.length, 89);
  const digest = createHash('sha256').update(JSON.stringify(projects)).digest('hex');
  assert.equal(digest, 'b77cef28a0942cb4cfafbb30f4c446e347a7d748b0b1bd4a0d81ca8e2d46619a');
});

test('selecting historical failures keeps the original npm even across releases', () => {
  const first = 'marked-repeat-52526957398.1-81';
  const second = '51154847432.1-198';
  assert.deepEqual([...historicalProjects([first, second, first])], [[first, '11.6.1'], [second, '10.9.11']]);
  assert.throws(() => historicalProjects([first, 'missing']), /no historical project 'missing'/);
});

test('history rejects conflicting npm and project choices before installing npm', () => {
  const runner = fileURLToPath(new URL('./run.mjs', import.meta.url));
  for (const option of [['--npm', 'latest'], ['--cases', '1'], ['--ci']]) {
    const { status, stderr } = spawnSync(process.execPath, [runner, '--history', ...option], { encoding: 'utf8' });
    assert.equal(status, 1, option.join(' '));
    assert.match(stderr, /--history sets its own projects and npm versions/);
  }
});
