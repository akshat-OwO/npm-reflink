// Builds a random npm project from a seed. The same seed gives the same case everywhere: nothing here
// reads the clock, the platform or the environment.
//
// A case is plain JSON, so it can be shrunk, stored and replayed:
//
//   seed            what it was generated from
//   npmrc           the project's npm config
//   publicTarballs  packuments and the lockfile name registry.npmjs.org, not the configured registry
//   packages        name -> version -> package.json fields. `$bundled` maps the packages inside the
//                   tarball to their versions, `$binMode` is the mode of its bin files there,
//                   `$markBundled` distinguishes bundled index.js files from registry copies,
//                   and `$omitBins` omits declared bin files from the tarball
//   unpublished     package names available inside tarballs only
//   files           path -> contents of every package.json in the project
//   steps           { edits, run, expectedCode? } with an optional error code for plain npm
//
// An edit sets one key of package.json or package-lock.json (`value: null` deletes it), or deletes a path (`remove`).

import { bundleCase } from './bundle-cases.mjs';

const NAMES = [
  'alpha',
  'beta',
  'gamma',
  'delta',
  'epsilon',
  'zeta-js',
  '@one/alpha',
  '@one/kappa',
  '@two/beta',
  'lambda.js',
  'mu_1',
  'nu',
];
const VERSIONS = ['0.3.0', '0.3.1', '1.0.0', '1.1.0', '1.2.3', '2.0.0', '2.1.0'];
const PRERELEASE = '3.0.0-beta.1';
// Few names, so that packages and workspaces claim the same bin.
const BINS = ['tool', 'run', 'alpha', 'beta'];
const PLATFORMS = [
  { os: ['linux'] },
  { os: ['darwin'] },
  { os: ['!linux'] },
  { os: ['!win32'] },
  { os: ['win32'] },
  { cpu: ['x64'] },
  { cpu: ['arm64'] },
  { os: ['linux'], libc: ['glibc'] },
  { os: ['linux'], libc: ['musl'] },
];
const ROOT = 'package.json';
export const SECTIONS = ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies'];

/** Random numbers from a string, with integer operations only (sfc32). */
export class Random {
  #state;

  constructor(seed) {
    let hash = 1779033703;
    this.#state = [0, 1, 2, 3].map((salt) => {
      for (const char of `${salt}:${seed}`) {
        hash = Math.imul(hash ^ char.codePointAt(0), 3432918353);
        hash = (hash << 13) | (hash >>> 19);
      }
      return hash >>> 0;
    });
    for (let i = 0; i < 16; i += 1) this.#next();
  }

  #next() {
    let [a, b, c, d] = this.#state;
    const sum = (a + b + d) | 0;
    d = (d + 1) | 0;
    a = b ^ (b >>> 9);
    b = (c + (c << 3)) | 0;
    c = (c << 21) | (c >>> 11);
    c = (c + sum) | 0;
    this.#state = [a, b, c, d];
    return sum >>> 0;
  }

  /** An integer from `low` to `high`, both included. */
  int(low, high) {
    return low + (this.#next() % (high - low + 1));
  }

  chance(percent) {
    return this.int(1, 100) <= percent;
  }

  pick(items) {
    return items[this.int(0, items.length - 1)];
  }

  /** `count` different items, in random order. */
  sample(items, count) {
    const left = [...items];
    const out = [];
    while (out.length < count && left.length > 0) out.push(...left.splice(this.int(0, left.length - 1), 1));
    return out;
  }

  /** `[[weight, value], ...]` */
  weighted(choices) {
    let at = this.int(1, choices.reduce((sum, [weight]) => sum + weight, 0));
    for (const [weight, value] of choices) {
      at -= weight;
      if (at <= 0) return value;
    }
    throw new Error('unreachable');
  }
}

/** A range that at least one version matches, and the version it was made from. */
export function rangeFor(random, versions) {
  const version = random.pick(versions);
  // Only a range that names a prerelease matches it.
  if (version === PRERELEASE) return { range: random.pick([version, `^${version}`]), version };
  const [major, minor] = version.split('.');
  const range = random.weighted([
    [42, `^${version}`],
    [10, `~${version}`],
    [16, version],
    [6, `>=${version}`],
    [6, '*'],
    [5, `${major}.x`],
    [3, `${major}.${minor}`],
    [5, random.sample(versions, 2).join(' || ')],
    [3, `>=${version} <9`],
    [2, 'latest'],
    [2, ''],
  ]);
  return { range, version };
}

/** A range for a peer: mostly wide, because npm rejects a project whose peers disagree. */
function peerRange(random, versions) {
  return random.chance(85) ? random.pick(['*', '>=0.3.0', '>=1 || >=0.3.0']) : rangeFor(random, versions).range;
}

function makeBin(random) {
  if (random.chance(35)) return 'cli.js';
  const count = random.int(1, 2);
  return Object.fromEntries(random.sample(BINS, count).map((bin) => [bin, `bin/${bin}.js`]));
}

function makePackages(random) {
  const names = random.sample(NAMES, random.int(4, 11));
  const platformNames = new Set(random.sample(names.slice(2), random.weighted([[45, 0], [35, 1], [20, 2]])));
  const packages = {};
  const targets = {};
  for (const name of names) {
    const versions = random.sample(VERSIONS, random.int(1, 4));
    versions.sort((a, b) => VERSIONS.indexOf(a) - VERSIONS.indexOf(b));
    if (random.chance(10)) versions.push(PRERELEASE);
    packages[name] = Object.fromEntries(versions.map((version) => [version, {}]));
  }
  for (const [index, name] of names.entries()) {
    for (const version of Object.keys(packages[name])) {
      const definition = packages[name][version];
      const target = {};
      targets[`${name}@${version}`] = target;
      const add = (section, other) => {
        const { range, version: chosen } = rangeFor(random, Object.keys(packages[other]));
        const alias = section === 'dependencies' && random.chance(4) ? `${other.replace(/\W/g, '')}-alias` : other;
        (definition[section] ??= {})[alias] = alias === other ? range : `npm:${other}@${range || '*'}`;
        if (alias === other) target[other] = chosen;
      };
      // Mostly towards later names, so a cycle is possible but rare.
      const later = names.slice(index + 1).filter((other) => !platformNames.has(other));
      const pool = random.chance(8) ? names.filter((other) => other !== name && !platformNames.has(other)) : later;
      const used = random.sample(pool, random.weighted([[40, 0], [30, 1], [20, 2], [10, 3]]));
      for (const other of used) add('dependencies', other);
      for (const other of platformNames) {
        if (other !== name && random.chance(20)) add('optionalDependencies', other);
      }
      const rest = names.filter((other) => other !== name && !used.includes(other) && !platformNames.has(other));
      if (random.chance(18)) {
        for (const other of random.sample(rest, random.int(1, 2))) {
          (definition.peerDependencies ??= {})[other] = peerRange(random, Object.keys(packages[other]));
          if (random.chance(45)) (definition.peerDependenciesMeta ??= {})[other] = { optional: true };
        }
      }
      // Rare, because `npm ci` rejects the whole project for it since npm 11.6.2.
      if (random.chance(2)) {
        definition.optionalDependencies = { ...definition.optionalDependencies, 'not-published': '^1.0.0' };
      }
      if (random.chance(35)) definition.bin = makeBin(random);
      if (definition.bin && random.chance(30)) definition.$binMode = 0o644;
      if (platformNames.has(name)) Object.assign(definition, random.pick(PLATFORMS));
      if (random.chance(6)) definition.deprecated = `${name} ${version} is old`;
      if (random.chance(10)) definition.funding = random.pick(['https://example.com/a', { url: 'https://example.com/b' }]);
      if (random.chance(8)) definition.engines = { node: random.pick(['>=10', '>=99']) };
      if (random.chance(8)) definition.scripts = { install: 'node index.js' };
    }
  }
  for (const [id, target] of Object.entries(targets)) {
    const at = id.lastIndexOf('@');
    const definition = packages[id.slice(0, at)][id.slice(at + 1)];
    const direct = Object.keys(target).filter((name) => definition.dependencies?.[name] !== undefined);
    if (direct.length === 0 || !random.chance(14)) continue;
    const all = random.chance(60);
    const roots = all ? direct : random.sample(direct, 1);
    definition.bundleDependencies = all && random.chance(15) ? true : roots;
    // As `npm pack` does, with what the bundled packages need next to them.
    const bundled = {};
    const queue = roots.map((name) => [name, target[name]]);
    for (const [name, version] of queue) {
      if (bundled[name] || id.startsWith(`${name}@`)) continue;
      bundled[name] = version;
      queue.push(...Object.entries(targets[`${name}@${version}`] ?? {}));
    }
    definition.$bundled = bundled;
  }
  return { packages, names, platformNames };
}

/** An entry of `overrides`. npm rejects one for a direct dependency, so that is rare. */
function makeOverride(random, packages, manifest) {
  const names = Object.keys(packages);
  const direct = new Set(SECTIONS.flatMap((section) => Object.keys(manifest[section] ?? {})));
  const indirect = names.filter((name) => !direct.has(name));
  const name = random.pick(indirect.length > 0 && random.chance(95) ? indirect : names);
  const version = () => rangeFor(random, Object.keys(packages[name])).version;
  const child = random.pick(names.filter((other) => other !== name));
  const childVersion = rangeFor(random, Object.keys(packages[child])).version;
  return random.weighted([
    [45, () => [name, version()]],
    [30, () => [child, { [name]: version() }]],
    [15, () => [`${name}@${rangeFor(random, Object.keys(packages[name])).range || '*'}`, version()]],
    [10, () => [child, direct.has(child) ? { [name]: version() } : { '.': childVersion, [name]: version() }]],
  ])();
}

function addDependencies(random, manifest, section, names, packages) {
  for (const name of names) {
    const versions = Object.keys(packages[name]);
    const range = section === 'peerDependencies' ? peerRange(random, versions) : rangeFor(random, versions).range;
    (manifest[section] ??= {})[name] = range;
  }
}

function makeWorkspace(random, letter, { packages, names, platformNames }, others) {
  const manifest = { name: random.chance(20) ? `@one/ws-${letter}` : `ws-${letter}`, version: '1.0.0' };
  const plain = names.filter((name) => !platformNames.has(name));
  addDependencies(random, manifest, 'dependencies', random.sample(plain, random.int(0, 3)), packages);
  if (random.chance(30)) addDependencies(random, manifest, 'devDependencies', random.sample(plain, 1), packages);
  if (random.chance(15)) addDependencies(random, manifest, 'peerDependencies', random.sample(plain, 1), packages);
  if (others.length > 0 && random.chance(40)) {
    (manifest.dependencies ??= {})[random.pick(others)] = random.pick(['*', '^1.0.0', '1.0.0']);
  }
  if (random.chance(40)) manifest.bin = makeBin(random);
  return manifest;
}

function makeFiles(random, world) {
  const { packages, names, platformNames } = world;
  const plain = names.filter((name) => !platformNames.has(name));
  const root = { name: 'project', version: '1.0.0' };
  const files = { [ROOT]: root };
  const chosen = random.sample(plain, random.int(2, 5));
  const dev = chosen.length > 2 ? chosen.splice(0, random.int(0, 2)) : [];
  addDependencies(random, root, 'dependencies', chosen, packages);
  addDependencies(random, root, 'devDependencies', dev, packages);
  const optional = [...platformNames].filter(() => random.chance(50));
  if (random.chance(15)) optional.push(...random.sample(plain.filter((name) => ![...chosen, ...dev].includes(name)), 1));
  addDependencies(random, root, 'optionalDependencies', optional, packages);
  if (random.chance(10)) {
    const free = plain.filter((name) => ![...chosen, ...dev, ...optional].includes(name));
    addDependencies(random, root, 'peerDependencies', random.sample(free, 1), packages);
  }
  if (random.chance(25)) {
    root.overrides = Object.fromEntries([makeOverride(random, packages, root)]);
  }
  if (random.chance(35)) {
    root.workspaces = ['packages/*'];
    const workspaces = [];
    for (const letter of ['a', 'b', 'c'].slice(0, random.int(1, 3))) {
      const manifest = makeWorkspace(random, letter, world, workspaces);
      workspaces.push(manifest.name);
      files[`packages/${letter}/package.json`] = manifest;
    }
  }
  return files;
}

/** One random edit of the project as it is in `files`, which it also updates. */
function makeEdit(random, files, world, last) {
  const { packages, names, platformNames } = world;
  const plain = names.filter((name) => !platformNames.has(name));
  const file = random.chance(60) ? ROOT : random.pick(Object.keys(files));
  const manifest = files[file];
  const used = SECTIONS.flatMap((section) => Object.keys(manifest[section] ?? {}).map((name) => [section, name]));
  const known = used.filter(([, name]) => packages[name]);
  const free = plain.filter((name) => !used.some(([, other]) => other === name));
  const set = (key, value) => ({ file, key, value });
  const edits = [];
  if (known.length > 0) {
    const [section, name] = random.pick(known);
    edits.push([32, () => set([section, name], rangeFor(random, Object.keys(packages[name])).range)]);
    edits.push([18, () => set([section, name], null)]);
    // npm fails here, and every later step would fail the same way.
    if (last) edits.push([8, () => set([section, name], '^99.0.0')]);
  }
  if (free.length > 0) {
    const name = random.pick(free);
    const section = random.weighted([[60, 'dependencies'], [25, 'devDependencies'], [15, 'optionalDependencies']]);
    edits.push([26, () => set([section, name], rangeFor(random, Object.keys(packages[name])).range)]);
  }
  if (file === ROOT) {
    edits.push([8, () => {
      if (manifest.overrides) return set(['overrides'], null);
      return set(['overrides'], Object.fromEntries([makeOverride(random, packages, manifest)]));
    }]);
    if (manifest.workspaces && !files['packages/d/package.json']) {
      const others = Object.keys(files).filter((path) => path !== ROOT).map((path) => files[path].name);
      edits.push([6, () => ({ file: 'packages/d/package.json', key: [], value: makeWorkspace(random, 'd', world, others) })]);
    }
  } else {
    edits.push([8, () => set(['version'], random.pick(['1.0.1', '2.0.0']))]);
    edits.push([10, () => set(['bin'], manifest.bin ? null : makeBin(random))]);
    edits.push([4, () => ({ remove: file.replace(/\/package\.json$/, '') })]);
  }
  const edit = random.weighted(edits)();
  applyToFiles(files, edit);
  return edit;
}

/** Applies an edit to the manifests of a case. */
export function applyToFiles(files, edit) {
  if (edit.remove) {
    for (const file of Object.keys(files)) if (file.startsWith(`${edit.remove}/`)) delete files[file];
  } else {
    files[edit.file] = editManifest(files[edit.file], edit);
  }
}

/** The manifest after an edit. */
export function editManifest(manifest, { key, value }) {
  if (key.length === 0) return structuredClone(value);
  const next = structuredClone(manifest ?? {});
  let parent = next;
  for (const name of key.slice(0, -1)) parent = parent[name] ??= {};
  if (value === null) delete parent[key.at(-1)];
  else parent[key.at(-1)] = structuredClone(value);
  if (key.length > 1 && Object.keys(parent).length === 0) delete next[key[0]];
  return next;
}

function makeSteps(random, files, world) {
  const omit = random.chance(12) ? [`--omit=${random.pick(['dev', 'optional', 'peer'])}`] : [];
  const steps = [{ edits: [], run: ['ci', ...omit] }];
  if (random.chance(40)) steps.push({ edits: random.chance(50) ? [{ remove: 'node_modules' }] : [], run: ['ci', ...omit] });
  const state = structuredClone(files);
  for (let left = random.int(2, 3); left > 0; left -= 1) {
    const edits = Array.from({ length: random.weighted([[65, 1], [25, 2], [10, 3]]) }, () => makeEdit(random, state, world, left === 1));
    if (random.chance(15)) edits.push({ remove: 'node_modules' });
    if (random.chance(8)) edits.push({ remove: 'package-lock.json' });
    // `npm ci` after an edit mostly fails, because the lockfile is out of date. That has to match too.
    if (random.chance(8)) steps.push({ edits, run: ['ci', ...omit] }, { edits: [], run: ['install', ...omit] });
    else steps.push({ edits, run: ['install', ...omit] });
  }
  if (random.chance(35)) steps.push({ edits: [], run: random.chance(70) ? ['ci', ...omit] : ['install', ...omit] });
  return steps;
}

/**
 * Gives a workspace a peer and the package that needs it. npm nests a dependency in the peer, because the root
 * project has another version. npm 11.6.1 and 11.6.2 then mark the peer or not, depending on the order in the
 * workspace's package.json. The lockfile's sorted order gives another result only when the peer comes first
 * here and last there, so that is the usual case. The names are new to the project, because any other package
 * that needs the peer hides the difference.
 */
function addNestedPeer(random, files, packages) {
  const workspaces = Object.keys(files).filter((file) => file !== ROOT);
  const unused = NAMES.filter((name) => !packages[name]);
  if (workspaces.length === 0 || unused.length < 3 || !random.chance(40)) return false;
  const [nested, ...pair] = random.sample(unused, 3);
  const usual = random.chance(75);
  const [needsPeer, peer] = usual ? pair.sort((a, b) => a.localeCompare(b, 'en')) : pair;
  packages[nested] = { '1.0.0': {}, '2.0.0': {} };
  packages[peer] = { '1.0.0': { dependencies: { [nested]: '1.0.0' } } };
  packages[needsPeer] = { '1.0.0': { peerDependencies: { [peer]: '*' } } };
  (files[ROOT].dependencies ??= {})[nested] = '2.0.0';
  const manifest = files[random.pick(workspaces)];
  const section = random.weighted([[60, 'dependencies'], [10, 'devDependencies'], [30, 'optionalDependencies']]);
  for (const name of usual ? [peer, needsPeer] : random.sample(pair, 2)) (manifest[section] ??= {})[name] = '1.0.0';
  return true;
}

function undeclaredBundle(seed) {
  const version = '1.0.0';
  const edits = [{
    file: 'package-lock.json',
    key: ['packages', 'node_modules/a', 'bundleDependencies'],
    value: null,
  }];
  return {
    seed,
    npmrc: {},
    packages: {
      a: { [version]: { dependencies: { b: version }, bundleDependencies: ['b'], $bundled: { b: version } } },
      b: { [version]: {} },
    },
    unpublished: ['b'],
    files: { 'package.json': { name: 'project', version, dependencies: { a: version } } },
    steps: [
      { edits, run: ['ci'], expectedCode: 'E404' },
      { edits: [], run: ['ci', '--no-rebuild-bundle'], expectedCode: 'E404' },
    ],
  };
}

function shadowedBundle(seed) {
  const version = '1.0.0';
  return {
    seed,
    npmrc: {},
    packages: {
      outer: { [version]: {
        dependencies: { inner: version },
        optionalDependencies: { leaf: '^1.0.0' },
        bundleDependencies: ['inner'],
        $bundled: { inner: version, leaf: '2.0.0' },
        $markBundled: true,
      } },
      inner: { [version]: { bin: 'inner.js' } },
      leaf: { [version]: { os: ['npm-reflink-nowhere'] }, '2.0.0': { bin: 'leaf.js' } },
    },
    files: { 'package.json': { name: 'project', version, dependencies: { outer: version } } },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      { edits: [{ remove: 'node_modules' }, { remove: 'package-lock.json' }], run: ['install', '--no-audit'] },
      { edits: [{ remove: 'node_modules' }, { remove: 'package-lock.json' }], run: ['install', '--offline', '--no-rebuild-bundle'] },
    ],
  };
}

function missingBin(seed) {
  const version = '1.0.0';
  return {
    seed,
    npmrc: seed === 'missing-bin-linked' ? { 'install-strategy': 'linked' } : {},
    packages: {
      a: { [version]: { bin: { tool: 'bin/tool.js' }, $omitBins: true } },
    },
    files: { 'package.json': { name: 'project', version, dependencies: { a: version } } },
    steps: [
      { edits: [], run: ['ci'] },
      { edits: [], run: ['install'] },
      { edits: [], run: ['install'] },
    ],
  };
}

export function generateCase(seed) {
  if (seed === 'no-save') {
    return {
      seed, npmrc: {}, publicTarballs: false,
      packages: { a: { '1.0.0': {} } },
      files: { [ROOT]: { name: 'project', version: '1.0.0', dependencies: { a: '1.0.0' } } },
      steps: [
        { edits: [], run: ['install', '--no-save'] },
        { edits: [{ remove: 'package-lock.json' }, { remove: 'node_modules' }], run: ['install', '--no-save'] },
        {
          edits: [
            { remove: 'node_modules' },
            { file: ROOT, key: ['dependencies'], value: null },
            { file: ROOT, key: ['devDependencies', 'project-local'], value: 'file:.' },
          ],
          run: ['install', '--no-save'],
        },
      ],
    };
  }
  if (String(seed).startsWith('bundle-')) {
    const project = bundleCase(seed);
    if (project) return project;
  }
  if (seed === 'skipped-libc') {
    const version = '1.0.0';
    const install = (...edits) => ({ edits, run: ['install', '--no-audit', '--no-fund'] });
    const relock = () => install({ remove: 'package-lock.json' });
    return {
      seed, npmrc: {}, npm: [11], versions: ['11.6.1', '11.6.1'],
      packages: {
        sass: { [version]: { dependencies: { chokidar: '4.0.0' }, optionalDependencies: { watcher: version } } },
        nunjucks: { [version]: { peerDependencies: { chokidar: '^3.0.0' }, peerDependenciesMeta: { chokidar: { optional: true } } } },
        chokidar: { '4.0.0': {}, '3.0.0': {} },
        watcher: { [version]: { optionalDependencies: { musl: version, gnu: version } } },
        musl: { [version]: { os: ['linux'], libc: ['musl'] } },
        gnu: { [version]: { os: ['linux'], libc: ['glibc'] } },
      },
      files: { 'package.json': { name: 'project', version, dependencies: { nunjucks: version, sass: version } } },
      steps: [relock(), install(), relock()],
    };
  }
  if (seed === 'linked-workspace-bin') {
    const version = '1.0.0';
    return {
      seed, npmrc: { 'install-strategy': 'linked' }, npm: [11, 12],
      packages: { other: { [version]: { bin: { other: 'other.js' }, $binMode: 0o644 } } },
      files: {
        'package.json': { name: 'project', version, workspaces: ['packages/*'] },
        'packages/a/package.json': {
          name: 'ws-a', version,
          bin: {
            './alpha': 'bin/alpha.js', alpha: 'bin/unused-alpha.js',
            beta: 'bin/unused-beta.js', 'beta/.': 'bin/beta.js',
            gamma: 'bin/unused-gamma.js',
          },
        },
        'packages/b/package.json': { name: 'ws-b', version, dependencies: { 'ws-a': '*', other: version } },
      },
      steps: [
        { edits: [{ file: 'packages/a/package.json', key: ['bin', './gamma'], value: 'bin/alpha.js:' }], run: ['ci'] },
        { edits: [{ file: 'packages/a/package.json', key: ['bin'], value: null }], run: ['install'] },
      ],
    };
  }
  if (seed === 'missing-bin' || seed === 'missing-bin-linked') return missingBin(seed);
  if (seed === 'shadowed-bundle') return shadowedBundle(seed);
  if (seed === 'undeclared-bundle') return undeclaredBundle(seed);
  const random = new Random(seed);
  const npmrc = {};
  if (random.chance(25)) npmrc['install-strategy'] = 'linked';
  if (random.chance(8)) npmrc['legacy-peer-deps'] = 'true';
  const publicTarballs = random.chance(15);
  const world = makePackages(random);
  if (String(seed).startsWith('marked-')) {
    for (const versions of Object.values(world.packages)) {
      for (const definition of Object.values(versions)) {
        if (definition.$bundled) definition.$markBundled = true;
      }
    }
  }
  const files = makeFiles(random, world);
  // Random numbers of its own, so that a project without the peer stays the same.
  const hasNestedPeer = addNestedPeer(new Random(`${seed}:nested-peer`), files, world.packages);
  const steps = makeSteps(random, files, world);
  if (hasNestedPeer) steps.splice(1, 0, { edits: [], run: ['install', ...steps[0].run.slice(1)] });
  if (String(seed).startsWith('marked-repeat-')) {
    const omit = steps[0].run.slice(1);
    const workspace = Object.keys(files).find((file) => file !== ROOT && files[file].bin);
    if (workspace && npmrc['install-strategy'] === 'linked') {
      steps.splice(1, 0, { edits: [{ file: workspace, key: ['bin'], value: null }], run: ['install', ...omit] });
    } else if (omit.length || world.platformNames.size) {
      steps.splice(1, 0,
        { edits: [{ remove: 'package-lock.json' }], run: ['install', ...omit] },
        { edits: [], run: ['install', ...omit] });
    }
  }
  return { seed: String(seed), npmrc, publicTarballs, packages: world.packages, files, steps };
}
