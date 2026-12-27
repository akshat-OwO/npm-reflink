// Projects the In-Process Resolver is made for: no overrides or workspaces of the project. Most projects of
// generate.mjs have one of these, so few of their installs reach the resolver. Many have dense peer graphs, with
// peers that conflict, optional peers and several versions of the same package. Some have aliases, upper-case
// names, packages that were published with a `workspaces` field, packages that bundle others and peer ranges that also name a tag.
//
// The first `npm install` fills the npm cache. The later ones find `package-lock.json` missing or out of
// date while every packument is still fresh.

import { generateCase, Random, rangeFor, SECTIONS } from './generate.mjs';

export const RESOLVER_SEED = 'resolver:';

const UNMODELED = ['overrides', 'workspaces'];
const BUNDLES = ['bundleDependencies', '$bundled'];

const targetOf = (name, range) => (typeof range === 'string' && /^npm:(.[^@]*)/.exec(range)?.[1]) || name;

function simplify(manifest, packages, unmodeled = UNMODELED) {
  for (const key of unmodeled) delete manifest[key];
  for (const section of SECTIONS) {
    for (const [name, range] of Object.entries(manifest[section] ?? {})) {
      if (!packages[targetOf(name, range)]) delete manifest[section][name];
    }
  }
  return manifest;
}

/** Gives most packages peers. The case decides how many, and how often their ranges are narrow enough to conflict. */
function addPeers(random, packages) {
  const names = Object.keys(packages);
  const share = random.pick([15, 35, 60]);
  const narrow = random.pick([10, 35, 70]);
  const optional = random.pick([10, 40]);
  for (const name of names) {
    for (const manifest of Object.values(packages[name])) {
      if (!random.chance(share)) continue;
      const free = names.filter((other) => other !== name && !SECTIONS.some((section) => manifest[section]?.[other] !== undefined));
      for (const other of random.sample(free, random.int(1, 3))) {
        const range = random.chance(narrow) ? rangeFor(random, Object.keys(packages[other])).range : random.pick(['*', '>=0.3.0']);
        (manifest.peerDependencies ??= {})[other] = range;
        if (random.chance(optional)) (manifest.peerDependenciesMeta ??= {})[other] = { optional: true };
      }
    }
  }
}

/** Turns some dependencies into aliases: under a name of their own, the name of another package, or that in upper case. */
function addAliases(random, packages) {
  const names = Object.keys(packages);
  const share = random.pick([5, 15, 30]);
  for (const manifest of names.flatMap((name) => Object.values(packages[name]))) {
    for (const section of SECTIONS) {
      for (const [name, range] of Object.entries(manifest[section] ?? {})) {
        if (range.includes(':') || !random.chance(share) || manifest.$bundled?.[name]) continue;
        const alias = random.weighted([[50, `${name}-cjs`], [40, random.pick(names)], [6, 'Upper.Alias'], [4, name.toUpperCase()]]);
        if (SECTIONS.some((other) => manifest[other]?.[alias] !== undefined)) continue;
        delete manifest[section][name];
        manifest[section][alias] = random.chance(10) ? `npm:${name}` : `npm:${name}@${range}`;
      }
    }
  }
}

/** Ranges like `>=3.0.0 || insiders`, of which npm ignores the tag. */
function addTagsToRanges(random, packages) {
  for (const { peerDependencies = {} } of Object.values(packages).flatMap((versions) => Object.values(versions))) {
    for (const [name, range] of Object.entries(peerDependencies)) {
      if (/^\W*\d/.test(range) && random.chance(25)) peerDependencies[name] = `${range} || insiders`;
    }
  }
}

/** Fields npm copies into `package-lock.json` but doesn't follow in an installed package. */
function addPublishedWorkspaces(random, packages) {
  for (const manifest of Object.values(packages).flatMap((versions) => Object.values(versions))) {
    if (random.chance(20)) manifest.workspaces = random.pick([['packages/*'], { packages: ['a', 'b'] }, []]);
  }
}

const UPPER_CASE = 'JSONStream';

/** Gives one package of the case a name in mixed case. */
function renameOne(random, testCase) {
  const old = random.pick(Object.keys(testCase.packages));
  const renamed = (name) => (name === old ? UPPER_CASE : name);
  const renameKeys = (fields) => Object.fromEntries(Object.entries(fields).map(([name, value]) =>
    [renamed(name), typeof value === 'string' && targetOf(name, value) === old ? value.replace(`npm:${old}`, `npm:${UPPER_CASE}`) : value]));
  const inManifest = (manifest) => {
    for (const section of [...SECTIONS, 'peerDependenciesMeta']) {
      if (manifest[section]) manifest[section] = renameKeys(manifest[section]);
    }
  };
  testCase.packages = renameKeys(testCase.packages);
  Object.values(testCase.packages).flatMap((versions) => Object.values(versions)).forEach(inManifest);
  inManifest(testCase.files['package.json']);
  for (const { key } of testCase.steps.flatMap(({ edits }) => edits)) {
    if (key?.length > 1) key[1] = renamed(key[1]);
  }
}

function peerConfig(random) {
  return random.weighted([[84, {}], [8, { 'legacy-peer-deps': 'true' }], [8, { 'strict-peer-deps': 'true' }]]);
}

const manifest = (dependencies) => ({ name: 'project', version: '1.0.0', dependencies });
const setDependency = (name, value) => ({ file: 'package.json', key: ['dependencies', name], value });
const removeDependency = (name) => setDependency(name, null);
const withoutTree = { remove: 'node_modules' };
const withoutLockfile = [{ remove: 'package-lock.json' }, withoutTree];

// Projects that once went wrong. `--resolver` installs them before the generated ones.
const FIXED = [
  {
    // npm creates no node_modules. The Fast-Path failed to write the Hidden Lockfile there, and npm took over.
    seed: `${RESOLVER_SEED}last-dependency-removed`,
    packages: { a: { '1.0.0': {} } },
    files: { 'package.json': manifest({ a: '1.0.0' }) },
    steps: [
      { edits: [], run: ['install'] },
      { edits: [removeDependency('a'), withoutTree], run: ['install'] },
      { edits: [setDependency('a', '1.0.0')], run: ['install'] },
      { edits: [removeDependency('a')], run: ['install'] },
    ],
  },
  {
    // The resolver finds a tree, but npm rejects a required package of it for its `os`.
    seed: `${RESOLVER_SEED}rejected-platform`,
    packages: {
      a: { '1.0.0': {}, '1.1.0': { os: ['no-such-os'] } },
      b: { '1.0.0': {}, '1.1.0': { dependencies: { a: '1.1.0' } } },
      c: { '1.0.0': {}, '1.1.0': { peerDependencies: { a: '1.1.0' } } },
    },
    files: { 'package.json': manifest({ a: '1.0.0', b: '1.0.0', c: '1.0.0' }) },
    steps: [
      { edits: [], run: ['install'] },
      { edits: [setDependency('a', '1.1.0')], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
      { edits: [setDependency('a', '1.0.0')], run: ['install'] },
      { edits: [setDependency('b', '1.1.0')], run: ['install'] },
      { edits: [setDependency('b', '1.0.0'), removeDependency('a'), setDependency('c', '1.1.0')], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
      { edits: [setDependency('c', '1.0.0')], run: ['install'] },
    ],
  },
  {
    // The bundled package asks for funding too, but its lockfile entry comes from the tarball, not from the packument.
    seed: `${RESOLVER_SEED}bundled-funding`,
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': { funding: 'https://example.com/b' } },
      c: { '1.0.0': { funding: 'https://example.com/c' } },
    },
    files: { 'package.json': manifest({ a: '1.0.0', c: '1.0.0' }) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
    ],
  },
  {
    // `b` is only a peer until npm finds it in the bundle of `a`, and stays without the `peer` mark.
    seed: `${RESOLVER_SEED}bundled-peer`,
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': {} },
      c: { '1.0.0': { peerDependencies: { b: '*' } } },
    },
    files: { 'package.json': manifest({ a: '1.0.0', c: '1.0.0' }) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
    ],
  },
  {
    // npm doesn't mark every package it finds in a bundle as bundled: `b` needs `e`, but isn't in the bundle's way to it.
    seed: `${RESOLVER_SEED}bundled-without-mark`,
    packages: {
      a: { '2.1.0': { dependencies: { b: '^2.1.0' }, peerDependencies: { d: '^2.1.0' }, peerDependenciesMeta: { d: { optional: true } }, bundleDependencies: ['b'], $bundled: { b: '2.1.0', e: '0.3.1' } } },
      b: { '2.1.0': { dependencies: { z: '^1.1.0', e: '~0.3.1' } }, '3.0.0-beta.1': { peerDependencies: { l: '*', a: '^2.1.0' } } },
      d: { '2.0.0': {}, '2.1.0': { deprecated: 'd 2.1.0 is old' } },
      e: { '0.3.1': {} },
      l: { '1.0.0': { peerDependencies: { d: '^2.0.0' } } },
      z: { '1.2.3': { peerDependencies: { b: '1.1.0 || 3.0.0-beta.1' } } },
    },
    files: { 'package.json': manifest({ z: '>=1.2.3' }) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
    ],
  },
  {
    // npm lists the packages with unreviewed scripts in the order it placed them, and explains two peers it overrides.
    seed: `${RESOLVER_SEED}overridden-peers`,
    packages: {
      a: { '1.0.0': { scripts: { install: 'node index.js' } } },
      host: { '1.0.0': {}, '2.0.0': {} },
      mixed: { '1.0.0': { dependencies: { a: '1.0.0', host: '^2.0.0', p: '1.0.0', q: '1.0.0' } } },
      p: { '1.0.0': { peerDependencies: { host: '^1.0.0' } } },
      q: { '1.0.0': { peerDependencies: { host: '1.0.0' } } },
      z: { '1.0.0': { scripts: { install: 'node index.js' } } },
    },
    files: { 'package.json': manifest({ host: '^2.0.0', mixed: '1.0.0', z: '1.0.0' }) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      { edits: withoutLockfile, run: ['install'] },
      { edits: [removeDependency('z')], run: ['install'] },
    ],
  },
];

export const FIXED_SEEDS = FIXED.map(({ seed }) => seed);

export function resolverCase(seed) {
  const fixed = FIXED.find((testCase) => testCase.seed === seed);
  if (fixed) return { npmrc: {}, publicTarballs: false, ...structuredClone(fixed) };
  const testCase = generateCase(seed);
  const random = new Random(`${seed}:steps`);
  const { packages } = testCase;
  const hasBundles = new Random(`${seed}:bundles`).chance(35);
  for (const versions of Object.values(packages)) {
    for (const manifest of Object.values(versions)) simplify(manifest, packages, hasBundles ? UNMODELED : [...UNMODELED, ...BUNDLES]);
  }
  // Random numbers of its own, so that the rest of the project stays the same.
  const peers = new Random(`${seed}:peers`);
  const hasPeers = peers.chance(75);
  if (hasPeers) addPeers(peers, packages);
  const names = new Random(`${seed}:names`);
  if (names.chance(40)) addAliases(names, packages);
  if (names.chance(40)) addPublishedWorkspaces(names, packages);
  const tags = new Random(`${seed}:tags`);
  if (tags.chance(25)) addTagsToRanges(tags, packages);
  const install = (edits) => {
    const omit = random.weighted([[75, []], [15, ['--omit=dev']], [10, ['--omit=optional']]]);
    return { edits, run: ['install', ...omit] };
  };
  const edited = testCase.steps
    .map(({ edits }) => edits.filter(({ file, key, value }) => file === 'package.json' && SECTIONS.includes(key[0]) && !UNMODELED.includes(key[0]) && (value === null || packages[targetOf(key[1], value)])))
    .filter((edits) => edits.length > 0)
    .map((edits) => install([...edits, ...(random.chance(20) ? [{ remove: 'node_modules' }] : [])]));
  const result = {
    ...testCase,
    npmrc: hasPeers ? peerConfig(peers) : {},
    publicTarballs: false,
    files: { 'package.json': simplify(testCase.files['package.json'], packages, [...UNMODELED, ...BUNDLES]) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      install(withoutLockfile),
      ...edited,
      ...(random.chance(40) ? [install(withoutLockfile)] : []),
    ],
  };
  if (names.chance(15)) renameOne(names, result);
  return result;
}
