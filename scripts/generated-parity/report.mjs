#!/usr/bin/env node
// Reports a scheduled run's failures as one GitHub issue.
//
// Usage: node scripts/generated-parity/report.mjs --results <results.json> --run-url <url>
//          [--issue update|print]
//
// Each night has other seeds, so a clean night doesn't prove that a bug is gone. This script opens
// and updates the issue, and leaves closing it to a person.

import fs from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { BOT, github, LABELS } from '../nightly-parity/report.mjs';
import { failures, groupFailures } from './summary.mjs';

const TITLE = 'Generated projects: npm-reflink differs from plain npm';
const STATE_START = '<!-- generated-parity-state ';
// GitHub rejects bodies over 65,536 characters.
const MAX_BODY = 60_000;

const kindOf = ([smallest]) => `npm ${smallest.npm.split('.')[0]} ${smallest.failure.signature.join('; ')}`;

export function renderIssue(groups, seen, runUrl) {
  const out = [
    '`npm ci` or `npm install` with npm-reflink ended differently from plain npm on these generated projects, or a known difference stopped. Plain npm gave the same result twice each time.',
    '',
    `This is what the last failing night found: ${runUrl}`,
    '',
    'Nothing closes this issue by itself, because every night has other projects. Reproduce each cause by hand and add it to `known-issues.mjs` and `known-cases.mjs` in `scripts/generated-parity/`. File an issue for it when npm-reflink installs something wrong, fails where npm succeeds, or changes a file people commit. Then close this one.',
  ];
  // An HTML comment ends at `-->`.
  const state = `${STATE_START}${JSON.stringify(seen).replaceAll('>', '\\u003e')} -->`;
  let length = out.join('\n').length + state.length;
  for (const [index, [smallest, ...others]] of groups.entries()) {
    const text = failures([smallest])[0].replaceAll('```', "'''");
    const more = others.length > 0 ? `\nSame kind of difference: ${others.map(({ seed }) => seed).join(', ')}.\n` : '';
    const section = `\n\`\`\`text\n${text}\n\`\`\`\n${more}`;
    length += section.length;
    if (length > MAX_BODY) {
      out.push('', `${groups.length - index} more kinds didn't fit. See the run's summary.`);
      break;
    }
    out.push(section);
  }
  return `${out.join('\n')}\n\n${state}\n`;
}

function parseState(body) {
  const start = body.indexOf(STATE_START);
  const end = body.indexOf(' -->', start);
  return end === -1 ? [] : JSON.parse(body.slice(start + STATE_START.length, end));
}

/** Opens or updates the issue. Returns what it did. */
export async function updateIssue(results, runUrl, api = github) {
  const groups = groupFailures(results);
  if (groups.length === 0) return 'no differences';
  const kinds = groups.map(kindOf);
  // Anyone can paste the state comment, so the author decides.
  const open = await api('GET', `/issues?state=open&per_page=100&creator=${encodeURIComponent(BOT)}`);
  const issue = open.find(
    ({ body, user, pull_request: pr }) => !pr && user?.login === BOT && body?.includes(STATE_START),
  );
  if (!issue) {
    const body = renderIssue(groups, kinds, runUrl);
    return `opened #${(await api('POST', '/issues', { title: TITLE, body, labels: LABELS })).number}`;
  }
  const before = parseState(issue.body);
  const added = kinds.filter((kind) => !before.includes(kind));
  const seen = [...new Set([...before, ...kinds])].slice(-200);
  await api('PATCH', `/issues/${issue.number}`, { body: renderIssue(groups, seen, runUrl) });
  if (added.length > 0) {
    // Editing the body notifies nobody.
    const list = added.slice(0, 30).map((kind) => `- ${kind.replaceAll('`', "'").slice(0, 300)}`);
    await api('POST', `/issues/${issue.number}/comments`, {
      body: `New kinds of difference:\n\n${list.join('\n')}\n\n${runUrl}`,
    });
  }
  return `updated #${issue.number}: ${added.length} new kinds`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      results: { type: 'string' },
      'run-url': { type: 'string', default: '(local run)' },
      issue: { type: 'string', default: 'print' },
    },
  });
  const results = JSON.parse(fs.readFileSync(values.results, 'utf8'));
  if (values.issue === 'update') {
    console.log(`Issue: ${await updateIssue(results, values['run-url'])}`);
  } else {
    const groups = groupFailures(results);
    console.log(groups.length > 0 ? renderIssue(groups, groups.map(kindOf), values['run-url']) : 'No issue.');
  }
}
