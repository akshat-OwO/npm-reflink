// Text for people: one failure, and the summary of a run.

// `done-after-resolve` is an `npm install` that npm resolved and the Fast-Path installed. `noop` is one
// that found nothing to change. In both, npm-reflink did the install.
export const FAST_PATHS = ['done', 'done-after-resolve', 'noop'];

// Reasons "When the Fast-Path falls back to npm" in docs/platforms.md covers. The others are findings:
// a project should not fall back for a reason users can't look up.
const DOCUMENTED = [
  /^existing-tree(?:: |$)/,
  /^bundled-version-rejected: /,
  /^detached /,
  /^unsupported (?:install-strategy|config) /,
  /^manifest .* is out of sync with lockfile/,
  /^missing lockfile /,
  /^workspaces are out of sync with lockfile/,
  /^non-workspace link /,
  /^missing integrity for /,
  /^root `overrides` cannot be verified/,
  // Without prefetch from a mirror whose metadata names another host.
  { reason: /^cache-miss$/, only: ({ publicTarballs }) => publicTarballs },
];

export const isDocumented = (reason, entry) =>
  DOCUMENTED.some((known) => (known.reason ?? known).test(reason ?? '') && (known.only?.(entry) ?? true));

/** How text names a known difference. */
export const nameOf = (known) => (typeof known === 'number' ? `#${known}` : known);

const LINES = 12;

const HIGH_PRIORITY_KINDS = new Set(['exit', 'hook', 'hardlinks', 'lifecycle']);
const ERROR_LINE = /(?:^|[ +-])(?:npm (?:error|ERR!) code |\b(?:TypeError|ReferenceError|SyntaxError|RangeError|Error):|at \S+ \(|npm-reflink fast-path internal error:)/;
const MEDIUM_KINDS = new Set(['stderr', 'stdout']);
const LOW_KINDS = new Set(['package-lock', 'project-files', 'bin-links']);

function differencePriority({ kind, text }) {
  if (HIGH_PRIORITY_KINDS.has(kind)) return 0;
  if (kind === 'stderr' && ERROR_LINE.test(text)) return 1;
  if (MEDIUM_KINDS.has(kind)) return 2;
  if (LOW_KINDS.has(kind)) return 3;
  return 4;
}

/** Places high-signal failure lines ahead of repetitive tree and lockfile diffs, preserving relative order. */
export function prioritizeDifferences(differences) {
  return differences
    .map((difference, index) => ({ difference, index, rank: differencePriority(difference) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map(({ difference }) => difference);
}

function formatPath(taken) {
  if (!taken) return 'missing';
  return `${taken.status}${taken.reason ? `: ${taken.reason}` : ''}`;
}

export function replay({ seed, npm, assertNoHardlinks, triage }) {
  const args = [`node scripts/generated-parity/run.mjs --npm ${npm} --seed ${seed}`];
  if (assertNoHardlinks) args.push('--assert-no-hardlinks');
  if (triage?.paths?.length) args.push('--baseline-bin "$BASELINE_BIN"');
  return args.join(' ');
}

/** One text per failing result: the seed, the shrunk project and what differs. */
export function failures(results) {
  return results
    .filter(({ failure }) => failure)
    .map((entry) => {
      const { seed, npm, failure, triage } = entry;
      if (failure.stopped !== undefined) {
        return [
          `${seed}, npm ${npm}: ${nameOf(failure.stopped)} no longer differs`,
          `reproduce: ${replay(entry)}`,
          failure.description,
          'Check that it is gone, then delete its rule in known-issues.mjs, its case in known-cases.mjs and any row in docs/platforms.md.',
        ].join('\n');
      }
      const { path: taken, differences, differenceCount, step, description, original } = failure;
      const lines = prioritizeDifferences(differences)
        .slice(0, LINES)
        .map(({ kind, text, intermittent }) => {
          return `  [${kind}]${intermittent ? ' (intermittent)' : ''} ${text.split('\n').join('\n    ')}`;
        });
      if (differenceCount > lines.length) lines.push(`  ... and ${differenceCount - lines.length} more`);
      const prefix = triage?.verdict ? `[${triage.verdict}] ` : '';
      const originalLine = original
        ? `original: step ${original.step} (${formatPath(original.path)})${original.signature?.length ? ` [${original.signature.join('; ')}]` : ''}`
        : null;
      return [
        `${prefix}seed ${seed}, npm ${npm}: step ${step} differs (${formatPath(taken)})`,
        ...(originalLine ? [originalLine] : []),
        ...(triage?.detail ? [`triage: ${triage.detail}`] : []),
        `reproduce: ${replay(entry)}`,
        description,
        'differences, plain npm -> npm-reflink:',
        ...lines,
      ].join('\n');
    });
}

function tally(values) {
  const counts = new Map();
  for (const value of values) counts.set(value, (counts.get(value) ?? 0) + 1);
  return [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
}

const percent = (part, whole) => (whole === 0 ? '-' : `${Math.round((100 * part) / whole)}%`);

/** Failures with the same signature on the same npm major, the smallest first. */
export function groupFailures(results) {
  const groups = new Map();
  for (const result of results.filter(({ failure }) => failure)) {
    const key = `${result.npm.split('.')[0]}\0${result.failure.signature.join('\n')}`;
    groups.set(key, [...(groups.get(key) ?? []), result]);
  }
  return [...groups.values()].map((group) => group.sort((a, b) => a.failure.size - b.failure.size));
}

/** How the installs that plain npm finishes were done, by step and npm version. */
function pathTable(steps) {
  const out = ['| npm | Step | Installs | Fast-Path | Share | Other paths |', '| --- | --- | ---: | ---: | ---: | --- |'];
  const rows = new Map();
  for (const step of steps) rows.set(step.row, [...(rows.get(step.row) ?? []), step]);
  for (const [row, all] of [...rows].sort(([a], [b]) => (a < b ? -1 : 1))) {
    const fast = all.filter(({ path }) => FAST_PATHS.includes(path.status)).length;
    const others = tally(all.map(({ path }) => path.status).filter((status) => !FAST_PATHS.includes(status)));
    out.push(`| ${row} | ${all.length} | ${fast} | ${percent(fast, all.length)} | ${others.map(([status, n]) => `${status} ${n}`).join(', ')} |`);
  }
  return out;
}

/** What the In-Process Resolver did, by npm version and the way plain npm ends. */
function resolverTable(steps) {
  const asked = steps.filter(({ path }) => path.resolver);
  if (asked.length === 0) return [];
  const rows = tally(asked.map(({ npm, exit, code, path }) => {
    const outcome = path.resolver.replace(/`[^`]*`/g, '`...`').replace(/\d+/g, 'N').replaceAll('|', '\\|');
    return `${npm} | ${exit === 0 ? 'succeeds' : (code ?? 'fails')} | ${outcome.slice(0, 140)} | ${path.status}`;
  }));
  return ['', '| npm | Plain npm | In-Process Resolver | Path | Installs |', '| --- | --- | --- | --- | ---: |', ...rows.map(([row, n]) => `| ${row} | ${n} |`)];
}

const TRIAGE_ROWS = ['new-regression', 'pre-existing', 'npm-flake', 'known'];

function triageTable(results) {
  const byVerdict = new Map();
  for (const entry of results) {
    const verdict = entry.triage?.verdict;
    if (!verdict || verdict === 'identical' || verdict === 'skipped') continue;
    byVerdict.set(verdict, [...(byVerdict.get(verdict) ?? []), entry]);
  }
  const rows = [...TRIAGE_ROWS, ...(byVerdict.has('stopped') ? ['stopped'] : [])];
  const out = ['', '### Differential triage', '', '| Classification | Count | Seeds |', '| --- | ---: | --- |'];
  for (const verdict of rows) {
    const entries = byVerdict.get(verdict) ?? [];
    const shown = entries.slice(0, 10).map(({ seed, npm }) => `\`${seed}\` (npm ${npm})`);
    if (entries.length > shown.length) shown.push(`+${entries.length - shown.length} more`);
    out.push(`| \`${verdict}\` | ${entries.length} | ${shown.length > 0 ? shown.join(', ') : '-'} |`);
  }
  return out;
}

export function renderSummary(results, { differential = false } = {}) {
  const of = (status) => results.filter((result) => result.status === status).length;
  const isDifferential = differential || results.some(({ triage }) => triage !== undefined);
  // The known cases are there to differ, so they say nothing about the Fast-Path's share.
  const generated = results.filter(({ known }) => known === undefined);
  const steps = generated.flatMap(({ npm, publicTarballs, steps: all }) =>
    all.map((step, index) => ({ ...step, npm, publicTarballs, row: `${npm} | ${index === 0 ? `cold ${step.run[0]}` : step.run[0]}` })),
  );
  const installed = steps.filter(({ exit }) => exit === 0);
  const fast = installed.filter(({ path }) => FAST_PATHS.includes(path.status)).length;
  const out = [
    '## Parity on generated projects',
    '',
    `${results.length} projects: **${of('identical')} identical, ${of('different')} different, ${of('skipped')} skipped**.`,
    ...(results.length > generated.length
      ? ['', `Of these, ${results.length - generated.length} check a known difference. **${of('stopped')}** no longer differ.`]
      : []),
    ...(isDifferential ? triageTable(results) : []),
    '',
    `The Fast-Path did ${fast} of the ${installed.length} installs that succeed with plain npm (${percent(fast, installed.length)}). In ${steps.length - installed.length} more steps, plain npm fails, and npm-reflink has to fail the same way.`,
    '',
    ...pathTable(installed),
    ...resolverTable(steps),
  ];
  const reasons = tally(
    installed
      .filter(({ path }) => !FAST_PATHS.includes(path.status))
      .map(({ path, publicTarballs }) => {
        const reason = (path.reason ?? 'none')
          .replace(/`[^`]*`/g, '`...`')
          .replace(/\bnode_modules\/\S+/g, '...')
          .replace(/\d+/g, 'N')
          .replaceAll('|', '\\|');
        return `${reason.slice(0, 140)} | ${isDocumented(path.reason, { publicTarballs }) ? 'yes' : '**no**'}`;
      }),
  );
  if (reasons.length > 0) {
    out.push('', '| Why npm did the install | In docs/platforms.md | Installs |', '| --- | --- | ---: |');
    for (const [reason, n] of reasons.slice(0, 25)) out.push(`| ${reason} | ${n} |`);
  }
  const known = tally(steps.flatMap((step) => step.known));
  if (known.length > 0) {
    out.push('', `Known differences, in steps: ${known.map(([name, n]) => `${nameOf(name)} ${n}`).join(', ')}.`);
  }
  for (const [smallest, ...others] of groupFailures(results)) {
    out.push('', '```text', ...failures([smallest]).map((text) => text.replaceAll('```', "'''")), '```');
    if (others.length > 0) out.push('', `Same kind of difference: ${others.map(({ seed }) => seed).join(', ')}.`);
  }
  return `${out.join('\n')}\n`;
}
