// Differential triage of generated-parity runs against a baseline npm-reflink binary.
// Classifies each differing seed into:
//   - new-regression: baseline matches plain npm (or fails differently), head differs consistently
//   - pre-existing:   baseline produces the same difference against plain npm
//   - npm-flake:      plain npm itself is non-deterministic across repeats
//   - known:          differences are explained by known-issues.mjs
//   - stopped:        a --known case no longer reproduces its known difference

import { compareRuns, inconclusive } from '../nightly-parity/compare.mjs';
import { hasStopped } from './known-cases.mjs';
import { classifyDifferences, failsLike, signatureOf } from './shrink.mjs';
import { pathDifferences } from './paths.mjs';
import { FAST_PATHS, nameOf } from './summary.mjs';

export const PLAIN_STABILITY_REPEATS = 2;

export const TRIAGE_VERDICTS = Object.freeze([
  'new-regression',
  'pre-existing',
  'npm-flake',
  'known',
]);

const normalizePort = (text) => text.replace(/http:\/\/127\.0\.0\.1:\d+/g, 'http://127.0.0.1:<port>');

const diffIdentity = ({ kind, text }) => `${kind}\0${normalizePort(text)}`;

function diffEntriesOf(result) {
  if (result.diffKeys instanceof Map) return [...result.diffKeys.entries()];
  const last = result.steps?.at(-1);
  return (last?.differences ?? []).map((diff) => [diffIdentity(diff), diff]);
}

/**
 * Classifies the shape of a difference on a key so plain-npm noise of one shape (such as
 * fluctuating file contents) never hides a head difference of another shape (such as a missing file).
 */
function diffChangeShape({ kind, text }) {
  if (kind === 'exit') return text;
  if (kind === 'stdout' || kind === 'stderr') return 'line';
  if (['package-lock', 'hidden-lockfile'].includes(kind) && text.includes(' -> ') && !/^[-+] /.test(text)) {
    if (text.endsWith(' -> (absent)')) return 'json-removed';
    if (text.includes(': (absent) -> ')) return 'json-added';
    return 'json-changed';
  }
  if (text.includes(': mode ')) return 'mode';
  if (text.includes(': symlink target ')) return 'symlink';
  if (text.includes(': contents differ ')) return 'contents';
  if (text.startsWith('- ') && text.includes('\n+ ')) return 'type-change';
  if (text.startsWith('- ')) return 'removed';
  if (text.startsWith('+ ')) return 'added';
  return text;
}

/** Whether an observed plain-npm fluctuation `noiseDiff` at the same key actually explains `headDiff`. */
export function noiseExplainsDiff(headDiff, noiseDiff) {
  if (!headDiff || !noiseDiff) return false;
  if (headDiff.kind !== noiseDiff.kind) return false;
  return diffChangeShape(headDiff) === diffChangeShape(noiseDiff);
}

function recordNoise(noise, found) {
  for (const [key, diff] of found) {
    const observed = noise.get(key);
    if (observed) observed.push(diff);
    else noise.set(key, [diff]);
  }
}

function noiseMatches(noise, key, headDiff) {
  const observed = noise.get(key);
  if (!observed) return false;
  return Array.isArray(observed)
    ? observed.some((diff) => noiseExplainsDiff(headDiff, diff))
    : noiseExplainsDiff(headDiff, observed);
}

/** Whether `baselineResult` reproduces every non-ignored difference in `headResult` on the same step. */
export function sameFailure(headResult, baselineResult, { plainNoise = new Map() } = {}) {
  if (headResult?.status !== 'different' || baselineResult?.status !== 'different') return false;
  if (headResult.steps.length !== baselineResult.steps.length) return false;
  const headDiffs = diffEntriesOf(headResult)
    .filter(([key, diff]) => !noiseMatches(plainNoise, key, diff))
    .map(([, diff]) => diff);
  const baselineDiffs = baselineResult.steps.at(-1)?.differences ?? [];
  if (headDiffs.length === 0 || baselineDiffs.length === 0) return false;
  const baselineSet = new Set(baselineDiffs.map(diffIdentity));
  return headDiffs.every((diff) => baselineSet.has(diffIdentity(diff)));
}

/**
 * Compares plain npm runs from two different sandboxes at `stepIndex`, normalizing the second
 * sandbox's `workDir` so path differences never look like plain-npm flakes.
 */
export function crossPlainDifferences(headRuns, headWorkDir, otherRuns, otherWorkDir, stepIndex) {
  if (!Array.isArray(headRuns) || !Array.isArray(otherRuns)) return new Map();
  const wasCutShort = (run) => !run || run.exit === 'timeout' || Boolean(inconclusive(run, { plain: true }));
  const headSlice = headRuns.slice(0, stepIndex + 1);
  const otherSlice = otherRuns.slice(0, stepIndex + 1);
  if (headSlice.length <= stepIndex || otherSlice.length <= stepIndex) return new Map();
  if (headSlice.some(wasCutShort) || otherSlice.some(wasCutShort)) return new Map();
  const headRun = headSlice[stepIndex];
  let otherRun = otherSlice[stepIndex];
  if (headWorkDir && otherWorkDir && headWorkDir !== otherWorkDir) {
    otherRun = {
      ...otherRun,
      stdout: otherRun.stdout.replaceAll(otherWorkDir, headWorkDir),
      stderr: otherRun.stderr.replaceAll(otherWorkDir, headWorkDir),
    };
  }
  return compareRuns(headRun, otherRun, headWorkDir ?? '').found;
}

const explainedByPlainNoise = (entries, noise) =>
  entries.length > 0 && entries.every(([key, diff]) => noiseMatches(noise, key, diff));

function headOnlySignatures(headResult, baselineResult, plainNoise) {
  if (baselineResult?.status !== 'different' || baselineResult.steps.length !== headResult.steps.length) {
    return [];
  }
  const baselineSet = new Set((baselineResult.steps.at(-1)?.differences ?? []).map(diffIdentity));
  const { run, path, differences } = headResult.steps.at(-1);
  const classify = classifyDifferences(differences);
  const novel = diffEntriesOf(headResult)
    .filter(([key, diff]) => !noiseMatches(plainNoise, key, diff) && !baselineSet.has(diffIdentity(diff)))
    .map(([, diff]) => `${run[0]} ${path.status}: ${classify(diff)}`);
  return [...new Set(novel)].sort();
}

/**
 * Replays `testCase` against `baselineRunner` (and verifies plain-npm stability when needed)
 * when head differs from plain npm or could have lost a Fast-Path step.
 */
export async function triageCase({
  testCase,
  headResult,
  headRunner,
  baselineRunner,
  control = false,
  plainStabilityRepeats = PLAIN_STABILITY_REPEATS,
}) {
  let baselineResult;
  if (headResult.status === 'different' || headResult.steps.some(({ path }) => !FAST_PATHS.includes(path.status))) {
    try {
      baselineResult = await baselineRunner.run(testCase);
    } finally {
      await baselineRunner.clean?.();
    }
    const paths = pathDifferences(
      { ...headResult, seed: testCase.seed },
      baselineResult.steps.map(({ path }) => path.status),
      { baseline: true },
    );
    if (paths.length > 0) {
      return {
        verdict: 'new-regression',
        baselineStatus: baselineResult.status,
        step: paths[0].step,
        signature: paths.map(({ text }) => text),
        detail: 'the baseline took the Fast-Path',
        paths,
      };
    }
  }
  if (headResult.status === 'skipped') {
    return { verdict: 'skipped', detail: headResult.reason ?? 'skipped' };
  }
  if (headResult.status === 'identical') {
    if (hasStopped(testCase, headResult) && !control) {
      return {
        verdict: 'stopped',
        known: testCase.known,
        detail: `${nameOf(testCase.known)} no longer differs`,
      };
    }
    const knownNames = [...new Set(headResult.steps.flatMap((step) => step.known ?? []))];
    if (knownNames.length > 0) {
      return {
        verdict: 'known',
        known: knownNames,
        detail: `matched known-issues.mjs: ${knownNames.map(nameOf).join(', ')}`,
      };
    }
    if ((headResult.plainFlakes ?? 0) > 0) {
      return {
        verdict: 'npm-flake',
        plainRepeats: 0,
        detail: 'plain npm disagreed with itself on repeat',
      };
    }
    return { verdict: 'identical' };
  }

  const stepIndex = headResult.steps.length - 1;
  const headEntries = diffEntriesOf(headResult);
  const headSignature = signatureOf(headResult);
  const plainNoise = new Map();
  recordNoise(
    plainNoise,
    crossPlainDifferences(
      headResult.plainRuns,
      headResult.workDir,
      baselineResult.plainRuns,
      baselineResult.workDir,
      stepIndex,
    ),
  );

  if (explainedByPlainNoise(headEntries, plainNoise)) {
    return {
      verdict: 'npm-flake',
      baselineStatus: baselineResult.status,
      plainRepeats: 0,
      signature: headSignature,
      step: headResult.steps.length,
      detail: 'plain npm disagreed between head and baseline runs',
    };
  }

  if (sameFailure(headResult, baselineResult, { plainNoise })) {
    return {
      verdict: 'pre-existing',
      baselineStatus: 'different',
      baselineStep: baselineResult.steps.length,
      baselineSignature: signatureOf(baselineResult),
      signature: headSignature,
      step: headResult.steps.length,
      plainRepeats: 0,
      detail: `baseline produced the same difference on step ${baselineResult.steps.length}`,
    };
  }

  let plainRepeats = 0;
  const headPlainAtStep = headResult.plainRuns?.[stepIndex];
  if (headPlainAtStep && typeof headRunner?.replayPlain === 'function') {
    for (let i = 0; i < plainStabilityRepeats; i += 1) {
      plainRepeats += 1;
      const runs = await headRunner.replayPlain(testCase, {
        lockfile: headResult.lockfile,
        count: stepIndex + 1,
      });
      const extra = headRunner.plainDifferences(headPlainAtStep, runs, stepIndex);
      recordNoise(plainNoise, extra);
      if (explainedByPlainNoise(headEntries, plainNoise)) {
        return {
          verdict: 'npm-flake',
          baselineStatus: baselineResult.status,
          plainRepeats,
          signature: headSignature,
          step: headResult.steps.length,
          detail: `plain npm disagreed on stability repeat ${plainRepeats}`,
        };
      }
      if (sameFailure(headResult, baselineResult, { plainNoise })) {
        return {
          verdict: 'pre-existing',
          baselineStatus: 'different',
          baselineStep: baselineResult.steps.length,
          baselineSignature: signatureOf(baselineResult),
          signature: headSignature,
          step: headResult.steps.length,
          plainRepeats,
          detail: `baseline produced the same non-flaky difference on step ${baselineResult.steps.length}`,
        };
      }
    }
  }

  const newSignatures = headOnlySignatures(headResult, baselineResult, plainNoise);
  const extra = baselineResult.status === 'different'
    ? {
        baselineStep: baselineResult.steps.length,
        baselineSignature: signatureOf(baselineResult),
        ...(newSignatures.length > 0 ? { newSignatures } : {}),
      }
    : {};
  const baselineSummary = baselineResult.status === 'identical'
    ? 'baseline matched plain npm'
    : baselineResult.status === 'different'
      ? `baseline differed differently on step ${baselineResult.steps.length}`
      : `baseline skipped (${baselineResult.reason ?? 'unknown'})`;
  const stability = plainRepeats > 0 ? `; plain npm stable across ${plainRepeats} extra repeats` : '';

  return {
    verdict: 'new-regression',
    baselineStatus: baselineResult.status,
    ...extra,
    signature: headSignature,
    step: headResult.steps.length,
    plainRepeats,
    detail: `${baselineSummary}${stability}`,
  };
}

/**
 * Verifies that a shrunk candidate still reproduces the failure and, in differential mode, still
 * triages as `new-regression` against the baseline binary.
 */
export async function verifyShrunkRegression({
  originalResult,
  candidateCase,
  candidateResult,
  headRunner,
  baselineRunner,
  shrinkKinds = [],
  requiredSignatures = [],
  control = false,
}) {
  if (!failsLike(originalResult, candidateResult, { shrinkKinds, requiredSignatures })) return false;
  if (!baselineRunner) return true;
  const shrunkTriage = await triageCase({
    testCase: candidateCase,
    headResult: candidateResult,
    headRunner,
    baselineRunner,
    control,
  });
  return shrunkTriage.verdict === 'new-regression' && !shrunkTriage.paths;
}

/** Grouped JSON summary of differential triage results. */
export function summarizeTriage(results) {
  const counts = {
    'new-regression': 0,
    'pre-existing': 0,
    'npm-flake': 0,
    known: 0,
    stopped: 0,
    identical: 0,
    skipped: 0,
  };
  const byVerdict = {
    'new-regression': [],
    'pre-existing': [],
    'npm-flake': [],
    known: [],
    stopped: [],
  };
  for (const entry of results) {
    const verdict = entry.triage?.verdict ?? (entry.status === 'skipped' ? 'skipped' : 'identical');
    counts[verdict] = (counts[verdict] ?? 0) + 1;
    if (verdict in byVerdict) {
      byVerdict[verdict].push({
        seed: entry.seed,
        npm: entry.npm,
        ...(entry.triage?.step !== undefined ? { step: entry.triage.step } : {}),
        ...(entry.triage?.signature ? { signature: entry.triage.signature } : {}),
        ...(entry.triage?.known !== undefined ? { known: entry.triage.known } : {}),
        ...(entry.triage?.detail ? { detail: entry.triage.detail } : {}),
      });
    }
  }
  return { counts, byVerdict };
}

/**
 * Process exit code for a run.
 * - Default mode: 1 if nothing was compared or any compared entry has a `failure`.
 * - Differential mode (`--baseline-bin`): 1 only if nothing was compared, a `new-regression` was
 *   found, or a `--known` case `stopped` reproducing.
 */
export function exitCodeFor(results, { differential = false } = {}) {
  const compared = results.filter(({ status }) => status !== 'skipped');
  if (compared.length === 0) return 1;
  if (differential) {
    return compared.some(({ status, triage }) => status === 'stopped' || triage?.verdict === 'new-regression')
      ? 1
      : 0;
  }
  return compared.some(({ failure }) => failure) ? 1 : 0;
}
