// Known differences, so that a run fails only on new ones. A rule takes the differences between plain
// npm and npm-reflink after one step and returns the keys of those it explains. `known` is its open issue,
// or a short name when nobody plans to fix it. `docs` is the section that tells users about it. Keep each
// rule narrow, give it a case in known-cases.mjs, and delete both when the difference is gone.
//
// Three open issues need no rule, because no generated project has what they need: #249 (a workspace
// bin that is a symlink), #252 (an uncompressed tarball) and #253 (yarn.lock).

import path from 'node:path';
import { normalizeOutput } from '../nightly-parity/compare.mjs';
import { editManifest } from './generate.mjs';

const ACCEPTED = 'docs/platforms.md, "Small differences from npm"';

/** Compares two npm versions, for `sort`. */
export const order = (a, b) => a.localeCompare(b, 'en', { numeric: true });

/** `[key, { kind, path, at, text }]` of each difference. `at` is a JSON path in a lockfile. */
function entriesOf(found, ...kinds) {
  return [...found]
    .filter(([, { kind }]) => kinds.includes(kind))
    .map(([key, { kind, text }]) => {
      const [, path, at = ''] = key.split('\0');
      return [key, { kind, path, at, text }];
    });
}

const keysOf = (entries) => entries.map(([key]) => key);

function lockedPackages({ locks }, file = 'package-lock.json') {
  try {
    return JSON.parse(locks[file]).packages ?? {};
  } catch {
    return {};
  }
}

/** Where Node finds `name` from `location`, as lockfile paths. */
function resolveFrom(packages, location, name) {
  for (let from = location; ; from = from.slice(0, Math.max(from.lastIndexOf('/node_modules/'), 0))) {
    const candidate = `${from && `${from}/`}node_modules/${name}`;
    if (packages[candidate]) return candidate;
    if (from === '') return null;
  }
}

/** `locations`, and every package they depend on. */
function withDependencies(packages, locations) {
  const reached = new Set(locations);
  for (const location of reached) {
    const { dependencies, optionalDependencies, peerDependencies } = packages[location];
    for (const name of Object.keys({ ...dependencies, ...optionalDependencies, ...peerDependencies })) {
      const target = resolveFrom(packages, location, name);
      if (target) reached.add(target);
    }
  }
  return reached;
}

const isInstalled = ({ tree }, location) => tree.includes(`f ${location}/package.json `);

/** Locked packages that aren't in `node_modules`. */
function absentPackages(run) {
  const packages = lockedPackages(run);
  return Object.keys(packages).filter((at) => at && !packages[at].link && !isInstalled(run, at));
}

/** Optional packages for another platform that npm left out. */
function wrongPlatformPackages(run) {
  const packages = lockedPackages(run);
  return absentPackages(run).filter((at) => {
    const { optional, os, cpu, libc } = packages[at];
    return optional && (os || cpu || libc);
  });
}

/** Optional packages for another platform that npm left out, and what only optional packages need. */
function skippedPackages(run) {
  const packages = lockedPackages(run);
  return new Set([...withDependencies(packages, wrongPlatformPackages(run))].filter((at) => packages[at].optional || packages[at].devOptional));
}

/** The name a package is installed under. */
const packageName = (location) => location.slice(location.lastIndexOf('node_modules/') + 'node_modules/'.length);

/** Whether another package's tarball brings the one at `location`. npm doesn't always mark it `inBundle`. */
const isBundled = (packages, location) =>
  packages[location].inBundle ||
  (!packages[location].resolved &&
    Object.keys(packages).some((at) => packages[at].bundleDependencies && location.startsWith(`${at}/node_modules/`)));

/** Edits to a package.json that no finished `npm install` before this step has saved in the lockfile. */
function unsavedEdits(history) {
  const saved = history.slice(0, -1).findLastIndex(({ run, exit }) => run[0] === 'install' && exit === 0);
  return history.slice(saved + 1).flatMap(({ edits }) => edits.filter(({ file }) => file));
}

/** The root package.json at this step. */
const rootManifest = ({ files = {} }, history) =>
  history
    .flatMap(({ edits }) => edits)
    .filter(({ file }) => file === 'package.json')
    .reduce(editManifest, files['package.json'] ?? {});

/** Whether `engines` excludes the running Node. Only for `>=<major>`, the form the generator writes. */
const excludesNode = ({ engines }) =>
  Number(/^>=(\d+)$/.exec(engines?.node)?.[1] ?? 0) > Number(process.versions.node.split('.')[0]);

/** Whether `version` fits `range`. Only for the forms the generator writes. */
function fits(range, version) {
  return range.replace(/^npm:.+@/, '').split(' || ').some((set) =>
    set.split(' ').every((comparator) => {
      const [, operator, base] = /^(\^|~|>=|<|)(.*)$/.exec(comparator);
      if (base.includes('-')) return version === base;
      const given = base.split('.').filter((part) => /^\d+$/.test(part));
      const compared = order(version, [...given, 0, 0, 0].slice(0, 3).join('.'));
      if (operator === '<') return compared < 0;
      const major = given.findIndex((part) => part !== '0') + 1;
      const fixed = { '>=': 0, '^': major || given.length, '~': 2, '': 3 }[operator];
      return compared >= 0 && given.slice(0, fixed).every((part, at) => version.split('.')[at] === part);
    }),
  );
}

/** Differences in folders that npm has, without a file inside, and npm-reflink doesn't. */
function emptyFolders(found, { tree }) {
  const contents = tree.split('\n').filter((line) => !line.startsWith('d '));
  return entriesOf(found, 'node_modules').filter(
    ([, { path, text }]) => text.startsWith('- d ') && !contents.some((line) => line.includes(` ${path}/`)),
  );
}

const omitted = (run, type) => run.includes(`--omit=${type}`);

/** The file that a differing `.bin` link points to, or the `.bin` folder itself. */
function binOwner(text) {
  const [, at, target] = /^[-+] [dl] (\S+)(?: -> (\S+)| \d+)$/.exec(text) ?? [];
  return target ? path.posix.join(path.posix.dirname(at), target) : String(at);
}

const COUNTS = /^[-+] (?:(?:added|removed|changed|up to date)\b.*|\d+ packages? (?:is|are) looking for funding| {2}run `npm fund` for details|)$/;

const outputOf = ({ stdout }, workDir) => normalizeOutput(stdout, workDir).join('\n');

/** npm's output as the Fast-Path prints it, without the audit. */
const withoutAudit = (text) =>
  text
    .replace(/^(.*?),(?: and)? audited \d+ packages? in /m, (_, counts) => `${counts.replace(/, (?=\w+ \d+ packages?$)/, ', and ')} in `)
    .replace(/\nfound 0 vulnerabilities\n/, '');

const ADDED = /^added (\d+) packages?(?:, )?/m;

/** How many more packages npm-reflink says it added, or 0 when anything else differs. */
function moreAdded(npm, ours) {
  if (npm.replace(ADDED, '') !== ours.replace(ADDED, '')) return 0;
  const [before, after] = [npm, ours].map((text) => Number(ADDED.exec(text)?.[1] ?? 0));
  return after - before;
}

export const RULES = [
  {
    // An install straight from the lockfile runs no audit and prints npm's summary line without it.
    known: 'no audit on the Fast-Path',
    docs: 'docs/platforms.md, "Other limitations"',
    explains({ found, plain, reflink, path, workDir }) {
      if (!['done', 'noop'].includes(path.status)) return [];
      const stdout = entriesOf(found, 'stdout');
      if (withoutAudit(outputOf(plain, workDir)) === outputOf(reflink, workDir)) return keysOf(stdout);
      // Something else changes the summary line too. That is for another rule.
      return keysOf(stdout.filter(([, { text: line }]) => line === '- found 0 vulnerabilities'));
    },
  },
  {
    // npm 10 takes `optional` off a package that an optional one bundles.
    known: 300,
    explains({ found, plain, npmMajor, path }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const bundlers = Object.keys(packages).filter((at) => packages[at].bundleDependencies && packages[at].optional);
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["([^"]+)"\]\["optional"\]$/.exec(at)?.[1];
          if (!packages[location]?.inBundle || !text.endsWith(': (absent) -> true')) return false;
          return bundlers.some((bundler) => location.startsWith(`${bundler}/node_modules/`));
        }),
      );
    },
  },
  {
    // After npm resolved the tree and nothing had to be installed, the Hidden Lockfile keeps its old
    // flags. npm writes the ones it also saves in package-lock.json.
    known: 'old flags in the Hidden Lockfile',
    docs: ACCEPTED,
    explains({ found, plain, path }) {
      if (path.status !== 'noop' || !path.reason) return [];
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(dev|optional|devOptional|peer|extraneous)"\]$/.exec(at) ?? [];
          if (!field || !packages[location] || (field === 'extraneous' && packages[location].extraneous)) return false;
          return text.includes(`: ${packages[location][field] === true ? 'true' : '(absent)'} -> `);
        }),
      );
    },
  },
  {
    // After npm resolved the tree, bundled packages that nothing needs lose `extraneous`.
    known: 271,
    explains({ found, plain, path }) {
      if (!path.reason) return [];
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["([^"]+)"\]\["extraneous"\]$/.exec(at)?.[1];
          return packages[location]?.inBundle === true && text.endsWith(': true -> (absent)');
        }),
      );
    },
  },
  {
    // Before 11.6.2, a package that was skipped or left out keeps its bin names, so npm links nobody's.
    known: 'bin of a skipped package',
    docs: ACCEPTED,
    explains({ found, plain, npmVersion }) {
      if (order(npmVersion, '11.6.2') >= 0) return [];
      const packages = lockedPackages(plain);
      const claimed = new Set(
        absentPackages(plain).flatMap((location) => {
          const folder = location.slice(0, location.lastIndexOf('node_modules/') + 'node_modules/'.length);
          return Object.keys(packages[location].bin ?? {}).map((name) => `${folder}.bin/${name}`);
        }),
      );
      return keysOf(
        entriesOf(found, 'bin-links').filter(([, { text }]) => claimed.has(/^\+ l (\S+) -> /.exec(text)?.[1])),
      );
    },
  },
  {
    // npm keeps the folder of a workspace's `node_modules` when it has nothing to put there.
    known: 'empty node_modules of a workspace',
    docs: ACCEPTED,
    explains: ({ found, plain }) =>
      keysOf(emptyFolders(found, plain).filter(([, { path }]) => /^packages\/[^/]+\/node_modules(?:\/@[^/]+)?$/.test(path))),
  },
  {
    // When npm 11.6.1 replaces a package, it moves back what was in the old folder's `node_modules`. It
    // takes a package that `--omit` leaves out for one of those, and creates its folder.
    known: 'empty folder of an omitted package',
    docs: ACCEPTED,
    explains({ found, plain, npmVersion, run, history }) {
      if (npmVersion !== '11.6.1' || run[0] !== 'install' || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      const omits = (type) => omitted(run, type);
      const leftOut = absentPackages(plain).filter((at) => {
        const { dev, optional, devOptional, peer } = packages[at];
        const parent = at.slice(0, at.lastIndexOf('/node_modules/'));
        return (
          parent.includes('node_modules/') && packages[parent] && isInstalled(plain, parent) &&
          ((dev && omits('dev')) || (optional && omits('optional')) || (peer && omits('peer')) || (devOptional && omits('dev') && omits('optional')))
        );
      });
      const created = leftOut.map((at) => (packages[at].bundleDependencies ? `${at}/node_modules` : at));
      const belowParent = (path, at) => at === path || (at.startsWith(`${path}/`) && !isInstalled(plain, path));
      return keysOf(emptyFolders(found, plain).filter(([, { path }]) => created.some((at) => belowParent(path, at))));
    },
  },
  {
    // An install without a single package leaves `node_modules` with an empty Hidden Lockfile, if the
    // folder was there. The Fast-Path leaves neither.
    known: 'node_modules of an empty install',
    explains({ found, plain }) {
      const hidden = 'node_modules/.package-lock.json';
      const entries = plain.tree.split('\n').filter((line) => / node_modules[/ ]/.test(line));
      if (entries.length !== 2 || Object.keys(lockedPackages(plain, hidden)).length > 0) return [];
      return keysOf(
        entriesOf(found, 'node_modules', 'hidden-lockfile').filter(([, { text }]) => text.startsWith('- d node_modules ') || text.startsWith(`- f ${hidden} `)),
      );
    },
  },
  {
    // npm 11.3.0 to 11.6.1 lists the optional packages it skipped in the Hidden Lockfile, and counts them.
    // The ones that only a skipped package needs have no `ideallyInert`, and npm warns when they are deprecated.
    known: 'ideallyInert packages',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status }, workDir }) {
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const marked = Object.keys(hidden).filter((at) => hidden[at].ideallyInert);
      const skipped = (at) =>
        !isInstalled(plain, at) && marked.some((parent) => at === parent || at.startsWith(`${parent}/node_modules/`));
      const inert = Object.keys(hidden).filter(skipped);
      const entries = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return inert.includes(location) && text.endsWith(' -> (absent)');
      });
      if (entries.length === 0) return [];
      const warnings = inert.map((at) => `- npm warn deprecated ${hidden[at].name ?? packageName(at)}@${hidden[at].version}: `);
      const stderr = entriesOf(found, 'stderr').filter(([, { text }]) => warnings.some((warning) => text.startsWith(warning)));
      const [npm, ours] = [plain, reflink].map((run) => outputOf(run, workDir));
      // npm asks for their funding too. It audits what package-lock.json has, which is for other rules.
      const funded = inert.some((at) => hidden[at].funding);
      const relocked = entriesOf(found, 'package-lock').length > 0;
      const summary = (text) =>
        text
          .replace(/^up to date(, )?/m, (_, more) => (more ? 'added 0 packages, and ' : 'added 0 packages'))
          .replace(/\n+\d+ packages? (?:is|are) looking for funding\n.*\n*/, (block) => (funded ? '\n' : block))
          .replace(/ audited \d+ packages? /, (audited) => (relocked ? ' audited ' : audited))
          .trim();
      const fewer = -moreAdded(summary(['done', 'noop'].includes(status) ? withoutAudit(npm) : npm), summary(ours));
      return keysOf([...entries, ...stderr, ...(fewer > 0 && fewer <= inert.length ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // npm's two lockfiles disagree about a package whose bundler doesn't list it: only the Hidden
    // Lockfile has `inBundle`. After npm resolved the tree, npm-reflink's has it in neither.
    known: 'inBundle flag in the Hidden Lockfile',
    explains({ found, plain, path }) {
      if (path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
          return packages[location] && !packages[location].inBundle && text.endsWith(': true -> (absent)');
        }),
      );
    },
  },
  {
    // npm marks a package as bundled when a bundled one next to it needs it, even if the tarball lacks
    // it. It installs one that has a bundle itself, but doesn't count it.
    known: 'package missing from a bundle, with a bundle of its own',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status }, workDir, testCase }) {
      if (status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
        if (!packages[location]?.inBundle || !packages[location].bundleDependencies || !text.endsWith(': true -> (absent)')) return false;
        const parent = location.slice(0, location.lastIndexOf('/node_modules/'));
        const { name = packageName(parent), version, bundleDependencies } = packages[parent] ?? {};
        const { $bundled } = testCase.packages[name]?.[version] ?? {};
        return Boolean(bundleDependencies && $bundled) && !Object.hasOwn($bundled, packageName(location));
      });
      const more = moreAdded(outputOf(plain, workDir), outputOf(reflink, workDir));
      return keysOf(flags.length > 0 && more === flags.length ? [...flags, ...entriesOf(found, 'stdout')] : flags);
    },
  },
  {
    // On npm 10, `npm install` removes packages that became optional, such as an optional peer, when one
    // of them doesn't support this Node. npm keeps them.
    known: 275,
    explains({ found, plain, reflink, npmMajor, path }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const optional = (at) => packages[at].optional;
      const unsupported = Object.keys(packages).filter(
        (at) => optional(at) && [...withDependencies(packages, [at])].some((needed) => excludesNode(packages[needed])),
      );
      const kept = [...withDependencies(packages, unsupported)].filter((at) => optional(at) && !isInstalled(reflink, at));
      const inside = (path) => kept.some((at) => path === at || path.startsWith(`${at}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
        if (kind === 'bin-links') return text.startsWith('- ') && inside(binOwner(text));
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return locked ? inside(locked) && text.endsWith(' -> (absent)') : text.startsWith('- ') && inside(file);
      });
      if (files.length === 0) return [];
      return keysOf([...files, ...entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text))]);
    },
  },
  {
    // npm prints both kinds of warning while it extracts packages, and the Extract Hook is faster.
    known: 'order of tarball warnings',
    explains({ found, plain, reflink, npmMajor, workDir, testCase }) {
      if (npmMajor !== 10 && testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      const [npm, ours] = [plain, reflink].map(({ stderr }) => {
        const lines = normalizeOutput(stderr, workDir);
        const tarball = lines.filter((line) => line.startsWith('npm warn tarball ')).sort();
        const rest = lines.filter((line) => !line.startsWith('npm warn tarball '));
        const text = [...tarball, ...rest, ''].join('\n');
        return { tarball: tarball.length, text: text.replace(/(?:^npm warn deprecated .*\n){2,}/gm, (block) => block.split('\n').sort().join('\n')) };
      });
      return npm.tarball > 0 && npm.text === ours.text ? keysOf(entriesOf(found, 'stderr')) : [];
    },
  },
  {
    // With `linked`, npm also counts a package it didn't add, below a skipped optional one.
    known: 'added count with linked',
    explains({ found, plain, reflink, path, workDir, testCase }) {
      if (path.status !== 'done-after-resolve' || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      return moreAdded(outputOf(plain, workDir), outputOf(reflink, workDir)) < 0 ? keysOf(entriesOf(found, 'stdout')) : [];
    },
  },
  {
    // When `npm ci` replaces an earlier install, npm 10.8 leaves the packages in a workspace's own
    // `node_modules` out of the count, and calls the ones they bundle extraneous.
    known: 'second npm ci over a workspace on npm 10',
    explains({ found, plain, reflink, npmMajor, path, run, workDir }) {
      if (npmMajor !== 10 || path.status !== 'done' || run[0] !== 'ci') return [];
      const packages = lockedPackages(plain);
      const nested = Object.keys(packages).filter((at) => /^packages\/[^/]+\/node_modules\//.test(at));
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["extraneous"\]$/.exec(at)?.[1];
        return nested.includes(location) && packages[location].inBundle && text.endsWith(': true -> (absent)');
      });
      const more = moreAdded(withoutAudit(outputOf(plain, workDir)), outputOf(reflink, workDir));
      return keysOf([...flags, ...(more > 0 && more <= nested.length ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // A package bundles its own dependent, whose dependency is in the tarball too. npm counts that
    // one as added. npm-reflink says `inBundle` in the Hidden Lockfile, as `npm ci` does.
    known: 'bundled package counted as added',
    explains({ found, plain, reflink, path, workDir }) {
      if (!['done', 'done-after-resolve'].includes(path.status)) return [];
      const packages = lockedPackages(plain);
      // npm can leave a bundled package out of package-lock.json.
      const installed = lockedPackages(plain, 'node_modules/.package-lock.json');
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
        return installed[location] && isBundled(installed, location) && text.endsWith(': (absent) -> true');
      });
      const npm = outputOf(plain, workDir);
      const fewer = -moreAdded(path.status === 'done' ? withoutAudit(npm) : npm, outputOf(reflink, workDir));
      const unmarked = Object.keys(packages).filter((at) => at !== '' && !packages[at].inBundle && isBundled(packages, at));
      if (fewer <= 0 || fewer > Math.max(flags.length, unmarked.length)) return keysOf(flags);
      return keysOf([...flags, ...entriesOf(found, 'stdout')]);
    },
  },
  {
    // The lockfile has an extraneous entry where an optional peer resolves to. npm-reflink skips it. It
    // takes the root's dev package of that name for more than a dev package, and what the extraneous
    // one needs for less.
    known: 284,
    explains({ found, plain, reflink, npmMajor, path, run }) {
      if (npmMajor === 10 || path.status !== 'done') return [];
      const packages = lockedPackages(plain);
      const extraneous = Object.keys(packages).flatMap((from) =>
        Object.entries(packages[from].peerDependenciesMeta ?? {})
          .filter(([, { optional }]) => optional)
          .map(([name]) => resolveFrom(packages, from, name))
          .filter((at) => packages[at]?.extraneous),
      );
      const roots = extraneous.map((at) => `node_modules/${packageName(at)}`).filter((at) => packages[at]?.dev);
      const added = [...withDependencies(packages, roots)].filter((at) => packages[at].dev || !(packages[at].optional || packages[at].devOptional));
      const lost = [...withDependencies(packages, extraneous)].filter((at) => packages[at].devOptional);
      const explainedBy = (locations, without, [sign, gained, dropped]) => {
        const missing = locations.filter((at) => !isInstalled(without, at));
        const inside = (file) => missing.some((at) => file === at || file.startsWith(`${at}/`));
        const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(dev|devOptional)"\]$/.exec(at) ?? [];
          return locations.includes(location) && text.endsWith(field === gained ? ': (absent) -> true' : field === dropped && ': true -> (absent)');
        });
        if (!omitted(run, 'dev')) return flags;
        const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
          if (kind === 'bin-links') return text.startsWith(sign) && inside(binOwner(text));
          const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
          if (!locked) return text.startsWith(sign) && inside(file);
          return missing.includes(locked) && (sign === '+' ? text.includes(': (absent) -> ') : text.endsWith(' -> (absent)'));
        });
        return [...flags, ...files];
      };
      const explained = [...explainedBy(added, plain, ['+', 'devOptional', 'dev']), ...explainedBy(lost, reflink, ['-', 'dev', 'devOptional'])];
      const files = explained.some(([, { text }]) => /^[-+] f /.test(text));
      return keysOf([...explained, ...(files ? entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text)) : [])]);
    },
  },
  {
    // npm 10 downloads what a skipped optional package depends on, so it warns about it too.
    known: 'deprecated package below a skipped one on npm 10',
    explains({ found, plain, npmMajor }) {
      if (npmMajor !== 10) return [];
      const packages = lockedPackages(plain);
      const warnings = [...skippedPackages(plain)]
        .filter((location) => packages[location].deprecated)
        .map((location) => {
          const name = packages[location].name ?? location.slice(location.lastIndexOf('node_modules/') + 'node_modules/'.length);
          return `- npm warn deprecated ${name}@${packages[location].version}: ${packages[location].deprecated}`;
        });
      return keysOf(entriesOf(found, 'stderr').filter(([, { text }]) => warnings.includes(text.replace(/ \(\d+ times\)$/, ''))));
    },
  },
  {
    // With `linked`, npm 10.8 can't read the package.json of a workspace that an earlier install added.
    // Both sides fail. How far npm got decides what is left in `.store` and which tarballs it warned about.
    known: 'links left by a failed install with linked',
    explains({ found, plain, reflink, npmMajor, path, testCase }) {
      if (npmMajor !== 10 || path.status !== 'fallback' || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      if (!(plain.exit > 0 && plain.exit === reflink.exit && plain.stderr.includes('npm error code ENOENT'))) return [];
      const left = entriesOf(found, 'bin-links').filter(([, { text }]) => /^[-+] l node_modules\/\.store\//.test(text));
      const warnings = entriesOf(found, 'stderr').filter(([, { text }]) => /^- npm warn (?:tar ENOENT: Cannot cd into|tarball tarball data for) /.test(text));
      return keysOf([...left, ...warnings]);
    },
  },
  {
    // Two packages in a bundle have a command of the same name. npm makes the file of both executable,
    // npm-reflink only the one that `.bin` links to.
    known: 'mode of a bundled bin without a link',
    docs: ACCEPTED,
    explains({ found, plain, reflink }) {
      const packages = lockedPackages(plain);
      const linked = [plain, reflink].flatMap(({ tree }) =>
        [...tree.matchAll(/^l (\S+\/\.bin\/\S+) -> (\S+)/gm)].map(([, link, target]) => path.posix.join(path.posix.dirname(link), target)),
      );
      const unlinked = Object.keys(packages)
        .filter((at) => isBundled(packages, at))
        .flatMap((at) => Object.values(packages[at].bin ?? {}).map((file) => path.posix.join(at, file)))
        .filter((file) => !linked.includes(file));
      return keysOf(
        entriesOf(found, 'node_modules').filter(([, { text }]) => unlinked.includes(/^~ (\S+): mode 0755 -> 0644$/.exec(text)?.[1])),
      );
    },
  },
  {
    // On npm 10, package-lock.json doesn't get what a package bundles when a skipped one needs it, and
    // another version of a skipped package that bundles something can get `dev`.
    known: 288,
    explains({ found, plain, npmMajor, path: { status } }) {
      if (npmMajor !== 10 || !['done-after-resolve', 'noop'].includes(status)) return [];
      const packages = lockedPackages(plain);
      const absent = new Set(absentPackages(plain));
      const bundlers = [...skippedPackages(plain)].filter((at) => absent.has(at) && packages[at].bundleDependencies);
      return keysOf(
        entriesOf(found, 'package-lock', 'hidden-lockfile').filter(([, { kind, at, text }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\](?:\["(\w+)"\])?$/.exec(at) ?? [];
          if (!packages[location]) return false;
          if (field === 'dev') return text.endsWith(': (absent) -> true') && bundlers.some((bundler) => packageName(bundler) === packageName(location));
          if (field || kind !== 'package-lock' || !isBundled(packages, location) || !text.endsWith(' -> (absent)')) return false;
          return bundlers.some((bundler) => location.startsWith(`${bundler}/node_modules/`));
        }),
      );
    },
  },
  {
    // `npm install` links a workspace's changed `bin`. npm still links the old one, and the new one in
    // the next install.
    known: 291,
    explains({ found, plain, reflink, path: { status }, run, history, testCase }) {
      if (!['done-after-resolve', 'noop'].includes(status) || run[0] !== 'install') return [];
      const edits = unsavedEdits(history);
      const changed = Object.entries(testCase.files ?? {})
        .filter(([file]) => edits.some((edit) => edit.file === file && edit.key[0] === 'bin'))
        .map(([file, { name }]) => ({ folder: path.posix.dirname(file), name }))
        .filter(({ folder }) => folder !== '.');
      const targets = ({ name, folder }) => [`../${name}/`, `../${folder}/`];
      const files = entriesOf(found, 'bin-links', 'project-files').filter(([, { kind, text }]) =>
        changed.some((workspace) =>
          kind === 'bin-links'
            ? targets(workspace).some((target) => text.includes(` ${target}`))
            : text.startsWith(`~ ${workspace.folder}/`) && text.endsWith(': mode 0644 -> 0755'),
        ),
      );
      const [npm, ours] = [plain, reflink].map(({ stdout }) => Number(/\bchanged (\d+) package/.exec(stdout)?.[1] ?? 0));
      if (files.length === 0 && !(npm > ours && npm - ours <= changed.length)) return [];
      const folder = entriesOf(found, 'bin-links').filter(([, { text }]) => /^\+ d (?:\S+\/)?node_modules\/\.bin 0755$/.test(text));
      const counts = entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text));
      return keysOf([...files, ...folder, ...counts]);
    },
  },
  {
    // npm warns about a deprecated package that another one bundles when it had to look it up.
    known: 'deprecated package in a bundle',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status } }) {
      if (status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const warnedFor = (text) => (at) =>
        text.startsWith(`- npm warn deprecated ${packages[at].name ?? packageName(at)}@${packages[at].version}: `);
      return keysOf(
        entriesOf(found, 'stderr').filter(([, { text }]) => {
          const warned = Object.keys(packages).filter(warnedFor(text));
          // npm warns once for each copy, so npm-reflink still has to warn about one from the registry.
          const fetched = warned.some((at) => !isBundled(packages, at));
          return warned.some((at) => isBundled(packages, at)) && (!fetched || reflink.stderr.includes(text.slice(2)));
        }),
      );
    },
  },
  {
    // The registry has an empty object or list as `deprecated`. npm warns, but doesn't save the value.
    known: 'deprecated value npm does not save',
    docs: ACCEPTED,
    explains({ found, path: { status }, testCase }) {
      if (status !== 'done-after-resolve') return [];
      const warnings = Object.entries(testCase.packages).flatMap(([name, versions]) =>
        Object.entries(versions)
          .filter(([, { deprecated }]) => deprecated && typeof deprecated === 'object' && Object.keys(deprecated).length === 0)
          .map(([version, { deprecated }]) => `- npm warn deprecated ${name}@${version}: ${deprecated}`.trimEnd()),
      );
      return keysOf(entriesOf(found, 'stderr').filter(([, { text }]) => warnings.includes(text.trimEnd())));
    },
  },
  {
    // The Hidden Lockfile has a bundled package's own `bundleDependencies` in another order.
    known: 'order of bundleDependencies in the Hidden Lockfile',
    explains({ found }) {
      const sorted = (list) => JSON.stringify(JSON.parse(list).sort());
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const [, npm, ours] = /\]: (\[[^\]]*\]) -> (\[[^\]]*\])$/.exec(text) ?? [];
          return npm !== undefined && at.endsWith('["bundleDependencies"]') && sorted(npm) === sorted(ours);
        }),
      );
    },
  },
  {
    // `npm ci` can reject a lockfile that npm wrote itself: for a bundled package that needs a dist-tag
    // of another one, and for an override of a package that nothing installs. npm-reflink installs it.
    known: 'npm ci rejects its own lockfile',
    docs: ACCEPTED,
    explains({ found, plain, reflink, run, path: { status }, history, testCase }) {
      if (run[0] !== 'ci' || status !== 'done' || plain.exit !== 1 || reflink.exit !== 0) return [];
      if (!plain.stderr.includes('npm error code EUSAGE') || unsavedEdits(history).length > 0) return [];
      const complaints = [...plain.stderr.matchAll(/^npm error (?:Missing|Invalid): (.*)$/gm)].map(([, text]) => text);
      const packages = Object.values(lockedPackages(reflink));
      const tagged = packages
        .filter(({ inBundle }) => inBundle)
        .flatMap(({ dependencies }) => Object.entries(dependencies ?? {}))
        .filter(([, spec]) => spec === 'latest')
        .map(([name]) => name);
      const overridden = JSON.stringify(rootManifest(testCase, history).overrides ?? {});
      const explained = (text) => {
        const [, name] = /^(\S[^@]*)@\S* from lock file$/.exec(text) ?? [];
        return overridden.includes(JSON.stringify(name)) || tagged.includes(name);
      };
      return complaints.length > 0 && complaints.every(explained) ? [...found.keys()] : [];
    },
  },
  {
    // A tarball ships a package with a dependency in the wrong version. npm-reflink saves the right
    // version in package-lock.json when npm skips it, and `inBundle` on what is next to it. npm saves
    // neither, and can warn about its own lockfile.
    known: 298,
    explains({ found, plain, reflink, path: { status } }) {
      if (!['done-after-resolve', 'noop'].includes(status)) return [];
      const [packages, ours] = [plain, reflink].map((run) => lockedPackages(run));
      const absent = new Set(absentPackages(reflink));
      const parentOf = (at) => at.slice(0, at.lastIndexOf('/node_modules/'));
      const entries = entriesOf(found, 'package-lock').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        if (!ours[location]?.optional || !absent.has(location) || !text.includes(': (absent) -> ')) return false;
        const { dependencies, optionalDependencies } = packages[parentOf(location)] ?? {};
        const range = { ...dependencies, ...optionalDependencies }[packageName(location)];
        return range !== undefined && fits(range, ours[location].version) && isBundled(packages, parentOf(location));
      });
      if (entries.length === 0) return [];
      const bundlers = entries.map(([, { at }]) => parentOf(parentOf(/^\["packages"\]\["([^"]+)"\]$/.exec(at)[1])));
      const flags = entriesOf(found, 'package-lock').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
        return location && isBundled(packages, location) && bundlers.includes(parentOf(location)) && text.endsWith(': (absent) -> true');
      });
      const damaged = /^- npm warn reify (?:invalid or damaged lockfile detected|please re-try this operation|so that the damage can|a fresh install with no lockfile)/;
      return keysOf([...entries, ...flags, ...entriesOf(found, 'stderr').filter(([, { text }]) => damaged.test(text))]);
    },
  },
  {
    // A package has an optional dependency that isn't published, and npm 10 calculates every flag again.
    // npm-reflink keeps the lockfile's, which lack some. With `--omit`, it installs those packages.
    known: 299,
    explains({ found, plain, npmMajor, path: { status }, run }) {
      if (npmMajor !== 10 || status !== 'done') return [];
      const packages = lockedPackages(plain);
      const unpublished = Object.keys(packages).some((at) =>
        Object.keys(packages[at].optionalDependencies ?? {}).some((name) => !packages[resolveFrom(packages, at, name)]),
      );
      if (!unpublished) return [];
      const { devDependencies = {}, optionalDependencies = {} } = packages[''];
      const bundledToo = (name) => Object.keys(packages).some((at) => packages[at].inBundle && packageName(at) === name);
      const unmarkedFrom = (dependencies) => {
        const roots = Object.keys(dependencies).filter(bundledToo).map((name) => `node_modules/${name}`);
        return [...withDependencies(packages, roots.filter((at) => packages[at]))].filter(
          (at) => !['dev', 'optional', 'devOptional', 'peer'].some((flag) => packages[at][flag]),
        );
      };
      const unmarked = unmarkedFrom({ ...devDependencies, ...optionalDependencies });
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["(?:dev|optional)"\]$/.exec(at)?.[1];
        return unmarked.includes(location) && text.endsWith(': true -> (absent)');
      });
      const missing = unmarkedFrom({ ...(omitted(run, 'dev') && devDependencies), ...(omitted(run, 'optional') && optionalDependencies) }).filter(
        (at) => !isInstalled(plain, at),
      );
      const inside = (file) => missing.some((at) => file === at || file.startsWith(`${at}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
        if (kind === 'bin-links') return text.startsWith('+ ') && inside(binOwner(text));
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return locked ? missing.includes(locked) && text.includes(': (absent) -> ') : text.startsWith('+ ') && inside(file);
      });
      return keysOf([...flags, ...files, ...(files.length > 0 ? entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text)) : [])]);
    },
  },
];

/**
 * Splits differences into the unknown ones and the rules that explain the rest. `diverged` says that
 * a known one left other files behind, so later steps no longer start from the same project.
 */
export function splitKnown(context) {
  const unknown = new Map(context.found);
  const known = [];
  let diverged = false;
  for (const { known: name, explains } of RULES) {
    const keys = [...new Set(explains({ ...context, found: unknown }))];
    if (keys.length === 0) continue;
    known.push(name);
    for (const key of keys) {
      diverged ||= !['stdout', 'stderr'].includes(unknown.get(key).kind);
      unknown.delete(key);
    }
  }
  return { unknown, known, diverged };
}
