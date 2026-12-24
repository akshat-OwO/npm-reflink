// `s` sits inside `t` and needs the `t` around it, so npm locks a link to it. `s` often doesn't fit the machine.
import { Random } from '../generated-parity/generate.mjs';

const SECTIONS = ['dependencies', 'devDependencies', 'optionalDependencies'];

export function linksCase(seed) {
  const random = new Random(seed);
  const outer = random.chance(25) ? 'talias' : 't';
  const spec = (version) => (outer === 't' ? version : `npm:t@${version}`);
  const bins = (p, name) => (random.chance(35) ? { ...p, bin: { [random.pick([name, 'tool'])]: 'cli.js' } } : p);
  const packages = {
    w: { '1.0.0': {}, '2.0.0': {} },
    z: { '1.0.0': {} },
    e: { '1.0.0': bins({}, 'e') },
    t: {
      '1.0.0': bins({ optionalDependencies: { s: '1.0.0' } }, 't'),
      '2.0.0': bins({ dependencies: { d: '1.0.0' } }, 't'),
    },
    d: { '1.0.0': bins({ dependencies: { [outer]: spec('1.0.0') } }, 'd'), '3.0.0': random.chance(40) ? { dependencies: { t: '2.0.0' } } : {} },
    s: { '1.0.0': bins({ dependencies: { [outer]: spec('^2.0.0') } }, 's'), '3.0.0': {} },
    h: { '1.0.0': { dependencies: { [outer]: spec('2.0.0') } } },
  };
  const skipped = packages.s['1.0.0'];
  if (random.chance(80)) skipped.os = [random.pick(['darwin', '!linux'])];
  if (random.chance(40)) skipped.dependencies.e = '1.0.0';
  if (random.chance(20)) Object.assign(packages.t['2.0.0'], { scripts: { install: 'node index.js' } });
  const root = { name: 'project', version: '1.0.0' };
  const add = (name, value, section = random.pick(SECTIONS)) => ((root[section] ??= {})[name] = value);
  if (random.chance(60)) add(outer, spec('2.0.0'));
  else add('h', '1.0.0');
  add('d', '3.0.0');
  if (random.chance(85)) add('s', '3.0.0');
  if (random.chance(30)) add('e', '1.0.0');
  add('w', '1.0.0', 'dependencies');
  add('z', '1.0.0', 'dependencies');
  const files = { 'package.json': root };
  if (random.chance(35)) {
    root.workspaces = ['packages/*'];
    files['packages/x/package.json'] = { name: 'x', version: '1.0.0', [random.pick(SECTIONS)]: { h: '1.0.0' } };
  }
  const edit = (file, key, value) => ({ file, key, value });
  const removed = [
    edit('package.json', ['dependencies', 'w'], null),
    edit('package-lock.json', ['packages', '', 'dependencies', 'w'], null),
    edit('package-lock.json', ['packages', 'node_modules/w'], null),
  ];
  const flags = random.chance(20) ? [random.pick(['--omit=dev', '--omit=optional'])] : [];
  const steps = [
    { edits: [], run: [random.pick(['ci', 'install']), ...flags] },
    { edits: [], run: ['install', ...flags] },
    { edits: removed, run: ['install', ...flags] },
    { edits: [], run: ['install', ...flags] },
    { edits: [edit('package.json', ['dependencies', 'w'], '2.0.0')], run: ['install', ...flags] },
    { edits: [], run: ['install'] },
    { edits: [], run: ['ci'] },
  ];
  return { seed, npmrc: {}, publicTarballs: false, packages, files, steps };
}
