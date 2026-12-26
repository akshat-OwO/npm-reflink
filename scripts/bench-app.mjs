// Made-up packages in the shape of a real application's tree: direct dependencies such as a framework, a
// bundler and a linter with plugins that need it as a peer, then seven levels that share many packages.
import { Random } from './generated-parity/generate.mjs';

const LEVELS = 7;
const VERSIONS = 30;
const PLUGINS = 6;

const nameOf = (tree, level, index) => `${tree}-l${level}-${String(index).padStart(3, '0')}`;

function versionsOf(fields) {
  return Object.fromEntries(Array.from({ length: VERSIONS }, (_, minor) => [`1.${minor}.0`, fields]));
}

/**
 * `count` packages below `dependencies`. With `bundler`, one package of the deepest level has a bundle, which
 * the In-Process Resolver leaves to npm.
 */
export function makeAppTree(tree, count, { bundler = false } = {}) {
  const random = new Random(`bench-app:${tree}:${count}`);
  const packages = {};
  const perLevel = Math.floor(count / LEVELS);
  const levels = Array.from({ length: LEVELS }, (_, level) =>
    Array.from({ length: perLevel }, (_, index) => nameOf(tree, level, index)));
  const needs = new Map(levels.flat().map((name) => [name, {}]));
  for (let level = 1; level < LEVELS; level += 1) {
    for (const name of levels[level]) {
      // Each package has one dependent on the level above, and often more anywhere above.
      needs.get(random.pick(levels[level - 1]))[name] = '^1.0.0';
      for (let extra = random.int(0, 2); extra > 0; extra -= 1) {
        needs.get(random.pick(levels[random.int(0, level - 1)]))[name] = '^1.2.0';
      }
    }
  }
  const [linter, ...others] = levels[0];
  const peers = new Set(others.slice(0, PLUGINS));
  if (bundler) {
    const name = `${tree}-zz-bundler`;
    needs.get(levels[LEVELS - 1].at(-1))[name] = '^1.0.0';
    packages[`${tree}-zz-leaf`] = { '1.0.0': {} };
    packages[name] = {
      '1.0.0': {
        dependencies: { [`${tree}-zz-leaf`]: '1.0.0' },
        bundleDependencies: [`${tree}-zz-leaf`],
        $bundled: { [`${tree}-zz-leaf`]: '1.0.0' },
      },
    };
  }
  for (const [name, dependencies] of needs) {
    packages[name] = versionsOf({ dependencies, ...(peers.has(name) && { peerDependencies: { [linter]: '^1.0.0' } }) });
  }
  return { packages, dependencies: Object.fromEntries(levels[0].map((name) => [name, '^1.0.0'])) };
}
