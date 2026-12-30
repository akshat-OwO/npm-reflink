// What counts as a parity difference between two npm runs of one project, and what is noise.
//
// A run is what run.mjs records about one npm process:
//   { exit, stdout, stderr, tree, locks, keptYarnLock }
// `exit` is a number, a signal name or `timeout`. `tree` is tree-manifest.cjs output for the whole
// checkout. `locks` maps lockfile paths in that checkout to their text. `keptYarnLock` is the path of
// the yarn.lock next to them when the run left it unchanged.

import { createRequire } from 'node:module';

const { compareTrees } = createRequire(import.meta.url)('../e2e/compare-trees.cjs');

const HOOK_PREFIX = '[npm-reflink]';
// Debug mode prints this on every filesystem without copy-on-write clones. `settle` would discard it
// too, but only after running both sides again.
const DEBUG_NOTICE = 'npm-reflink: copy-on-write fallback for devices ';

// npm-reflink says that it leaves the project's yarn.lock as it is, where npm updates it
// (docs/platforms.md, "Other limitations").
const YARN_LOCK_WARNING =
  'npm warn npm-reflink found yarn.lock. Updating it is not supported, so it was left as it is';

// npm ended without a verdict on the project: the network or the registry failed, or npm crashed.
// Anything else npm rejects, such as ERESOLVE or E404, is a result to compare.
const INCONCLUSIVE = [
  /^npm (?:error|ERR!) code (E429|E5\d\d|ECONNRESET|ECONNREFUSED|ECONNABORTED|ETIMEDOUT|ESOCKETTIMEDOUT|ENOTFOUND|EAI_AGAIN|EPIPE|EHOSTUNREACH|ENETUNREACH|ERR_SOCKET_TIMEOUT|ERR_STREAM_PREMATURE_CLOSE|EIDLETIMEOUT|ECONNECTIONTIMEOUT|ERESPONSETIMEOUT|ETRANSFERTIMEOUT)\b/m,
  /\b(Could not resolve host|The requested URL returned error: (?:429|5\d\d)|RPC failed|early EOF|the remote end hung up unexpectedly|Connection (?:reset|refused|timed out))\b/,
  // What npm prints for a request that got no response, whatever the error code.
  /\b(request to \S+ failed), reason: /,
  /\b(Exit handler never called)\b/,
];

// npm can still exit 0 after this one: it drops an optional package it couldn't write, and
// npm-reflink falls back.
export const DISK_FULL = /\b(ENOSPC|EDQUOT|No space left on device|Disk quota exceeded)\b/i;

/**
 * Why a run says nothing about the project, or null when it does. `plain` is for the runs that serve
 * as the reference: one that was killed left half a tree. A killed npm-reflink run is a finding.
 */
export function inconclusive(run, { plain = false } = {}) {
  const full = DISK_FULL.exec(run.stderr);
  if (full) return full[1];
  if (run.exit === 0) return null;
  for (const pattern of INCONCLUSIVE) {
    const match = pattern.exec(run.stderr);
    if (match) return match[1];
  }
  if (plain && typeof run.exit === 'string' && run.exit !== 'timeout') return `killed by ${run.exit}`;
  return null;
}

// npm packs folders and extracts tarballs concurrently. In 12 identical npm 11 ci runs, the
// gitignore-fallback warning came before the deprecation 11 times and after it once.
// npm checks engines in the order concurrent reads added the workspaces. Keep each engine
// warning intact and only sort neighbouring warnings in the same group.
const UNORDERED = [
  { line: /^npm warn (?:deprecated(?: |$)|gitignore-fallback |tar )/, first: /^/ },
  { line: /^npm warn EBADENGINE /, first: /^npm warn EBADENGINE Unsupported engine/ },
];

function sortUnordered(lines) {
  const out = [];
  for (let start = 0; start < lines.length; ) {
    const kind = UNORDERED.find(({ line }) => line.test(lines[start]));
    if (!kind) {
      out.push(lines[start]);
      start += 1;
      continue;
    }
    const warnings = [];
    for (; start < lines.length && kind.line.test(lines[start]); start += 1) {
      if (warnings.length === 0 || kind.first.test(lines[start])) warnings.push([]);
      warnings.at(-1).push(lines[start]);
    }
    out.push(...warnings.map((warning) => warning.join('\n')).sort().flatMap((text) => text.split('\n')));
  }
  return out;
}

/** npm's own output lines, without the hook's debug lines and what differs between any two runs. */
export function normalizeOutput(text, workDir, stream = 'stderr') {
  const lines = text
    .split('\n')
    .filter((line) => !line.startsWith(HOOK_PREFIX) && !line.startsWith(DEBUG_NOTICE))
    .map((line) =>
      line
        .replaceAll(workDir, '<work>')
        .replace(/<work>\/(?:npm|reflink)(?:-again)?\/cache/g, '<cache>')
        .replace(/_logs\/[\w.-]+-(debug-\d+\.log|eresolve-report\.txt)/g, '_logs/<time>-$1')
        .replace(/ with a date before .+$/, ' with a date before <time>')
        .replace(/_cacache\/tmp\/[\w.-]+/g, '_cacache/tmp/<tmp>')
        .replace(/ in \d+(?:\.\d+)?(?:ms|s|m|h)$/, ' in <time>'),
    );
  return stream === 'stderr' ? sortUnordered(lines) : lines;
}

// The hook gave up and left the install to npm: before npm started, or after npm resolved the tree.
// The lines that list further reasons are not another attempt.
const GAVE_UP = / hook (post-resolve fast-path: )?fallback: (?! {2}- |\d+ reasons in all )(.*)$/;
const CRASHED = /^(?:fast-path exited with status|terminated by signal) /;

/** What the hook did, from its NPM_REFLINK_DEBUG lines. */
export function installPath(stderr) {
  const lines = stderr.split('\n').filter((line) => line.startsWith(HOOK_PREFIX));
  if (lines.length === 0) return { status: 'not-loaded' };
  let status = 'none';
  let resolvedByNpm = false;
  let reason = null;
  let extract = null;
  let resolver;
  for (const line of lines) {
    const resolved = /in-process resolver: (.*) time=[\d.]+ms$/.exec(line);
    if (resolved) resolver = resolved[1];

    const answer = /fast-path status=([a-z_-]+)/.exec(line);
    if (answer) {
      status = answer[1];
      resolvedByNpm ||= status === 'fallback';
      reason ??= /status=fallback reason="((?:[^"\\]|\\.)*)"/.exec(line)?.[1] ?? null;
    }
    const gaveUp = GAVE_UP.exec(line);
    if (gaveUp) {
      const [, afterResolve, text] = gaveUp;
      const why = text.replace(/^status=fallback reason=/, '');
      status = afterResolve ? 'fallback-after-resolve' : 'fallback';
      if (CRASHED.test(why)) status = 'error';
      resolvedByNpm = true;
      // Why npm had to resolve the tree says nothing about why the second attempt failed.
      reason = afterResolve ? why : (reason ?? why);
    }
    const counts = /extract hook: hits=(\d+).*? misses=(\d+)/.exec(line);
    if (counts) extract = { hits: Number(counts[1]), misses: Number(counts[2]) };
  }
  if (status === 'error') reason = /fast-path internal error: (.*)/.exec(stderr)?.[1] ?? reason;
  // `npm install` that npm resolved first: a fallback, then the Fast-Path installs npm's tree.
  if (status === 'done' && resolvedByNpm) status = 'done-after-resolve';
  return { status, reason, extract, ...(resolver && { resolver }) };
}

function show(value) {
  const text = JSON.stringify(value);
  if (text === undefined) return '(absent)';
  return text.length > 160 ? `${text.slice(0, 157)}...` : text;
}

function jsonDifferences(a, b, at, out) {
  const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
  if (isObject(a) && isObject(b)) {
    for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
      jsonDifferences(a[key], b[key], `${at}[${JSON.stringify(key)}]`, out);
    }
  } else if (JSON.stringify(a) !== JSON.stringify(b)) {
    out.push({ at, text: `${at}: ${show(a)} -> ${show(b)}` });
  }
}

function lockDifferences(path, a, b) {
  const out = [];
  try {
    jsonDifferences(JSON.parse(a), JSON.parse(b), '', out);
  } catch {
    return [{ at: '', text: `${path}: contents differ` }];
  }
  if (out.length === 0) out.push({ at: '', text: 'same JSON, different key order or formatting' });
  return out.map(({ at, text }) => ({ at, text: `${path}: ${text}` }));
}

function treeKind(path) {
  if (/(?:^|\/)node_modules\/\.package-lock\.json$/.test(path)) return 'hidden-lockfile';
  if (/(?:^|\/)package-lock\.json$/.test(path) && !/(?:^|\/)node_modules\//.test(path)) {
    return 'package-lock';
  }
  if (/(?:^|\/)node_modules\/\.bin(?:\/|$)/.test(path)) return 'bin-links';
  if (/(?:^|\/)node_modules(?:\/|$)/.test(path)) return 'node_modules';
  return 'project-files';
}

function count(lines) {
  const counts = new Map();
  for (const line of lines) counts.set(line, (counts.get(line) ?? 0) + 1);
  return counts;
}

function outputDifferences(stream, a, b, add) {
  const before = count(a);
  const after = count(b);
  let same = true;
  for (const line of new Set([...a, ...b])) {
    const delta = (after.get(line) ?? 0) - (before.get(line) ?? 0);
    if (delta === 0) continue;
    same = false;
    const sign = delta < 0 ? '-' : '+';
    const times = Math.abs(delta) > 1 ? ` (${Math.abs(delta)} times)` : '';
    add(stream, `${sign}${line}`, `${sign} ${line}${times}`);
  }
  const at = same ? a.findIndex((line, i) => line !== b[i]) : -1;
  if (at !== -1) {
    add(stream, 'order', `same lines, other order from line ${at + 1}: ${show(a[at])} -> ${show(b[at])}`);
  }
}

/**
 * Every difference from run `a` to run `b`, as a Map from a key that names what differs to
 * `{ kind, text }`. Two comparisons that share a key disagree about the same thing.
 */
export function compareRuns(a, b, workDir) {
  const found = new Map();
  const add = (kind, key, text) => found.set(`${kind}\0${key}`, { kind, text });

  if (a.exit !== b.exit) add('exit', '', `exit ${a.exit} -> ${b.exit}`);
  const output = (run, stream) => normalizeOutput(run[stream], workDir, stream);
  const stderr = output(b, 'stderr');
  const warning = b.keptYarnLock ? stderr.indexOf(YARN_LOCK_WARNING) : -1;
  if (warning !== -1) stderr.splice(warning, 1);
  const trees = compareTrees(a.tree, b.tree);
  for (const { path, lines } of trees.differences) {
    if (warning !== -1 && path === b.keptYarnLock && lines[0].includes(': contents differ ')) continue;
    const kind = treeKind(path);
    const [before, after] = [a.locks[path], b.locks[path]];
    if (before !== undefined && after !== undefined && before !== after && !lines[0].includes(': mode ')) {
      for (const { at, text } of lockDifferences(path, before, after)) {
        add(kind, `${path}\0${at}`, text);
      }
    } else {
      add(kind, `${path}\0${lines[0].includes(': mode ') ? 'mode' : ''}`, lines.join('\n'));
    }
  }
  outputDifferences('stdout', output(a, 'stdout'), output(b, 'stdout'), add);
  outputDifferences('stderr', output(a, 'stderr'), stderr, add);
  return { found, hardlinkReadonly: trees.hardlinkReadonly };
}

/**
 * Splits the differences between plain npm and npm-reflink into real ones and noise.
 *
 * A difference is noise when plain npm doesn't agree with itself about the same thing when it
 * runs again. What remains is real. It is `intermittent` when the repeated npm-reflink run matched
 * npm there: the hook does something different only some of the time.
 *
 * The first npm-reflink run is in debug mode, to learn the path, and the repeat is not. A line from
 * npm-reflink that only debug mode prints is noise too.
 */
export function settle(found, plainRepeat, reflinkRepeat) {
  const differences = [];
  let discarded = 0;
  for (const [key, difference] of found) {
    const debugOnly = !reflinkRepeat.has(key) && difference.text.startsWith('+ npm-reflink');
    if (plainRepeat.has(key) || debugOnly) {
      discarded += 1;
    } else {
      differences.push({ ...difference, intermittent: !reflinkRepeat.has(key) });
    }
  }
  return { differences, discarded };
}
