// Reduces a failing case to a small one that still fails the same way.

import { applyToFiles, SECTIONS } from './generate.mjs';

const DEPENDENCY_FIELDS = [...SECTIONS, 'peerDependenciesMeta', 'overrides', '$bundled'];

/** What kind of difference this is, without the names and numbers of one project. */
function classOf({ kind, text }) {
  if (['hidden-lockfile', 'package-lock'].includes(kind) && text.includes(' -> ') && !/^[-+] /.test(text)) {
    const field = /\["([^"]+)"\]: /.exec(text)?.[1] ?? 'formatting';
    if (field.includes('node_modules') || field.includes('packages/')) {
      return `${kind} ${text.endsWith('(absent)') ? 'lost' : 'extra'} entry`;
    }
    return `${kind} ${field}`;
  }
  if (['stdout', 'stderr'].includes(kind)) {
    const words = text
      .replace(/"[^"]*"|'[^']*'|\S*[@/]\S*/g, '...')
      .replace(/\d+/g, 'N')
      .replace(/\b(package|vulnerabilit)(?:s|y|ies)?\b/g, '$1')
      .replace(/\b(?:is|are)\b/, 'is');
    return `${kind} ${words.split(' ').slice(0, 6).join(' ')}`.trim();
  }
  if (kind === 'exit') return text;
  return `${kind} ${text.slice(0, 3).trim()}${text.includes(': mode ') ? ' mode' : ''}`;
}

/** The classes of a failing step's differences. Cases that share them likely share their cause. */
export function signatureOf({ steps }) {
  const { run, path, differences } = steps.at(-1);
  return [...new Set(differences.map((difference) => `${run[0]} ${path.status}: ${classOf(difference)}`))].sort();
}

/** Whether `outcome` fails, and only in ways that `result` does. */
export function failsLike(result, outcome) {
  const signature = new Set(signatureOf(result));
  return outcome.status === 'different' && signatureOf(outcome).every((name) => signature.has(name));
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
 * original also had. `run(testCase)` returns a CaseRunner result.
 */
export async function shrink(testCase, result, { run, deadline }) {
  let tries = 0;
  const fails = async (candidate) => {
    tries += 1;
    return failsLike(result, await run(candidate, { repeat: false }));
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
