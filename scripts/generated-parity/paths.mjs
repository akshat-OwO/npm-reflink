import { FAST_PATHS } from './summary.mjs';

export const CI_NPM = '11.21.3';
export const CI_PATHS = new Map([
  ['no-save', ['done', 'done-after-resolve', 'fallback-after-resolve']],
  ['g-58', ['done', 'noop', 'fallback-after-resolve', 'fallback-after-resolve']],
  ['h-154', ['fallback', 'done', 'noop', 'done-after-resolve', 'done']],
  ['h-2', ['fallback', 'done', 'noop', 'done-after-resolve']],
  ['g-10', ['done', 'done-after-resolve', 'done', 'noop']],
  ['bundle-workspace', ['done-after-resolve', 'noop']],
  ['shadowed-bundle', ['done-after-resolve', 'done', 'done-after-resolve']],
  ['undeclared-bundle', ['fallback', 'fallback']],
  ['linked-workspace-bin', ['done', 'done']],
  ['missing-bin', ['done', 'done', 'done']],
  ['scripts-shadowed-bundle', ['fallback-after-resolve', 'done', 'done']],
  ['scripts-linked-repeat', ['done', 'noop', 'noop']],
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

const RESOLVES_FROM = [11, 11, 0];

function comparedToFirstResolving(npm) {
  const [major, minor, patch] = npm.split('.').map((part) => Number.parseInt(part, 10));
  const [fromMajor, fromMinor, fromPatch] = RESOLVES_FROM;
  return major - fromMajor || minor - fromMinor || patch - fromPatch;
}

const removesLockfile = ({ edits }) => edits.some(({ remove }) => remove === 'package-lock.json');

/**
 * Installs of a resolver project that never got to the In-Process Resolver. Without it, every one of them
 * would still match npm, because npm did the work. `done` and `noop` need no resolver while the
 * lockfile is in date.
 */
export function resolverSkips({ steps: planned }, { seed, npm, steps }) {
  if (comparedToFirstResolving(npm) < 0) return [];
  return steps.flatMap(({ path: taken }, index) => {
    const needsNoResolver = ['done', 'noop'].includes(taken.status) && !removesLockfile(planned[index]);
    if (taken.resolver || needsNoResolver) return [];
    const step = index + 1;
    return [{
      kind: 'path', step,
      text: `seed ${seed}, step ${step}: the In-Process Resolver never ran, ${taken.status}, reason: ${taken.reason ?? 'none'}`,
    }];
  });
}
