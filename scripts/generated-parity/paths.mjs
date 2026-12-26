import { FAST_PATHS } from './summary.mjs';

export const CI_NPM = '11.21.3';
export const CI_PATHS = new Map([
  ['g-58', ['done', 'noop', 'fallback-after-resolve', 'fallback-after-resolve']],
  ['h-154', ['fallback', 'done', 'noop', 'done-after-resolve', 'done']],
  ['h-2', ['fallback', 'done', 'noop', 'done-after-resolve']],
  ['g-10', ['done', 'done-after-resolve', 'done', 'noop']],
  ['scripts-foreground', ['done']],
  ['scripts-required', ['done']],
]);

// A different Fast-Path is fine in differential mode. CI pins the exact sequence, including
// expected fallbacks, so changing the generator cannot silently remove coverage.
export function pathDifferences({ seed, steps, reason, status }, expected, { baseline = false } = {}) {
  const differences = [];
  // A real parity difference ends comparison early. Uncompared steps cannot explain it.
  const count = baseline ? Math.min(steps.length, expected.length)
    : status === 'different' ? steps.length : Math.max(steps.length, expected.length);
  for (let index = 0; index < count; index += 1) {
    const wanted = expected[index] ?? 'no step';
    const taken = steps[index]?.path;
    const actual = taken?.status ?? 'missing';
    if (actual === wanted) continue;
    if (baseline && (!FAST_PATHS.includes(wanted) || FAST_PATHS.includes(actual))) continue;
    const step = index + 1;
    differences.push({
      kind: 'path', step,
      text: `seed ${seed}, step ${step}: expected ${wanted}, actual ${actual}, reason: ${taken?.reason ?? reason ?? 'none'}`,
    });
  }
  return differences;
}
