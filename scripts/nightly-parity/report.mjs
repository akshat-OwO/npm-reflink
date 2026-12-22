#!/usr/bin/env node
// Turns the results of a nightly parity run into a Markdown summary and one GitHub issue.
//
// Usage: node scripts/nightly-parity/report.mjs --results <dir> [--project <id|trait>]
//          [--run-url <url>] [--issue update|print]
//
//   --results <dir>  Searched recursively for the project files run.mjs writes.
//   --project        The filter the run used, to notice projects without a result.
//   --issue update   Open, update or close the issue. Needs GITHUB_TOKEN and GITHUB_REPOSITORY.
//   --issue print    Print the issue a run without earlier state would open.
//
// The summary goes to stdout. Exits 1 when an install differs or a project has no result.
//
// Results hold text from third-party projects. This script only reads it as data: repository names,
// commits and paths come from corpus.json, and everything else is quoted before it is published.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { readCorpus, selectProjects } from './corpus.mjs';
import { ROTATION } from './plan.mjs';

const ISSUE_TITLE = 'Nightly project parity: npm-reflink differs from plain npm';
export const LABELS = ['bug', 'needs-triage'];
export const BOT = 'github-actions[bot]';
const STATE_START = '<!-- nightly-parity-state ';
// GitHub rejects bodies over 65,536 characters.
const MAX_BODY = 65_000;
const LINES_PER_PROJECT = 5;

/** Reads project files. Entries that aren't a corpus project are ignored. */
export function readResults(dir, projects) {
  const byId = new Map(projects.map((project) => [project.id, project]));
  const results = [];
  for (const name of fs.readdirSync(dir, { recursive: true }).sort()) {
    if (!name.endsWith('.json')) continue;
    const result = JSON.parse(fs.readFileSync(path.join(dir, name), 'utf8'));
    const project = byId.get(result.id);
    if (project && result.commit === project.commit) results.push({ ...result, ...project });
  }
  return results;
}

/** One printable line of at most `max` characters. */
function oneLine(text, max = 240) {
  const line = String(text)
    .replace(/\s*\n\s*/g, ' | ')
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2066-\u2069]/g, '');
  return line.length > max ? `${line.slice(0, max - 3)}...` : line;
}

/** Inline code that is safe in a table cell. */
function code(text, max) {
  return `\`${oneLine(text, max).replaceAll('`', "'").replaceAll('|', '\\|')}\``;
}

/** One line that can't end a code fence. */
function quoted(text) {
  return oneLine(text).replaceAll('```', "'''");
}

function fence(lines) {
  return ['```text', ...lines.map(quoted), '```'];
}

function link({ repo, commit, path: folder, id }) {
  return `[${id}](https://github.com/${repo}/tree/${commit}${folder ? `/${folder}` : ''})`;
}

function tally(values) {
  const counts = new Map();
  for (const value of values) counts.set(value, (counts.get(value) ?? 0) + 1);
  return [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
}

/** Fallback reasons without the parts that name one project, so equal causes add up. */
function reasonGroup(reason) {
  return reason
    .replace(/`[^`]*`/g, '`...`')
    .replace(/\bnode_modules\/\S+/g, '...')
    .replace(/\d+/g, 'N')
    .replace(/:.*$/, '');
}

function differenceLines(scenarios) {
  const lines = [];
  for (const { scenario, differences = [], differenceCount } of scenarios) {
    for (const { kind, text, intermittent } of differences.slice(0, LINES_PER_PROJECT)) {
      lines.push(`${scenario} [${kind}]${intermittent ? ' (intermittent)' : ''} ${text}`);
    }
    const more = (differenceCount ?? 0) - Math.min(differences.length, LINES_PER_PROJECT);
    if (more > 0) lines.push(`${scenario} ... and ${more} more`);
  }
  return lines;
}

function reproduce({ id, npm }) {
  return `node scripts/nightly-parity/run.mjs --npm ${npm} --project ${id}`;
}

export function renderSummary(results, missing) {
  const scenarios = results.flatMap((result) => result.scenarios.map((s) => ({ ...s, result })));
  const compared = scenarios.filter(({ status }) => status !== 'skipped');
  const of = (status) => results.filter((result) => result.status === status);
  const out = ['## Nightly project parity', ''];
  const versions = tally(results.map(({ versions: v }) => `npm ${v.npm}, Node ${v.node}`));
  out.push(
    `${results.length} projects: **${of('identical').length} identical, ${of('different').length} different, ${of('skipped').length} skipped**, ${missing.length} without a result.`,
    '',
    ...versions.map(([version, n]) => `- ${version}: ${n} projects`),
    '',
    '### Path each npm-reflink install took',
    '',
    '| Install | Path | Installs |',
    '| --- | --- | ---: |',
  );
  for (const [key, n] of tally(compared.map((s) => `${s.scenario}\0${s.path.status}`))) {
    const [scenario, status] = key.split('\0');
    out.push(`| ${code(scenario)} | ${code(status)} | ${n} |`);
  }
  const fallbacks = compared.filter((s) => ['fallback', 'fallback-after-resolve', 'error'].includes(s.path.status));
  if (fallbacks.length > 0) {
    out.push('', '### Fallback reasons', '', '| Reason | Installs | Example |', '| --- | ---: | --- |');
    for (const [reason, n] of tally(fallbacks.map((s) => reasonGroup(s.path.reason ?? 'none')))) {
      const example = fallbacks.find((s) => reasonGroup(s.path.reason ?? 'none') === reason);
      out.push(`| ${code(reason, 160)} | ${n} | ${example.result.id} |`);
    }
  }
  if (of('different').length > 0) {
    out.push('', '### Differences');
    for (const result of of('different')) {
      const lines = differenceLines(result.scenarios);
      const command = reproduce({ id: result.id, npm: result.versions.npm });
      out.push('', `**${link(result)}** with npm ${code(result.versions.npm)}`, '');
      out.push(...fence(lines), '', ...fence([command]));
    }
  }
  const skipped = scenarios.filter(({ status }) => status === 'skipped');
  if (skipped.length + missing.length > 0) {
    out.push('', '### Not compared', '', '| Project | Install | Reason |', '| --- | --- | --- |');
    for (const { result, scenario, reason } of skipped) {
      out.push(`| ${link(result)} | ${code(scenario)} | ${code(reason, 200)} |`);
    }
    for (const project of missing) out.push(`| ${link(project)} | all | the job wrote no result |`);
  }
  return `${out.join('\n')}\n`;
}

const shortSha = (commit) => commit.slice(0, 7);
const npmMajor = (npm) => npm.split('.')[0];
const keyOf = ({ id, npm }) => `${id} npm ${npmMajor(npm)}`;

/**
 * The open differences after a full night. A night tests each project with one npm, so a difference
 * stays open until the same project and npm major match again. A skipped project proves nothing.
 */
export function mergeState(previous, results, corpus, now) {
  const commits = new Map(corpus.map(({ id, commit }) => [id, shortSha(commit)]));
  const newest = Math.max(0, ...results.map(({ versions }) => Number(npmMajor(versions.npm))));
  // `latest` has moved past this major, and the rotation doesn't name it.
  const retired = (npm) => Number(npmMajor(npm)) < newest && !ROTATION.includes(npmMajor(npm));
  const state = new Map();
  for (const entry of previous) {
    // An entry nothing will test again would stay open forever.
    if (commits.get(entry.id) === entry.commit && !retired(entry.npm)) state.set(keyOf(entry), entry);
  }
  for (const { id, commit, versions, status, scenarios } of results) {
    const entry = { id, commit: shortSha(commit), npm: versions.npm };
    if (status === 'identical') {
      state.delete(keyOf(entry));
    } else if (status === 'different') {
      const since = state.get(keyOf(entry))?.since ?? now;
      const lines = differenceLines(scenarios).map(quoted);
      state.set(keyOf(entry), { ...entry, since, seen: now, lines });
    }
  }
  const before = new Set(previous.map(keyOf));
  return {
    state: [...state.values()].sort((a, b) => (keyOf(a) < keyOf(b) ? -1 : 1)),
    added: [...state.keys()].filter((key) => !before.has(key)).sort(),
    gone: [...before].filter((key) => !state.has(key)).sort(),
  };
}

/**
 * What the next night reads: every open difference in a compact form, and the lines of the first
 * `detailed` ones.
 */
function encodeState(state, detailed) {
  const open = {};
  for (const { npm, id, commit, since, seen } of state) {
    (open[npm] ??= {})[id] = [commit, since, seen].join(' ').replaceAll('-', '');
  }
  const lines = Object.fromEntries(state.slice(0, detailed).map((e) => [keyOf(e), e.lines]));
  // An HTML comment ends at `-->`, so the JSON must not contain it.
  return JSON.stringify({ open, lines }).replace(/[<>]/g, (c) =>
    c === '<' ? '\\u003c' : '\\u003e',
  );
}

/** The state an issue body carries. Throws when someone's edit broke it. */
export function parseState(body) {
  // The last one: a project's output above it can hold the same text. The JSON escapes `<`.
  const start = body.lastIndexOf(STATE_START);
  const end = body.indexOf(' -->', start);
  if (start === -1 || end === -1) throw new Error('the issue has no state comment');
  const { open, lines } = JSON.parse(body.slice(start + STATE_START.length, end));
  const date = (text) => text.replace(/^(\d{4})(\d\d)(\d\d)$/, '$1-$2-$3');
  return Object.entries(open).flatMap(([npm, projects]) =>
    Object.entries(projects).map(([id, text]) => {
      const [commit, since, seen] = text.split(' ');
      const entry = { id, commit, npm, since: date(since), seen: date(seen) };
      return { ...entry, lines: lines[keyOf(entry)] ?? [] };
    }),
  );
}

/**
 * The issue body. When it gets too long, it drops the lines of the last projects first and then
 * their rows, but the state always names every open difference.
 */
export function renderIssue(state, corpus, runUrl) {
  const projects = new Map(corpus.map((project) => [project.id, project]));
  const render = (listed, detailed) => {
    const out = [
      '`npm ci` or `npm install` with npm-reflink ended differently from plain npm on these public projects. Plain npm gave the same result twice each time.',
      '',
      `The nightly parity workflow keeps this list up to date and closes the issue when it is empty. Last run: ${runUrl}`,
      '',
      'Lines read `plain npm -> npm-reflink`, or `-` for what only plain npm has and `+` for what only npm-reflink has. An intermittent difference was gone when npm-reflink ran again. The run has the full differences and output as artifacts.',
      '',
      '| Project | npm | Since | Last seen |',
      '| --- | --- | --- | --- |',
    ];
    for (const { id, npm, since, seen } of state.slice(0, listed)) {
      out.push(`| ${link(projects.get(id))} | ${code(npm)} | ${since} | ${seen} |`);
    }
    if (listed < state.length) {
      out.push('', `${state.length - listed} more didn't fit. See the summaries of the last runs.`);
    }
    for (const entry of state.slice(0, detailed)) {
      if (entry.lines.length === 0) continue;
      out.push('', `### ${entry.id}, npm ${oneLine(entry.npm, 30)}`, '');
      out.push(...fence(entry.lines), '', ...fence([reproduce(entry)]));
    }
    return `${out.join('\n')}\n\n${STATE_START}${encodeState(state, detailed)} -->\n`;
  };
  const most = (fits) => {
    let [low, high] = [0, state.length];
    while (low < high) {
      const middle = Math.ceil((low + high) / 2);
      if (fits(middle)) low = middle;
      else high = middle - 1;
    }
    return low;
  };
  const listed = most((n) => render(n, 0).length <= MAX_BODY);
  const detailed = most((n) => render(listed, n).length <= MAX_BODY);
  return render(listed, detailed);
}

export async function github(method, route, body) {
  const base = process.env.GITHUB_API_URL ?? 'https://api.github.com';
  const response = await fetch(`${base}/repos/${process.env.GITHUB_REPOSITORY}${route}`, {
    method,
    headers: {
      accept: 'application/vnd.github+json',
      authorization: `Bearer ${process.env.GITHUB_TOKEN}`,
      'content-type': 'application/json',
      'user-agent': 'npm-reflink-nightly-parity',
    },
    body: body && JSON.stringify(body),
  });
  if (!response.ok) {
    throw new Error(`${method} ${route}: ${response.status} ${await response.text()}`);
  }
  return response.json();
}

/** Opens, updates or closes the one issue. Returns what it did. */
export async function updateIssue(results, corpus, runUrl, now, api = github) {
  // Anyone can paste the state comment, so the author decides.
  const open = await api(
    'GET',
    `/issues?state=open&per_page=100&creator=${encodeURIComponent(BOT)}`,
  );
  const issue = open.find(
    ({ body, user, pull_request: pr }) => !pr && user?.login === BOT && body?.includes(STATE_START),
  );
  const { state, added, gone } = mergeState(issue ? parseState(issue.body) : [], results, corpus, now);
  if (!issue) {
    if (state.length === 0) return 'no differences and no open issue';
    const body = renderIssue(state, corpus, runUrl);
    const created = await api('POST', '/issues', { title: ISSUE_TITLE, body, labels: LABELS });
    return `opened #${created.number}`;
  }
  const route = `/issues/${issue.number}`;
  if (added.length + gone.length > 0) {
    // Editing the body notifies nobody, so say what changed.
    const list = (title, keys) => (keys.length > 0 ? [`${title}:`, '', ...keys.slice(0, 50).map((k) => `- ${k}`), ''] : []);
    const lines = [...list('New differences', added), ...list('No longer listed', gone)];
    const more = Math.max(added.length - 50, 0) + Math.max(gone.length - 50, 0);
    if (more > 0) lines.push(`And ${more} more.`, '');
    await api('POST', `${route}/comments`, { body: `${lines.join('\n')}\n${runUrl}` });
  }
  if (state.length === 0) {
    await api('PATCH', route, { state: 'closed', state_reason: 'completed' });
    return `closed #${issue.number}`;
  }
  await api('PATCH', route, { body: renderIssue(state, corpus, runUrl) });
  return `updated #${issue.number}: ${added.length} new, ${gone.length} gone`;
}

async function main() {
  const { values } = parseArgs({
    options: {
      results: { type: 'string' },
      project: { type: 'string', default: '' },
      'run-url': { type: 'string', default: '(local run)' },
      issue: { type: 'string' },
    },
  });
  if (!values.results) throw new Error('--results is required');
  const corpus = readCorpus();
  const selected = selectProjects(corpus, values.project);
  const results = readResults(values.results, selected);
  const reported = new Set(results.map(({ id }) => id));
  const missing = selected.filter(({ id }) => !reported.has(id));
  process.stdout.write(renderSummary(results, missing));

  const now = new Date().toISOString().slice(0, 10);
  if (values.issue === 'update') {
    console.error(`Issue: ${await updateIssue(results, corpus, values['run-url'], now)}`);
  } else if (values.issue === 'print') {
    const { state } = mergeState([], results, corpus, now);
    console.error(state.length > 0 ? renderIssue(state, corpus, values['run-url']) : 'No issue.');
  }
  const failed = missing.length > 0 || results.some(({ status }) => status === 'different');
  return failed || results.every(({ status }) => status === 'skipped') ? 1 : 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exitCode = await main();
