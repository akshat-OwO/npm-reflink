// Reduces a failing case to a small one that still fails the same way.

import { applyToFiles, SECTIONS } from './generate.mjs';

const DEPENDENCY_FIELDS = [...SECTIONS, 'peerDependenciesMeta', 'overrides', '$bundled'];

const TREE_KINDS = new Set(['node_modules', 'project-files', 'bin-links']);
const MODE_KINDS = new Set(['node_modules', 'project-files', 'bin-links', 'package-lock', 'hidden-lockfile']);
const LOCKFILE_KINDS = new Set(['package-lock', 'hidden-lockfile']);
const OUTPUT_KINDS = new Set(['stdout', 'stderr']);

export const SHRINK_KINDS = Object.freeze([
  'tree',
  'mode',
  'lockfile',
  'package-lock',
  'hidden-lockfile',
  'bin',
  'bin-links',
  'node_modules',
  'project-files',
  'exit',
  'output',
  'stdout',
  'stderr',
  'hook',
  'hardlinks',
]);

const VALID_SHRINK_KINDS = new Set(SHRINK_KINDS);

/** Validates and normalizes `--shrink-kind` values (repeatable or comma-separated). */
export function parseShrinkKinds(values = []) {
  const kinds = [];
  for (const raw of values) {
    for (const part of String(raw).split(',')) {
      const kind = part.trim();
      if (!kind) continue;
      if (!VALID_SHRINK_KINDS.has(kind)) {
        throw new Error(`unknown --shrink-kind '${kind}'; expected one of: ${SHRINK_KINDS.join(', ')}`);
      }
      if (!kinds.includes(kind)) kinds.push(kind);
    }
  }
  return kinds;
}

/** Whether a single difference `{ kind, text }` matches any requested `--shrink-kind`. */
export function matchesShrinkKinds({ kind, text }, shrinkKinds = []) {
  if (!shrinkKinds || shrinkKinds.length === 0) return true;
  return shrinkKinds.some((target) => {
    if (target === kind) return true;
    if (target === 'tree') return TREE_KINDS.has(kind);
    if (target === 'mode') return MODE_KINDS.has(kind) && text.includes(': mode ');
    if (target === 'lockfile') return LOCKFILE_KINDS.has(kind);
    if (target === 'bin') return kind === 'bin-links';
    if (target === 'output') return OUTPUT_KINDS.has(kind);
    return false;
  });
}

const NPM_USAGE_HEADER = /^([+-]) npm (?:error|ERR!) (?:Usage:|Options:)/;
const NPM_USAGE_LINE =
  /^npm (?:error|ERR!) (?:Usage:|Options:|aliases:|Run ["`]npm help |\[-[-\w]|npm (?:ci|install)(?: |$))/;
const NPM_USAGE_INDENTED = /^npm (?:error|ERR!) {2}/;
const NPM_LOG_LINE = /^npm (?:error|ERR!) A complete log of this run can be found in:/;

/** What kind of difference this is, without the names and numbers of one project. */
export function classOf({ kind, text }, { inUsage = false } = {}) {
  if (['hidden-lockfile', 'package-lock'].includes(kind) && text.includes(' -> ') && !/^[-+] /.test(text)) {
    const field = /\["([^"]+)"\]: /.exec(text)?.[1] ?? 'formatting';
    if (field.includes('node_modules') || field.includes('packages/')) {
      return `${kind} ${text.endsWith('(absent)') ? 'lost' : 'extra'} entry`;
    }
    return `${kind} ${field}`;
  }
  if (['stdout', 'stderr'].includes(kind)) {
    const sign = /^([+-]) /.exec(text)?.[1];
    if (sign) {
      const body = text.slice(2);
      if (NPM_USAGE_LINE.test(body) || (inUsage && NPM_USAGE_INDENTED.test(body))) {
        return `${kind} ${sign} npm usage`;
      }
      if (NPM_LOG_LINE.test(body)) {
        return `${kind} ${sign} npm log`;
      }
    }
    const words = text
      .replace(/"[^"]*"|'[^']*'|\S*[@/]\S*/g, '...')
      .replace(/\d+/g, 'N')
      .replace(/\b(package|vulnerabilit)(?:s|y|ies)?\b/g, '$1')
      .replace(/\b(?:is|are)\b/, 'is');
    return `${kind} ${words.split(' ').slice(0, 6).join(' ')}`.trim().slice(0, 120);
  }
  if (kind === 'exit') return text;
  return `${kind} ${text.slice(0, 3).trim()}${text.includes(': mode ') ? ' mode' : ''}`;
}

/** Returns a classifier bound to the full step's differences so usage headers stay in context. */
export function classifyDifferences(differences) {
  const usageSigns = new Set();
  for (const { kind, text } of differences) {
    if (kind !== 'stderr') continue;
    const match = NPM_USAGE_HEADER.exec(text);
    if (match) usageSigns.add(match[1]);
  }
  return (difference) => {
    const sign = difference.kind === 'stderr' ? /^([+-]) /.exec(difference.text)?.[1] : null;
    return classOf(difference, { inUsage: Boolean(sign && usageSigns.has(sign)) });
  };
}

/** The classes of a failing step's differences. Cases that share them likely share their cause. */
export function signatureOf({ steps }, { shrinkKinds = [] } = {}) {
  const { run, path, differences } = steps.at(-1);
  const classify = classifyDifferences(differences);
  const matching = shrinkKinds.length > 0
    ? differences.filter((difference) => matchesShrinkKinds(difference, shrinkKinds))
    : differences;
  return [...new Set(matching.map((difference) => `${run[0]} ${path.status}: ${classify(difference)}`))].sort();
}

/**
 * Whether `outcome` fails, and only in ways that `result` does. With `shrinkKinds`, requires at
 * least one matching difference of those kinds so shrinking never collapses onto unrelated noise.
 * With `requiredSignatures`, also requires at least one signature from that set to survive.
 */
export function failsLike(result, outcome, { shrinkKinds = [], requiredSignatures = [] } = {}) {
  if (outcome.status !== 'different') return false;
  const signature = new Set(signatureOf(result, { shrinkKinds }));
  if (shrinkKinds.length > 0) {
    if (signature.size === 0) return false;
    const found = signatureOf(outcome, { shrinkKinds });
    return found.length > 0 && found.every((name) => signature.has(name));
  }
  const found = signatureOf(outcome);
  if (!found.every((name) => signature.has(name))) return false;
  if (requiredSignatures.length > 0) {
    const required = new Set(requiredSignatures);
    return found.some((name) => required.has(name));
  }
  return true;
}

function withoutPackage(testCase, name) {
  const next = structuredClone(testCase);
  delete next.packages[name];
  const manifests = [...Object.values(next.packages).flatMap(Object.values), ...Object.values(next.files)];
  for (const manifest of manifests) {
    for (const field of DEPENDENCY_FIELDS) {
      if (!manifest[field]) continue;
      delete manifest[field][name];
      if (Object.keys(manifest[field]).length === 0) delete manifest[field];
    }
    if (Array.isArray(manifest.bundleDependencies)) {
      manifest.bundleDependencies = manifest.bundleDependencies.filter((other) => other !== name);
      if (manifest.bundleDependencies.length === 0) delete manifest.bundleDependencies;
    }
  }
  for (const step of next.steps) step.edits = step.edits.filter(({ key }) => !key?.includes(name));
  return next;
}

/** Replaces a dependency on `name` by the dependencies of its version, to shorten a chain. */
function withoutLink(testCase, name, version) {
  const next = structuredClone(testCase);
  const { dependencies = {}, optionalDependencies } = next.packages[name][version];
  for (const manifest of [...Object.values(next.packages).flatMap(Object.values), ...Object.values(next.files)]) {
    if (manifest.dependencies?.[name] === undefined) continue;
    delete manifest.dependencies[name];
    manifest.dependencies = { ...dependencies, ...manifest.dependencies };
    if (optionalDependencies) {
      manifest.optionalDependencies = { ...optionalDependencies, ...manifest.optionalDependencies };
    }
  }
  return withoutPackage(next, name);
}

/** Only the package versions the lockfile or an edit names. */
function onlyUsed(testCase, lockfile) {
  const next = structuredClone(testCase);
  const used = new Map();
  for (const [location, { name, version }] of Object.entries(JSON.parse(lockfile).packages)) {
    const id = name ?? location.split('node_modules/').at(-1);
    used.set(id, (used.get(id) ?? new Set()).add(version));
  }
  const edited = JSON.stringify(testCase.steps);
  for (const [name, versions] of Object.entries(next.packages)) {
    if (edited.includes(JSON.stringify(name))) continue;
    for (const version of Object.keys(versions)) if (!used.get(name)?.has(version)) delete versions[version];
    if (Object.keys(versions).length === 0) delete next.packages[name];
  }
  return next;
}

/** Candidates that remove one key below `at(testCase)`, or one key of an object value there. */
function* withoutFields(testCase, at) {
  const fields = Object.entries(at(testCase) ?? {});
  for (const [field, value] of fields) {
    if (['name', 'version'].includes(field)) continue;
    const drop = (change) => {
      const next = structuredClone(testCase);
      change(at(next));
      return next;
    };
    yield drop((manifest) => {
      delete manifest[field];
      if (field === 'bundleDependencies') delete manifest.$bundled;
    });
    if (value === null || typeof value !== 'object' || Array.isArray(value)) continue;
    const keys = Object.keys(value);
    if (keys.length > 1) for (const key of keys) yield drop((manifest) => delete manifest[field][key]);
  }
}

/** Smaller versions of a case, the ones that remove most first. */
function* candidates(testCase) {
  const { steps } = testCase;
  const change = (edit) => {
    const next = structuredClone(testCase);
    edit(next);
    return next;
  };
  for (let index = 0; index < steps.length && steps.length > 1; index += 1) {
    yield change((next) => next.steps.splice(index, 1));
    if (steps[index].edits.length === 0) continue;
    // Keep what the step changed, in the project it starts with or in the next step.
    yield change((next) => {
      for (const edit of next.steps[index].edits) applyToFiles(next.files, edit);
      next.steps.splice(index, 1);
    });
    if (index + 1 < steps.length) {
      yield change((next) => {
        const [{ edits }] = next.steps.splice(index, 1);
        next.steps[index].edits.unshift(...edits);
      });
    }
  }
  if (testCase.publicTarballs) yield change((next) => (next.publicTarballs = false));
  for (const key of Object.keys(testCase.npmrc)) yield change((next) => delete next.npmrc[key]);
  for (const file of Object.keys(testCase.files)) {
    if (file !== 'package.json') yield change((next) => delete next.files[file]);
  }
  for (const name of Object.keys(testCase.packages)) yield withoutPackage(testCase, name);
  for (const [name, versions] of Object.entries(testCase.packages)) {
    const [version, ...others] = Object.keys(versions);
    const { dependencies, optionalDependencies } = versions[version];
    if (others.length === 0 && (dependencies || optionalDependencies)) yield withoutLink(testCase, name, version);
  }
  for (const [index, { edits, run }] of steps.entries()) {
    if (edits.length + steps.length > 1) {
      for (const at of edits.keys()) yield change((next) => next.steps[index].edits.splice(at, 1));
    }
    for (let at = 1; at < run.length; at += 1) yield change((next) => next.steps[index].run.splice(at, 1));
  }
  for (const [name, versions] of Object.entries(testCase.packages)) {
    const all = Object.keys(versions);
    if (all.length > 1) for (const version of all) yield change((next) => delete next.packages[name][version]);
  }
  for (const file of Object.keys(testCase.files)) yield* withoutFields(testCase, (next) => next.files[file]);
  for (const [name, versions] of Object.entries(testCase.packages)) {
    for (const version of Object.keys(versions)) {
      yield* withoutFields(testCase, (next) => next.packages[name][version]);
    }
  }
}

/**
 * The smallest case found by `deadline` (a `Date.now()` time) whose differences are all of kinds the
 * original also had. `run(testCase)` returns a CaseRunner result. When `shrinkKinds` is non-empty,
 * only candidates that preserve the targeted difference kind(s) are accepted.
 */
export async function shrink(testCase, result, { run, deadline, shrinkKinds = [], requiredSignatures = [] }) {
  if (shrinkKinds.length > 0 && signatureOf(result, { shrinkKinds }).length === 0) {
    return { testCase, tries: 0 };
  }
  let tries = 0;
  const fails = async (candidate) => {
    tries += 1;
    return failsLike(result, await run(candidate, { repeat: false }), { shrinkKinds, requiredSignatures });
  };

  let best = { ...testCase, steps: testCase.steps.slice(0, result.steps.length) };
  if (!(await fails(best))) return { testCase, tries };
  if (result.lockfile) {
    const used = onlyUsed(best, result.lockfile);
    if (await fails(used)) best = used;
  }
  // Each round tries every candidate, and goes on from the smaller case where the last one worked.
  for (let smaller = true; smaller && Date.now() < deadline; ) {
    smaller = false;
    let position = 0;
    for (let next = nth(best, position); next && Date.now() < deadline; next = nth(best, position)) {
      if (await fails(next)) {
        best = next;
        smaller = true;
      } else {
        position += 1;
      }
    }
  }
  return { testCase: best, tries };
}

function nth(testCase, position) {
  let index = 0;
  for (const candidate of candidates(testCase)) {
    if (index === position) return candidate;
    index += 1;
  }
  return null;
}
