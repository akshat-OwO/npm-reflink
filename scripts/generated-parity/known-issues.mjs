// Differences that already have an open issue. A rule takes the differences between plain npm and
// npm-reflink after one step and returns the keys of those its issue explains. Keep each rule as
// narrow as its issue, and delete it in the pull request that fixes the issue.

import { normalizeOutput } from '../nightly-parity/compare.mjs';

function keysOf(found, ...kinds) {
  return [...found].filter(([, { kind }]) => kinds.includes(kind)).map(([key]) => key);
}

const RULES = [
  {
    // The Fast-Path prints npm's summary line without the audit and funding part.
    issue: 237,
    explains({ found, plain, reflink, workDir }) {
      const text = (run) => normalizeOutput(run.stdout, workDir).join('\n');
      const withoutSummary = text(plain)
        .replace(/, and audited \d+ packages? in /, ' in ')
        .replace(/, audited \d+ packages? in /, ' in ')
        .replace(/\n\d+ packages? (?:is|are) looking for funding\n {2}run `npm fund` for details\n/, '')
        .replace(/\nfound 0 vulnerabilities\n/, '');
      return withoutSummary === text(reflink) ? keysOf(found, 'stdout') : [];
    },
  },
];

/**
 * Splits differences into the unknown ones and the issues that explain the rest. `diverged` says that
 * a known one left other files behind, so later steps no longer start from the same project.
 */
export function splitKnown(context) {
  const unknown = new Map(context.found);
  const issues = [];
  let diverged = false;
  for (const { issue, explains } of RULES) {
    const keys = explains({ ...context, found: unknown });
    if (keys.length === 0) continue;
    issues.push(issue);
    for (const key of keys) {
      diverged ||= !['stdout', 'stderr'].includes(unknown.get(key).kind);
      unknown.delete(key);
    }
  }
  return { unknown, issues, diverged };
}
