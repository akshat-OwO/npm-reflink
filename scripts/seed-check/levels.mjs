// Copies of `s` at up to three levels, some of them skipped, below packages that a bundler hangs on.
import { Random } from '../generated-parity/generate.mjs';

const SECTIONS = ['dependencies', 'devDependencies', 'optionalDependencies'];
const LEVELS = [[1, 0, 0], [0, 1, 0], [0, 0, 1], [1, 1, 0], [0, 1, 1], [1, 0, 1], [1, 1, 1]];

export function levelsCase(seed) {
  const random = new Random(seed);
  const skips = LEVELS[Number(seed.split('-').at(-1)) % LEVELS.length];
  const bundler = random.chance(50);
  const packages = { i: { '1.0.0': {} }, w: { '1.0.0': {} }, k: { '1.0.0': { dependencies: { i: '*' }, bundleDependencies: ['i'], $bundled: { i: '1.0.0' } } }, s: {}, b: { '1.0.0': {} }, c: { '1.0.0': {}, '3.0.0': {} } };
  const link = (p, name, spec) => {
    const kind = random.weighted([[60, 'optionalDependencies'], [25, 'peerOptional'], [15, 'peerDependencies']]);
    if (kind === 'peerOptional') {
      (p.peerDependencies ??= {})[name] = spec;
      (p.peerDependenciesMeta ??= {})[name] = { optional: true };
    } else (p[kind] ??= {})[name] = spec;
    return p;
  };
  [1, 2, 3].forEach((level) => {
    const p = {};
    if (skips[level - 1]) p.os = ['win32'];
    if (bundler) Object.assign(p, { dependencies: { i: '*' }, bundleDependencies: ['i'], $bundled: { i: '1.0.0' } });
    else random.chance(60) ? (p.dependencies = { k: '*' }) : link(p, 'k', '*');
    packages.s[`${level}.0.0`] = p;
  });
  const optional = (level) => (skips[level - 1] || random.chance(40) ? 'optionalDependencies' : 'dependencies');
  const needs = (level, dependencies) => {
    const p = { dependencies };
    (p[optional(level)] ??= {}).s = `${level}.0.0`;
    return p;
  };
  packages.a = { '1.0.0': needs(2, { b: '2.0.0', c: '3.0.0' }) };
  packages.b['2.0.0'] = needs(3, { c: '2.0.0' });
  packages.c['2.0.0'] = random.chance(80) ? link({}, 's', '*') : {};
  if (random.chance(50)) link(packages.c['3.0.0'], 's', '*');
  packages.d = { '1.0.0': needs(1, {}) };
  packages.e = { '1.0.0': link({}, 's', '*') };
  const root = { name: 'project', version: '1.0.0' };
  const add = (name, section) => ((root[section] ??= {})[name] = '1.0.0');
  for (const name of ['a', 'd', 'b', 'c']) add(name, random.pick(SECTIONS));
  if (random.chance(50)) add('e', random.pick(SECTIONS));
  if (random.chance(40)) add('k', random.pick(SECTIONS));
  const files = { 'package.json': root };
  if (random.chance(30)) {
    root.workspaces = ['packages/*'];
    files['packages/x/package.json'] = { name: 'x', version: '1.0.0', [random.pick(SECTIONS)]: { a: '1.0.0' } };
  }
  const moved = random.pick(['a', 'd', 'b']);
  const from = SECTIONS.find((section) => root[section]?.[moved]);
  const to = random.pick(SECTIONS.filter((section) => section !== from));
  const edit = (section, name, value) => ({ file: 'package.json', key: [section, name], value });
  const steps = [
    { edits: [], run: ['ci'] },
    { edits: [], run: ['install'] },
    { edits: [edit('dependencies', 'w', '1.0.0')], run: ['install'] },
    { edits: [], run: ['install'] },
    { edits: [edit(from, moved, null), edit(to, moved, '1.0.0')], run: ['install'] },
    { edits: [], run: ['install'] },
  ];
  return { seed, npmrc: {}, publicTarballs: false, packages, files, steps };
}
