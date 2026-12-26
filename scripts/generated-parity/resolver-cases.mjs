// Projects the In-Process Resolver is made for: no peers, bundles, overrides, workspaces or aliases. Most
// projects of generate.mjs have one of these, so few of their installs reach the resolver.
//
// The first `npm install` fills the npm cache. The later ones find `package-lock.json` missing or out of
// date while every packument is still fresh.

import { generateCase, Random, SECTIONS } from './generate.mjs';

export const RESOLVER_SEED = 'resolver:';

const UNMODELED = ['peerDependencies', 'peerDependenciesMeta', 'bundleDependencies', '$bundled', 'overrides', 'workspaces'];

const isAlias = (range) => typeof range === 'string' && range.startsWith('npm:');

function simplify(manifest, packages) {
  for (const key of UNMODELED) delete manifest[key];
  for (const section of SECTIONS) {
    for (const [name, range] of Object.entries(manifest[section] ?? {})) {
      if (isAlias(range) || !packages[name]) delete manifest[section][name];
    }
  }
  return manifest;
}

export function resolverCase(seed) {
  const testCase = generateCase(seed);
  const random = new Random(`${seed}:steps`);
  const { packages } = testCase;
  for (const versions of Object.values(packages)) {
    for (const manifest of Object.values(versions)) simplify(manifest, packages);
  }
  const install = (edits) => {
    const omit = random.weighted([[75, []], [15, ['--omit=dev']], [10, ['--omit=optional']]]);
    return { edits, run: ['install', ...omit] };
  };
  const withoutLockfile = [{ remove: 'package-lock.json' }, { remove: 'node_modules' }];
  const edited = testCase.steps
    .map(({ edits }) => edits.filter(({ file, key, value }) => file === 'package.json' && SECTIONS.includes(key[0]) && !UNMODELED.includes(key[0]) && !isAlias(value)))
    .filter((edits) => edits.length > 0)
    .map((edits) => install([...edits, ...(random.chance(20) ? [{ remove: 'node_modules' }] : [])]));
  return {
    ...testCase,
    npmrc: {},
    publicTarballs: false,
    files: { 'package.json': simplify(testCase.files['package.json'], packages) },
    steps: [
      { edits: [{ remove: 'package-lock.json' }], run: ['install'] },
      install(withoutLockfile),
      ...edited,
      ...(random.chance(40) ? [install(withoutLockfile)] : []),
    ],
  };
}
