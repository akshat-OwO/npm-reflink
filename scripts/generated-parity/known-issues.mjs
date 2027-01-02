// Known differences, so that a run fails only on new ones. A rule takes the differences between plain
// npm and npm-reflink after one step and returns the keys of those it explains. `known` is its open issue,
// or a short name when nobody plans to fix it. `docs` is the section that tells users about it. Keep each
// rule narrow, give it a case in known-cases.mjs, and delete both when the difference is gone.
//
// Two open issues need no rule, because no generated project has what they need: #249 (a workspace
// bin that is a symlink) and #252 (an uncompressed tarball).

import path from 'node:path';
import { normalizeOutput } from '../nightly-parity/compare.mjs';
import { editManifest } from './generate.mjs';
import { publishedManifest } from './registry.mjs';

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

// What an install that fails leaves different. Other files of the project aren't npm's to change.
const INSTALL_EFFECTS = ['exit', 'stdout', 'stderr', 'node_modules', 'bin-links', 'hidden-lockfile', 'package-lock'];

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

/** `locations`, and every package they depend on, not through a package in `without`. */
function withDependencies(packages, locations, without = []) {
  const reached = new Set(locations);
  for (const location of reached) {
    const { dependencies, devDependencies, optionalDependencies, peerDependencies } = packages[location];
    for (const name of Object.keys({ ...dependencies, ...devDependencies, ...optionalDependencies, ...peerDependencies })) {
      const target = resolveFrom(packages, location, name);
      if (target && !without.includes(target)) reached.add(target);
    }
  }
  return reached;
}

const isInstalled = ({ tree }, location) => tree.includes(`f ${location}/package.json `);

/** Whether the `previous` step already installed the package `packages` has at a location. */
function unchangedSince(previous, packages, edits) {
  const before = lockedPackages(previous, 'node_modules/.package-lock.json');
  const isDeleted = (at) => edits.some(({ remove }) => remove && `${at}/`.startsWith(`${remove}/`));
  const isSame = (at) => ['version', 'resolved', 'integrity'].every((field) => before[at][field] === packages[at][field]);
  return (at) => Boolean(before[at]) && isInstalled(previous, at) && !isDeleted(at) && isSame(at);
}

/** Locked packages that aren't in `node_modules`. */
function absentPackages(run) {
  const packages = lockedPackages(run);
  return Object.keys(packages).filter((at) => at && !packages[at].link && !isInstalled(run, at));
}

const isForOtherPlatform = ({ os, cpu, libc }) => Boolean(os || cpu || libc);

/** Whether `engines` excludes the running Node. Only for `>=<major>`, the form the generator writes. */
const excludesNode = ({ engines }) =>
  Number(/^>=(\d+)$/.exec(engines?.node)?.[1] ?? 0) > Number(process.versions.node.split('.')[0]);

/** Optional packages that npm left out because `excludes` says so: by default, those for another platform. */
function excludedPackages(run, excludes = isForOtherPlatform) {
  const packages = lockedPackages(run);
  return absentPackages(run).filter((at) => packages[at].optional && excludes(packages[at]));
}

/** The packages of `excludedPackages`, and what only optional packages need. */
function skippedPackages(run, excludes) {
  const packages = lockedPackages(run);
  const optional = (at) => Boolean(packages[at]?.optional || packages[at]?.devOptional);
  const seeds = new Set(excludedPackages(run, excludes));
  for (let changed = true; changed; ) {
    changed = false;
    for (const at of Object.keys(packages)) {
      if (!at || seeds.has(at) || !optional(at) || isInstalled(run, at)) continue;
      const required = Object.keys(packages[at].dependencies ?? {});
      if (required.some((name) => seeds.has(resolveFrom(packages, at, name)))) {
        seeds.add(at);
        changed = true;
      }
    }
  }
  return new Set([...withDependencies(packages, seeds)].filter(optional));
}

/** Whether npm may leave out this package because of the platform or its `engines`. */
const maySkip = ({ optional, devOptional, os, cpu, libc, engines }) => Boolean((optional || devOptional) && (os || cpu || libc || engines));

/** The name a package is installed under. */
const packageName = (location) => location.slice(location.lastIndexOf('node_modules/') + 'node_modules/'.length);

/** Whether another package in the lockfile has, in any version, a command of the one at `location`. */
function sharesCommand({ packages: published }, packages, location) {
  const nameOf = (at) => packages[at].name ?? packageName(at);
  const others = new Set(Object.keys(packages).filter((at) => at.includes('node_modules/')).map(nameOf));
  others.delete(nameOf(location));
  return Object.entries(published).some(
    ([name, versions]) =>
      others.has(name) && Object.values(versions).some(({ bin }) => Object.keys(bin ?? {}).some((command) => command in packages[location].bin)),
  );
}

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

/** Packages that npm 11.3.0 to 11.6.1 skipped, but lists in the Hidden Lockfile: `ideallyInert` ones, what is below them, and what only they need. */
function inertPackages(run) {
  const hidden = lockedPackages(run, 'node_modules/.package-lock.json');
  const marked = Object.keys(hidden).filter((at) => hidden[at].ideallyInert);
  const reached = withDependencies(hidden, marked);
  return Object.keys(hidden).filter(
    (at) =>
      !isInstalled(run, at) &&
      (reached.has(at) || marked.some((parent) => at.startsWith(`${parent}/node_modules/`))),
  );
}

const omitted = (run, type) => run.includes(`--omit=${type}`);

/** Whether the `--omit` options leave out a package with these lockfile flags. */
const isOmitted = ({ dev, optional, devOptional, peer }, run) => {
  const omits = (type) => omitted(run, type);
  return (dev && omits('dev')) || (optional && omits('optional')) || (peer && omits('peer')) || (devOptional && omits('dev') && omits('optional'));
};

/** The file that a differing `.bin` link points to, or the `.bin` folder itself. */
function binOwner(text) {
  const [, at, target] = /^[-+] [dl] (\S+)(?: -> (\S+)| \d+)$/.exec(text) ?? [];
  return target ? path.posix.join(path.posix.dirname(at), target) : String(at);
}

const outputOf = ({ stdout }, workDir) => normalizeOutput(stdout, workDir, 'stdout').join('\n');

/** npm's output as the Fast-Path prints it, without the audit. */
const withoutAudit = (text) =>
  text
    .replace(/^(.*?),(?: and)? audited \d+ packages? in /m, (_, counts) => `${counts.replace(/, (?=\w+ \d+ packages?$)/, ', and ')} in `)
    .replace(/\nfound 0 vulnerabilities\n/, '');

const ADDED = /^(?:up to date|added (\d+) packages?)(?:, (?:and )?)?/m;

/** How many more packages npm-reflink says it added, or 0 when anything else differs. */
function moreAdded(npm, ours) {
  if (npm.replace(ADDED, '') !== ours.replace(ADDED, '')) return 0;
  const [before, after] = [npm, ours].map((text) => Number(ADDED.exec(text)?.[1] ?? 0));
  return after - before;
}

const SUMMARY = /^(?:up to date|(?:added|removed|changed) \d+ packages?)(?:, (?:and )?(?:removed|changed|audited) \d+ packages?)* in \S+$/m;

/** The counts of npm's summary line, and the output without that line. */
function summaryCounts(text) {
  const line = SUMMARY.exec(text)?.[0] ?? '';
  const count = (verb) => Number(new RegExp(`\\b${verb} (\\d+)`).exec(line)?.[1] ?? 0);
  return { added: count('added'), removed: count('removed'), changed: count('changed'), audited: count('audited'), rest: text.replace(SUMMARY, '') };
}

const sameCounts = (before, after, ...names) => ['rest', ...names].every((name) => before[name] === after[name]);

/** Whether `to` is at least `from`, and at most `limit` more. */
const growsBy = (from, to, limit) => to >= from && to - from <= limit;

/** The required dependency scripts that failed in a run, in npm's order, from what they recorded. */
function requiredFailures({ trace = [] }, { packages = {} }, locked) {
  return trace
    .map(({ event, cwd, args }) => {
      const [name, script] = event.split(':');
      const at = cwd.slice(cwd.indexOf('node_modules/'));
      const version = locked[at]?.version;
      return { at, cwd, script, event, code: Number(args[1]), id: `${name}@${version}`, optional: locked[at]?.optional, command: packages[name]?.[version]?.scripts?.[script] };
    })
    .filter(({ code, command, optional }) => code !== 0 && command && !optional)
    .sort((a, b) => a.at.localeCompare(b.at, 'en'));
}

/** What npm prints for one failed script. The recorder prints the event. */
const npmErrorBlock = ({ code, cwd, command, event }) =>
  [`code ${code}`, `path ${cwd}`, 'command failed', `command <work>/script-shell -c ${command}`, event].map((line) => `npm error ${line}\n`).join('');

/** What npm-reflink prints below it for the others. */
const otherFailures = (failures) =>
  [
    `${failures.length} more install script${failures.length === 1 ? '' : 's'} failed:`,
    ...failures.map(({ id, script, code, event }) => `  ${id} (${script}, exit code ${code}): ${event}`),
  ].map((line) => `npm error npm-reflink ${line}\n`).join('');

export const RULES = [
  {
    // npm prints and exits with the failure it notices first. npm-reflink can notice another one first,
    // and lists the others below npm's error.
    known: 'several failed install scripts',
    docs: ACCEPTED,
    explains({ found, plain, reflink, workDir, testCase }) {
      const [npmFailed, ourFailed] = [plain, reflink].map((run) => requiredFailures(run, testCase, lockedPackages(run)));
      if (npmFailed.length < 2 || ourFailed.length < 2) return [];
      const [npm, ours] = [plain, reflink].map(({ stderr }) => normalizeOutput(stderr, workDir).join('\n'));
      const named = npmFailed.find((failure) => failure.code === plain.exit && npm.includes(npmErrorBlock(failure)));
      const first = ourFailed.find((failure) => failure.code === reflink.exit && ours.includes(npmErrorBlock(failure)));
      if (!named || !first) return [];
      const listed = npmErrorBlock(first) + otherFailures(ourFailed.filter((failure) => failure !== first));
      if (npm.replace(npmErrorBlock(named), () => listed) !== ours) return [];
      return keysOf(entriesOf(found, 'stderr', 'exit'));
    },
  },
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
    // A root override that only has rules for the dependencies of a package. When a workspace needs
    // another version of that package than the root has, npm leaves out the workspace's own copy.
    known: 'workspace copy of an overridden package',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status, reason }, npmVersion, run, history, workDir, testCase }) {
      if (order(npmVersion, '11.3.0') < 0 || order(npmVersion, '11.14.0') >= 0) return [];
      const packages = lockedPackages(plain);
      const fitsRoot = (range, name) => !/^(?:npm:|latest$)/.test(range) && fits(range, packages[`node_modules/${name}`].version);
      const ruled = Object.entries(rootManifest(testCase, history).overrides ?? {})
        .filter(([name, rule]) => typeof rule === 'object' && !('.' in rule) && packages[`node_modules/${name}`])
        .map(([name]) => name);
      const copies = Object.keys(packages)
        .filter((at) => at && !at.includes('node_modules/'))
        .flatMap((folder) => {
          const { dependencies, devDependencies, optionalDependencies } = packages[folder];
          const ranges = { ...devDependencies, ...dependencies, ...optionalDependencies };
          return ruled.filter((name) => ranges[name] && !fitsRoot(ranges[name], name)).map((name) => `${folder}/node_modules/${name}`);
        })
        .filter((at) => packages[at] && !isInstalled(plain, at) && isInstalled(reflink, at))
        .filter((at) => !isOmitted(packages[at], run) && !maySkip(packages[at]));
      const belongs = (file) => copies.some((at) => file === at || file.startsWith(`${at}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links').filter(([, { kind, path: file, text }]) => {
        if (!text.startsWith('+ ')) return false;
        if (kind === 'bin-links' && text.startsWith('+ l ')) return belongs(binOwner(text));
        const isParent = copies.some((at) => at.startsWith(`${file}/`) || file === `${at.slice(0, at.indexOf('node_modules/'))}node_modules/.bin`);
        return belongs(file) || (text.startsWith('+ d ') && isParent);
      });
      if (files.length === 0) return [];
      const restored = Object.keys(packages).filter(belongs).length;
      const [npm, ours] = [plain, reflink].map((side) => outputOf(side, workDir));
      const [before, after] = [['done', 'noop'].includes(status) && !reason ? withoutAudit(npm) : npm, ours].map(summaryCounts);
      const addedMore =
        sameCounts(before, after, 'removed', 'changed') &&
        ['added', 'audited'].every((count) => growsBy(before[count], after[count], restored));
      const removedLess =
        status === 'noop' &&
        sameCounts(before, after, 'added', 'changed') &&
        growsBy(after.removed, before.removed, restored) &&
        growsBy(before.audited, after.audited, restored);
      const explained = addedMore || removedLess;
      return keysOf([...files, ...(explained ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // Older npm forgets the packages it skipped, so what only they need is `extraneous`. When npm also
    // computes the flags of the installed tree again, `--omit` deletes it if another package bundles it.
    known: 'bundled package only a skipped one needs',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status, reason }, npmVersion, run, history, workDir, testCase }) {
      if (order(npmVersion, '11.3.0') >= 0 || run[0] !== 'install' || !run.some((arg) => arg.startsWith('--omit='))) return [];
      const { workspaces, dependencies, devDependencies, peerDependencies } = rootManifest(testCase, history);
      const inBoth = Object.keys(dependencies ?? {}).some((name) => devDependencies?.[name]);
      const legacyPeers = testCase.npmrc?.['legacy-peer-deps'] === 'true' && Object.keys(peerDependencies ?? {}).length > 0;
      if (!(workspaces || inBoth || legacyPeers) || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      const needed = withDependencies(packages, excludedPackages(plain, (at) => isForOtherPlatform(at) || excludesNode(at)));
      const deleted = absentPackages(plain).filter((at) => packages[at].extraneous && packages[at].inBundle && needed.has(at) && isInstalled(reflink, at));
      const belongs = (file) => deleted.some((at) => file === at || file.startsWith(`${at}/`));
      const kept = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at: entry, text }]) => {
        if (kind === 'hidden-lockfile') return deleted.some((at) => entry === `["packages"]["${at}"]`);
        return text.startsWith('+ ') && belongs(kind === 'bin-links' ? binOwner(text) : file);
      });
      if (kept.length === 0) return [];
      const [npm, ours] = [plain, reflink].map((side) => outputOf(side, workDir));
      const [before, after] = [['done', 'noop'].includes(status) && !reason ? withoutAudit(npm) : npm, ours].map(summaryCounts);
      const explained =
        sameCounts(before, after, 'added', 'changed') &&
        growsBy(after.removed, before.removed, deleted.length) &&
        growsBy(before.audited, after.audited, deleted.length);
      return keysOf([...kept, ...(explained ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // npm 10 unpacks a bundler nested in an optional package before it skips that package, and can leave
    // the bundler's files behind.
    known: 'nested bundler of a skipped package',
    docs: ACCEPTED,
    explains({ found, plain, npmMajor, testCase }) {
      if (npmMajor !== 10) return [];
      // npm can drop both packages from package-lock.json too, so this goes by the folders: by the manifest
      // that is really in the bundler's folder, and by every version of the absent package that needs it.
      const bundles = (name, sha256) => publishedManifest(testCase.packages, name, sha256)?.bundleDependencies?.length > 0;
      const isSkipped = (at, bundler) => {
        const needing = Object.values(testCase.packages[packageName(at)] ?? {}).filter(
          ({ dependencies, optionalDependencies }) => bundler in { ...dependencies, ...optionalDependencies },
        );
        return !isInstalled(plain, at) && needing.length > 0 && needing.every(isForOtherPlatform);
      };
      const skipped = [...plain.tree.matchAll(/^f (\S*node_modules\/\S+)\/node_modules\/((?:@[^/\s]+\/)?[^/\s]+)\/package\.json \S+ \S+ ([0-9a-f]{64}) /gm)]
        .filter(([, at, bundler, sha256]) => isSkipped(at, bundler) && bundles(bundler, sha256))
        .map(([, at]) => at);
      const leftBehind = (file) => skipped.some((at) => file === at || file.startsWith(`${at}/node_modules`));
      return keysOf(
        entriesOf(found, 'node_modules', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
          if (kind === 'node_modules') return text.startsWith('- ') && leftBehind(file);
          const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
          return Boolean(location) && leftBehind(location) && text.endsWith(' -> (absent)');
        }),
      );
    },
  },
  {
    // When npm 11.6.1 replaces a package, it moves back what was in the old folder's `node_modules`. It
    // takes a package that `--omit` leaves out for one of those, and creates its folder.
    known: 'empty folder of an omitted package',
    docs: ACCEPTED,
    explains({ found, plain, npmVersion, run, history }) {
      if (npmVersion !== '11.6.1' || run[0] !== 'install' || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      const parentOf = (at) => {
        const split = at.lastIndexOf('/node_modules/');
        return split >= 0 ? at.slice(0, split) : '';
      };
      const leftOut = absentPackages(plain).filter((at) => {
        if (!isOmitted(packages[at], run)) return false;
        const parent = parentOf(at);
        if (!parent) return true;
        return Boolean(packages[parent]) && (isInstalled(plain, parent) || isOmitted(packages[parent], run));
      });
      const created = leftOut.map((at) => (packages[at].bundleDependencies ? `${at}/node_modules` : at));
      const belowParent = (path, at) => at === path || (at.startsWith(`${path}/`) && !isInstalled(plain, path));
      return keysOf(emptyFolders(found, plain).filter(([, { path }]) => created.some((at) => belowParent(path, at))));
    },
  },
  {
    // Before 11.6.2, npm compares the trees again when it skips a package that bundles something. By then it
    // has moved away the command of a package it replaces, so another one with that command counts as changed.
    // npm 10 unpacks that one over its folder, npm-reflink into a new one without the emptied folders.
    known: 'package with a shared command before npm 11.6.2',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmMajor, npmVersion, path, run, history, workDir, testCase }) {
      if (order(npmVersion, '11.6.2') >= 0 || path.status !== 'done-after-resolve' || run[0] !== 'install') return [];
      if (!history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      if (![...skippedPackages(plain)].some((at) => packages[at].bundleDependencies && !isInstalled(plain, at))) return [];
      const sharing = Object.keys(packages).filter((at) => at.includes('node_modules/') && packages[at].bin && sharesCommand(testCase, packages, at));
      const empty = emptyFolders(found, plain).filter(([, { path: folder }]) => {
        const parent = folder.replace(/\/node_modules(?:\/@[^/]+)?$/, '');
        return npmMajor === 10 && sharing.includes(parent) && isInstalled(plain, parent);
      });
      const [before, after] = [plain, reflink].map((side) => summaryCounts(outputOf(side, workDir)));
      const counted =
        after.changed > 0 &&
        after.changed < before.changed &&
        growsBy(after.changed, before.changed, sharing.length) &&
        growsBy(after.added, before.added, inertPackages(plain).length) &&
        sameCounts(before, after, 'removed', 'audited');
      return keysOf([
        ...(empty.length === entriesOf(found, 'node_modules').length ? empty : []),
        ...(counted ? entriesOf(found, 'stdout') : []),
      ]);
    },
  },
  {
    // npm before 11.18.0 finds the folder of a `file:` package that `--omit` leaves out only through its
    // link, so it doesn't trust the Hidden Lockfile. It installs that folder's own packages every time.
    known: 'packages of an omitted link',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status, reason }, npmVersion, run, history, workDir }) {
      if (order(npmVersion, '11.18.0') >= 0 || run[0] !== 'install' || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      if (status !== 'noop') return [];
      const packages = lockedPackages(plain);
      const folders = Object.values(packages).flatMap(({ link, resolved }) => (link && packages[resolved] && isOmitted(packages[resolved], run) ? [resolved] : []));
      const own = Object.keys(packages).filter(
        (at) => folders.some((folder) => at.startsWith(`${folder}/node_modules/`)) && isInstalled(plain, at) && isInstalled(reflink, at),
      );
      const [npm, ours] = [plain, reflink].map((side) => outputOf(side, workDir));
      const [before, after] = [reason ? npm : withoutAudit(npm), ours].map(summaryCounts);
      const again = before.added - after.added;
      const explained = sameCounts(before, after, 'removed', 'changed', 'audited') && again > 0 && again <= own.length;
      return explained ? keysOf(entriesOf(found, 'stdout')) : [];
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
    explains({ found, plain, reflink, path: { status, reason }, run, workDir, testCase }) {
      if (testCase?.seed === 'skipped-libc') return [];
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const inert = inertPackages(plain);
      const entries = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return inert.includes(location) && text.endsWith(' -> (absent)');
      });
      if (entries.length === 0) return [];
      const warnings = inert.map((at) => `- npm warn deprecated ${hidden[at].name ?? packageName(at)}@${hidden[at].version}: `);
      const stderr = entriesOf(found, 'stderr').filter(([, { text }]) => warnings.some((warning) => text.startsWith(warning)));
      const [npm, ours] = [plain, reflink].map((run) => outputOf(run, workDir));
      // npm asks for their funding too, and for any installed package reached only through them.
      const packages = lockedPackages(plain);
      const projects = Object.keys(packages).filter((at) => !at.includes('node_modules/'));
      const omittedInRun = Object.keys(packages).filter((at) => at && isOmitted(packages[at], run));
      const neededWithoutInert = withDependencies(packages, projects, [...inert, ...omittedInRun]);
      const funded = [...withDependencies(hidden, inert)].some(
        (at) => hidden[at]?.funding && (inert.includes(at) || !neededWithoutInert.has(at)),
      );
      const relocked = entriesOf(found, 'package-lock').length > 0;
      const summary = (text) =>
        text
          .replace(/^up to date(, )?/m, (_, more) => (more ? 'added 0 packages, and ' : 'added 0 packages'))
          .replace(/\n+\d+ packages? (?:is|are) looking for funding\n.*\n*/, (block) => (funded ? '\n' : block))
          .replace(/ audited \d+ packages? /, (audited) => (relocked ? ' audited ' : audited))
          .trim();
      const fewer = -moreAdded(summary(['done', 'noop'].includes(status) && !reason ? withoutAudit(npm) : npm), summary(ours));
      return keysOf([...entries, ...stderr, ...(fewer > 0 && fewer <= inert.length ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // npm 11.3.0 to 11.6.1 lists the packages it skipped, and what only they need, in the Hidden Lockfile.
    // Its next `npm install` misses the command of such a dependency and installs the package.
    known: 'command only a skipped package needs',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmVersion, run, history }) {
      if (order(npmVersion, '11.3.0') < 0 || order(npmVersion, '11.6.2') >= 0) return [];
      if (run[0] !== 'install' || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      const excluded = excludedPackages(plain, (locked) => isForOtherPlatform(locked) || excludesNode(locked));
      const projects = Object.keys(packages).filter((at) => !at.includes('node_modules/'));
      const needed = withDependencies(packages, projects, excluded);
      // A skipped package with a command of its own takes what it needs along when npm skips it again.
      const [silent, commanding] = [false, true].map((has) => excluded.filter((at) => Boolean(packages[at].bin) === has));
      const added = [...withDependencies(packages, silent, commanding)].filter(
        (at) => packages[at].bin && !needed.has(at) && isInstalled(plain, at) && !isInstalled(reflink, at),
      );
      const belongs = (file) => added.some((at) => file === at || file.startsWith(`${at}/`));
      return keysOf(
        entriesOf(found, 'node_modules', 'bin-links').filter(([, { kind, path: file, text }]) => {
          if (!text.startsWith('- ')) return false;
          if (kind === 'bin-links' && text.startsWith('- l ')) return belongs(binOwner(text));
          return belongs(file) || (text.startsWith('- d ') && added.some((at) => at.startsWith(`${file}/`)));
        }),
      );
    },
  },
  {
    // npm 11.6.1 and 11.6.2 walk the tree again after each bundle they loaded, and load those of one depth
    // at once. The last walk decides `peer`, so it depends on which bundle npm finishes reading last.
    known: 'peer flag with several bundles',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmVersion, testCase }) {
      if (!['11.6.1', '11.6.2'].includes(npmVersion) || testCase.npmrc?.['install-strategy'] === 'linked') return [];
      const packages = lockedPackages(plain);
      const depthOf = (at) => at.split('node_modules/').length;
      const bundlers = Object.keys(packages).filter((at) => packages[at].bundleDependencies && isInstalled(plain, at));
      const isPeer = (location) =>
        Object.keys(packages).some((at) => Object.keys(packages[at].peerDependencies ?? {}).some((name) => resolveFrom(packages, at, name) === location));
      const loadedAtOnce = (location) => {
        const depths = bundlers.filter((at) => withDependencies(packages, [at]).has(location)).map(depthOf);
        return new Set(depths).size < depths.length;
      };
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["([^"]+)"\]\["peer"\]$/.exec(at)?.[1];
          if (!packages[location] || !/: (?:true -> \(absent\)|\(absent\) -> true)$/.test(text)) return false;
          return [plain, reflink].every((run) => isInstalled(run, location)) && isPeer(location) && loadedAtOnce(location);
        }),
      );
    },
  },
  {
    // npm 11.6.2 and later forgets the target of a link in the folder of a package it skips, with the
    // packages in the target's folder. They are installed, but neither listed nor counted.
    known: 'target of a link in a skipped package',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status, reason }, npmVersion, workDir }) {
      if (order(npmVersion, '11.6.2') < 0) return [];
      const packages = lockedPackages(plain);
      const skipped = [...skippedPackages(plain, (locked) => isForOtherPlatform(locked) || excludesNode(locked))].filter((at) => !isInstalled(plain, at));
      const targets = Object.keys(packages)
        .filter((at) => packages[at].link && skipped.some((parent) => at.startsWith(`${parent}/node_modules/`)))
        .map((at) => packages[at].resolved)
        .filter((target) => target.includes('node_modules/'));
      const entries = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        if (!location || !text.includes(': (absent) -> {')) return false;
        const belongs = targets.some((target) => location === target || location.startsWith(`${target}/node_modules/`));
        return belongs && [plain, reflink].every((run) => isInstalled(run, location));
      });
      if (entries.length === 0) return [];
      const [npm, ours] = [plain, reflink].map((run) => outputOf(run, workDir));
      const [before, after] = [['done', 'noop'].includes(status) && !reason ? withoutAudit(npm) : npm, ours].map(summaryCounts);
      const explained =
        sameCounts(before, after, 'removed', 'changed') && ['added', 'audited'].every((count) => growsBy(before[count], after[count], entries.length));
      return keysOf([...entries, ...(explained ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // npm's two lockfiles disagree about `inBundle` on a bundled package: one lockfile sets it and
    // the other omits it. After npm resolved the tree, npm-reflink matches `package-lock.json` in both.
    known: 'inBundle flag in the Hidden Lockfile',
    explains({ found, plain, path }) {
      if (path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
          if (!packages[location]) return false;
          return (
            (!packages[location].inBundle && text.endsWith(': true -> (absent)')) ||
            (Boolean(packages[location].inBundle) && text.endsWith(': (absent) -> true'))
          );
        }),
      );
    },
  },
  {
    // With `linked`, npm writes the integrity of a package that it looked up again, and its next install
    // leaves it out. When nothing has to be installed, npm-reflink keeps the Hidden Lockfile as it is.
    known: 'integrity in the Hidden Lockfile with linked',
    docs: ACCEPTED,
    explains({ found, plain, path, testCase }) {
      if (path.status !== 'noop' || !path.reason || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const idOf = (packages, at) => `${packages[at].name ?? packageName(at)}@${packages[at].version} ${packages[at].integrity}`;
      const packages = lockedPackages(plain);
      const locked = new Set(Object.keys(packages).map((at) => idOf(packages, at)));
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["(node_modules\/\.store\/[^"]+)"\]\["integrity"\]$/.exec(at)?.[1];
          return hidden[location] && text.endsWith(' -> (absent)') && locked.has(idOf(hidden, location));
        }),
      );
    },
  },
  {
    // With `linked`, npm 11 and later can keep listing a package that had a bundle after it deleted it.
    known: 'removed package in the Hidden Lockfile with linked',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmMajor, history, testCase }) {
      if (npmMajor < 11 || testCase.npmrc?.['install-strategy'] !== 'linked' || !history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const isThere = ({ tree }, at) => tree.includes(`d ${at} `);
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const hadBundle = (folder) =>
        Object.keys(hidden).some((at) => {
          const name = at.startsWith(`${folder}/node_modules/`) && (hidden[at].name ?? packageName(at));
          return name && testCase.packages[name]?.[hidden[at].version]?.bundleDependencies;
        });
      return keysOf(
        entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
          const location = /^\["packages"\]\["(node_modules\/\.store\/[^"]+)"\]$/.exec(at)?.[1];
          if (!location || !text.endsWith(' -> (absent)') || isThere(plain, location) || isThere(reflink, location)) return false;
          return hadBundle(/^node_modules\/\.store\/(?:@[^/]+\/)?[^/]+/.exec(location)[0]);
        }),
      );
    },
  },
  {
    // npm prints both kinds of warning while it extracts packages, and the Extract Hook is faster.
    known: 'order of tarball warnings',
    explains({ found, plain, reflink, npmMajor, workDir, testCase }) {
      if (npmMajor !== 10 && testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      const isTarWarn = (line) => line.startsWith('npm warn tarball ') || line.startsWith('npm warn tar ');
      const [npm, ours] = [plain, reflink].map(({ stderr }) => {
        const lines = normalizeOutput(stderr, workDir);
        const tarball = lines.filter(isTarWarn).sort();
        const rest = lines.filter((line) => !isTarWarn(line));
        const text = [...tarball, ...rest, ''].join('\n');
        return {
          tarball: lines.filter((line) => line.startsWith('npm warn tarball ')).length,
          text: text.replace(/(?:^npm warn deprecated .*\n){2,}/gm, (block) => block.split('\n').sort().join('\n')),
        };
      });
      return npm.tarball > 0 && npm.text === ours.text ? keysOf(entriesOf(found, 'stderr')) : [];
    },
  },
  {
    // With `linked`, npm also counts a package it didn't add, below a skipped optional one.
    known: 'added count with linked',
    docs: ACCEPTED,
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
    // npm 10 downloads what a skipped optional package depends on, so it warns about it too.
    known: 'deprecated package below a skipped one on npm 10',
    docs: ACCEPTED,
    explains({ found, plain, npmMajor }) {
      if (npmMajor !== 10) return [];
      const packages = lockedPackages(plain);
      const warnings = [...skippedPackages(plain, (locked) => isForOtherPlatform(locked) || excludesNode(locked))]
        .filter((location) => packages[location].deprecated && !isInstalled(plain, location))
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
    // With `overrides`, `npm ci` can reject a lockfile that npm wrote itself: it misses a package that a
    // rule names, or one that some version of such a package needs. npm-reflink installs the lockfile.
    known: 'npm ci rejects its own lockfile',
    docs: ACCEPTED,
    explains({ found, plain, reflink, run, path: { status }, history, testCase }) {
      if (run[0] !== 'ci' || status !== 'done' || plain.exit !== 1 || reflink.exit !== 0) return [];
      if (!plain.stderr.includes('npm error code EUSAGE') || unsavedEdits(history).length > 0) return [];
      const complaints = [...plain.stderr.matchAll(/^npm error (?:Missing|Invalid): (.*)$/gm)].map(([, text]) => {
        const [, name, version] = /^(@?[^@\s]+)@(\S*) from lock file$/.exec(text) ?? [];
        return { name, version };
      });
      const overrides = JSON.stringify(rootManifest(testCase, history).overrides ?? {});
      const { packages } = testCase;
      const locked = Object.entries(lockedPackages(reflink)).map(([at, { name = packageName(at), version }]) => ({ name, version }));
      const explained = new Set(Object.keys(packages).filter((name) => overrides.includes(JSON.stringify(name))));
      for (const name of explained) {
        const isIt = (one) => one.name === name && one.version;
        const versions = complaints.some(isIt) ? complaints.filter(isIt) : locked.filter(isIt);
        for (const { version } of versions) for (const needed of Object.keys(packages[name]?.[version]?.dependencies ?? {})) explained.add(needed);
      }
      return complaints.length > 0 && complaints.every(({ name }) => explained.has(name)) ? [...found.keys()] : [];
    },
  },
  {
    // Until 11.6.1, npm takes its own new lockfile for damaged when it can't tell where a package from
    // a bundle comes from. npm-reflink installs the same tree without the warning.
    known: 'damaged lockfile warning',
    docs: ACCEPTED,
    explains({ found, plain, path: { status } }) {
      const packages = lockedPackages(plain);
      if (status !== 'done-after-resolve' || !Object.keys(packages).some((at) => isBundled(packages, at))) return [];
      const damaged = /^- npm warn reify (?:invalid or damaged lockfile detected|please re-try this operation|so that the damage can|a fresh install with no lockfile)/;
      return keysOf(entriesOf(found, 'stderr').filter(([, { text }]) => damaged.test(text)));
    },
  },
  {
    // When an unchanged bundler also contains a non-bundled package, npm's tree diff can lose the
    // installed copy of that child and re-extract or recount it in "added N packages".
    known: 'added count for an unchanged package inside a bundle',
    docs: ACCEPTED,
    explains({ found, plain, reflink, before: previous, path: { status, reason }, run, history, workDir }) {
      if (!['noop', 'done-after-resolve'].includes(status) || run[0] !== 'install' || !previous) return [];
      const packages = lockedPackages(plain);
      const isUnchanged = unchangedSince(previous, packages, history.at(-1).edits);
      const nonBundled = Object.keys(packages).filter((at) => {
        const split = at.lastIndexOf('/node_modules/');
        if (split < 0 || packages[at].inBundle || !isInstalled(plain, at) || !isInstalled(reflink, at)) return false;
        const parent = at.slice(0, split);
        return Boolean(packages[parent]?.bundleDependencies) && isInstalled(plain, parent) && isUnchanged(parent) && isUnchanged(at);
      });
      if (nonBundled.length === 0) return [];
      const [npm, ours] = [plain, reflink].map((side) => outputOf(side, workDir));
      const [before, after] = [status === 'noop' && !reason ? withoutAudit(npm) : npm, ours].map(summaryCounts);
      const extra = before.added - after.added;
      const explained =
        sameCounts(before, after, 'removed', 'changed', 'audited') &&
        (status !== 'noop' || after.added === 0) &&
        extra > 0 &&
        extra <= nonBundled.length;
      return explained ? keysOf(entriesOf(found, 'stdout')) : [];
    },
  },
  {
    // With `linked`, npm 12 and later can delete the top-level link of a package that a removed
    // bundler also bundled, and keep an absent bundled entry in the Hidden Lockfile. When
    // package-lock.json still lists the bundler in `.store`, npm takes it for a workspace: it claims
    // the places of what it bundles for packages that it then never unpacks, with their dependencies.
    known: 'removed bundler drops a required link with linked',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmMajor, path: { status, reason }, run, history, workDir, testCase }) {
      if (npmMajor < 12 || testCase.npmrc?.['install-strategy'] !== 'linked' || run[0] !== 'install') return [];
      if (!history.slice(0, -1).some(({ exit }) => exit === 0)) return [];
      const packages = lockedPackages(plain);
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const bundlerVersions = Object.values(testCase.packages ?? {}).flatMap((versions) =>
        Object.values(versions).filter(({ bundleDependencies, $bundled }) => bundleDependencies || $bundled),
      );
      const bundledIn = ({ bundleDependencies, $bundled }) => new Set([
        ...(Array.isArray(bundleDependencies) ? bundleDependencies : []),
        ...Object.keys($bundled ?? {}),
      ]);
      const bundledNames = new Set(bundlerVersions.flatMap((manifest) => [...bundledIn(manifest)]));
      const linkDiffs = entriesOf(found, 'node_modules').filter(([, { text }]) => {
        const [, at, target] = /^\+ l (node_modules\/(?:@[^/]+\/)?[^/]+) -> ((?:\.\.\/)?\.store\/\S+)$/.exec(text) ?? [];
        if (!at || !packages[at]) return false;
        const storeLoc = `node_modules/${target.replace(/^\.\.\//, '')}`;
        return bundledNames.has(packageName(at)) && isInstalled(plain, storeLoc);
      });
      if (linkDiffs.length === 0) return [];
      const restoredNames = new Set(linkDiffs.map(([, { path: at }]) => packageName(at)));
      const associatedBundled = new Set(
        bundlerVersions
          .map(bundledIn)
          .filter((names) => [...restoredNames].some((name) => names.has(name)))
          .flatMap((names) => [...names]),
      );
      const inStore = Object.keys(packages).filter((at) => at.startsWith('node_modules/.store/') && Array.isArray(packages[at].bundleDependencies));
      const claimed = withDependencies(
        packages,
        inStore.flatMap((at) => packages[at].bundleDependencies.map((name) => resolveFrom(packages, at, name)).filter(Boolean)),
      );
      const hiddenDiffs = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["(node_modules\/(?:@[^/]+\/)?[^/]+)"\]$/.exec(at)?.[1];
        return Boolean(location && hidden[location]?.inBundle && text.endsWith(' -> (absent)')) &&
          (claimed.has(location) || associatedBundled.has(packageName(location))) &&
          !isInstalled(plain, location) && !isInstalled(reflink, location);
      });
      const commands = linkDiffs
        .filter(([, { path: at }]) => claimed.has(at))
        .flatMap(([, { path: at, text }]) => Object.entries(packages[at].bin ?? {}).map(([name, script]) => ({
          link: `+ l node_modules/.bin/${name} -> ../${at.slice('node_modules/'.length)}/${script}`,
          file: `node_modules/${text.slice(text.lastIndexOf('.store/'))}/${script}`,
        })));
      const binDiffs = entriesOf(found, 'bin-links').filter(
        ([, { text }]) => commands.some(({ link }) => text === link) || (commands.length > 0 && text.startsWith('+ d node_modules/.bin ')),
      );
      const leftDiffs = entriesOf(found, 'node_modules').filter(([, { path: at, text }]) => {
        if (commands.some(({ file }) => text === `~ ${file}: mode 0644 -> 0755`)) return true;
        const isEmptyScope = /^- d node_modules\/@[^/]+ /.test(text) && !plain.tree.includes(` ${at}/`);
        return isEmptyScope && [...claimed].some((location) => location.startsWith(`${at}/`));
      });
      const neverUnpacked = Object.keys(hidden).filter((at) => claimed.has(at) && hidden[at].inBundle && !isInstalled(plain, at)).length;
      const fundedRestored = linkDiffs.filter(([, { path: at }]) => Boolean(packages[at]?.funding)).length;
      const FUNDING = /\n\n(\d+) packages? (?:is|are) looking for funding\n  run `npm fund` for details/;
      const [npmRaw, ourRaw] = [plain, reflink].map((side) => outputOf(side, workDir));
      const [npmFunded, ourFunded] = [npmRaw, ourRaw].map((text) => Number(FUNDING.exec(text)?.[1] ?? 0));
      const stripFunding = ourFunded > npmFunded && growsBy(npmFunded, ourFunded, fundedRestored);
      const [npmText, ourText] = stripFunding ? [npmRaw, ourRaw].map((text) => text.replace(FUNDING, '')) : [npmRaw, ourRaw];
      const [before, after] = [
        ['done', 'noop'].includes(status) && !reason ? withoutAudit(npmText) : npmText,
        ourText,
      ].map(summaryCounts);
      const explained =
        sameCounts(before, after, 'added', 'removed', 'changed') &&
        growsBy(before.audited, after.audited, linkDiffs.length + neverUnpacked);
      return keysOf([...linkDiffs, ...hiddenDiffs, ...binDiffs, ...leftDiffs, ...(explained ? entriesOf(found, 'stdout') : [])]);
    },
  },
  {
    // npm 10 can crash with ENOENT in `_loadBundlesAndUpdateTrees` when an optional bundler it
    // skipped is absent on disk. npm-reflink finishes the install cleanly.
    known: 'npm 10 ENOENT loading a skipped optional bundle',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmMajor, path: { status }, run, workDir }) {
      if (npmMajor !== 10 || run[0] !== 'install' || status !== 'done-after-resolve') return [];
      if (plain.exit !== 254 || reflink.exit !== 0) return [];
      const stderr = normalizeOutput(plain.stderr, workDir).join('\n');
      if (!stderr.includes('npm error code ENOENT') || !stderr.includes('npm error syscall lstat')) return [];
      const match = /^npm error path <work>\/project\/(node_modules\/\S+)$/m.exec(stderr);
      if (!match) return [];
      const loc = match[1];
      const packages = lockedPackages(reflink);
      const entry = packages[loc];
      if (!entry || !entry.optional || !entry.bundleDependencies || isInstalled(reflink, loc)) return [];
      return isForOtherPlatform(entry) || excludesNode(entry) ? [...found.keys()] : [];
    },
  },
  {
    // Arborist can crash in `_moveBackRetiredUnchanged` / `_rollbackMoveBackRetiredUnchanged`
    // with `ERR_INVALID_ARG_TYPE` ("from" received undefined). The Fast-Path finishes cleanly;
    // when both sides fall back to npm's crash, concurrent unpacking can leave different `.bin` links.
    known: 'npm rollback crash with ERR_INVALID_ARG_TYPE',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path: { status } }) {
      if (plain.exit !== 1) return [];
      const isRollbackCrash = ({ stderr }) =>
        stderr.includes('npm error code ERR_INVALID_ARG_TYPE') &&
        stderr.includes('The "from" argument must be of type string. Received undefined');
      if (!isRollbackCrash(plain)) return [];
      if (reflink.exit === 0 && status === 'done-after-resolve') return [...found.keys()];
      if (reflink.exit === 1 && status.startsWith('fallback') && isRollbackCrash(reflink)) {
        return keysOf(entriesOf(found, 'bin-links'));
      }
      return [];
    },
  },
  {
    // With `linked` on npm 11 and later, Arborist can unpack a nested package beneath a top-level
    // store link concurrently with replacing that link. Waiting for the link avoids deleting
    // workspaces and keeps the extracted package in `.store`, where plain npm's race wipes it or
    // fails the install with ENOENT for a required dependency.
    known: 'package extracted below a store link with linked',
    docs: ACCEPTED,
    explains({ found, plain, reflink, npmMajor, path: { status }, workDir, testCase }) {
      if (npmMajor < 11 || !status.startsWith('fallback') || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      if (plain.exit === 1 && reflink.exit === 0) {
        const stderr = normalizeOutput(plain.stderr, workDir).join('\n');
        if (!stderr.includes('npm error code ENOENT') || !stderr.includes('npm error syscall chdir')) return [];
        const match = /^npm error path <work>\/project\/(node_modules\/(?:@[^/\s]+\/)?[^/\s]+)\/node_modules\/((?:@[^/\s]+\/)?[^/\s]+)$/m.exec(stderr);
        if (!match) return [];
        const [, linkLoc, nestedPkg] = match;
        const linkMatch = new RegExp(`^l ${linkLoc.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')} -> (?:\\.\\.\\/)?(\\.store\\/\\S+)$`, 'm').exec(reflink.tree);
        if (!linkMatch) return [];
        const storeRoot = `node_modules/${linkMatch[1]}`;
        return isInstalled(reflink, `${storeRoot}/node_modules/${nestedPkg}`) ? keysOf(entriesOf(found, ...INSTALL_EFFECTS)) : [];
      }
      if (plain.exit !== 0 || reflink.exit !== 0) return [];
      const packages = lockedPackages(plain);
      const storeLinks = new Map();
      for (const [, loc, target] of plain.tree.matchAll(/^l (node_modules\/(?:@[^/]+\/)?[^/]+) -> (?:\.\.\/)?(\.store\/\S+)$/gm)) {
        if (reflink.tree.includes(`l ${loc} -> `) && reflink.tree.includes(target)) {
          storeLinks.set(`node_modules/${target}`, loc);
        }
      }
      if (storeLinks.size === 0) return [];
      const missingByStore = new Map();
      for (const [storeRoot, linkLoc] of storeLinks) {
        const lockPrefix = `${linkLoc}/node_modules/`;
        const missing = new Set(
          Object.keys(packages)
            .filter((at) => at.startsWith(lockPrefix) && !at.slice(lockPrefix.length).includes('/node_modules/'))
            .map((at) => at.slice(lockPrefix.length))
            .filter((pkg) => !isInstalled(plain, `${storeRoot}/node_modules/${pkg}`) && isInstalled(reflink, `${storeRoot}/node_modules/${pkg}`)),
        );
        if (missing.size > 0) missingByStore.set(storeRoot, missing);
      }
      if (missingByStore.size === 0) return [];
      const underLink = (file) => {
        for (const [storeRoot, missing] of missingByStore) {
          const prefix = `${storeRoot}/node_modules/`;
          if (file === `${storeRoot}/node_modules` || file === `${storeRoot}/node_modules/.bin`) return true;
          if (!file.startsWith(prefix)) continue;
          const rest = file.slice(prefix.length);
          const pkg = /^(?:@[^/]+\/[^/]+|[^/]+)/.exec(rest)?.[0];
          if (pkg && missing.has(pkg)) return true;
          if (/^@[^/]+$/.test(rest) && [...missing].some((name) => name.startsWith(`${rest}/`))) return true;
        }
        return false;
      };
      return keysOf(
        entriesOf(found, 'node_modules', 'bin-links').filter(([, { kind, path: file, text }]) => {
          if (!text.startsWith('+ ')) return false;
          return underLink(kind === 'bin-links' && text.startsWith('+ l ') ? binOwner(text) : file);
        }),
      );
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
