// Known differences, so that a run fails only on new ones. A rule takes the differences between plain
// npm and npm-reflink after one step and returns the keys of those it explains. `known` is its open issue,
// or a short name when nobody plans to fix it. `docs` is the section that tells users about it. Keep each
// rule narrow, give it a case in known-cases.mjs, and delete both when the difference is gone.
//
// Three open issues need no rule, because no generated project has what they need: #249 (a workspace
// bin that is a symlink), #252 (an uncompressed tarball) and #253 (yarn.lock).

import { normalizeOutput } from '../nightly-parity/compare.mjs';

const ACCEPTED = 'docs/platforms.md, "Small differences from npm"';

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

/** Locked packages that aren't in `node_modules`. */
function absentPackages(run) {
  const packages = lockedPackages(run);
  return Object.keys(packages).filter((at) => at && !packages[at].link && !run.tree.includes(`f ${at}/package.json `));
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

/** Whether `engines` excludes the running Node. Only for `>=<major>`, the form the generator writes. */
const excludesNode = ({ engines }) =>
  Number(/^>=(\d+)$/.exec(engines?.node)?.[1] ?? 0) > Number(process.versions.node.split('.')[0]);

const omitted = (run, type) => run.includes(`--omit=${type}`);

const COUNTS = /^[-+] (?:(?:added|removed|changed|up to date)\b.*|\d+ packages? (?:is|are) looking for funding| {2}run `npm fund` for details|)$/;

const outputOf = ({ stdout }, workDir) => normalizeOutput(stdout, workDir).join('\n');

/** npm's output as the Fast-Path prints it, without the audit. */
const withoutAudit = (text) =>
  text.replace(/,(?: and)? audited \d+ packages? in /, ' in ').replace(/\nfound 0 vulnerabilities\n/, '');

const ADDED = /(?<=^added )(\d+) packages?/m;

/** How many more packages npm-reflink says it added, or 0 when anything else differs. */
function moreAdded(npm, ours) {
  if (npm.replace(ADDED, '') !== ours.replace(ADDED, '')) return 0;
  const [before, after] = [npm, ours].map((text) => Number(ADDED.exec(text)?.[1] ?? 0));
  return after - before;
}

/** What npm left out because only skipped packages need it: an installed one has its own bundled copy. */
function shadowedByBundles(run) {
  const packages = lockedPackages(run);
  const absent = new Set(absentPackages(run));
  const below = withDependencies(packages, wrongPlatformPackages(run));
  const shadowed = Object.keys(packages).flatMap((bundler) => {
    if (absent.has(bundler)) return [];
    const parent = bundler.slice(0, Math.max(bundler.lastIndexOf('/node_modules/'), 0));
    return (packages[bundler].bundleDependencies ?? [])
      .filter((name) => packages[`${bundler}/node_modules/${name}`]?.inBundle)
      .map((name) => resolveFrom(packages, parent, name))
      .filter((location) => below.has(location) && absent.has(location));
  });
  return [...withDependencies(packages, shadowed)].filter((location) => absent.has(location));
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
    // Without a lockfile, npm-reflink installs what only a skipped package needs when another package
    // bundles its own copy of it. npm 10 loads that copy first, and then skips the outer one.
    known: 250,
    explains({ found, plain, path, npmMajor }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const extra = shadowedByBundles(plain);
      const inside = (at) => extra.some((location) => at === location || at.startsWith(`${location}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, entry]) => {
        const { kind, path: at, at: field, text } = entry;
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(field)?.[1];
        if (locked) return inside(locked) && text.includes(': (absent) -> ');
        const target = kind === 'bin-links' && /^\+ l \S+ -> (?:\.\.\/)+(.+)$/.exec(text)?.[1];
        return text.startsWith('+ ') && inside(target ? `node_modules/${target}` : at);
      });
      if (files.length === 0) return [];
      return keysOf([...files, ...entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text))]);
    },
  },
  {
    // The lockfiles get other flags than npm's on bundled packages, and `libc`, which npm 10 leaves out.
    known: 254,
    explains({ found, plain, npmMajor }) {
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at, text }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(\w+)"\]$/.exec(at) ?? [];
          if (field === 'libc') return npmMajor === 10 && text.includes(': (absent) -> ');
          return ['dev', 'optional', 'devOptional', 'peer'].includes(field) && packages[location]?.inBundle === true;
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
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(dev|optional|devOptional|peer)"\]$/.exec(at) ?? [];
          if (!field || !packages[location]) return false;
          return text.includes(`: ${packages[location][field] === true ? 'true' : '(absent)'} -> `);
        }),
      );
    },
  },
  {
    // After npm resolved the tree, the summary counts packages that `--omit` left out.
    known: 'omitted packages in the summary',
    docs: ACCEPTED,
    explains({ found, plain, reflink, path, run, workDir }) {
      if (!path.reason || !['done-after-resolve', 'noop'].includes(path.status)) return [];
      if (!run.some((arg) => arg.startsWith('--omit='))) return [];
      const summary = ({ stdout }) => {
        const text = normalizeOutput(stdout, workDir).join('\n');
        const [audited, funded] = [/\baudited (\d+) /, /^(\d+) packages? (?:is|are) looking for funding$/m].map((count) =>
          Number(count.exec(text)?.[1] ?? 0),
        );
        const rest = text
          .replace(/(?<=\baudited )\d+ packages?/, '')
          .replace(/\n\d+ packages? (?:is|are) looking for funding\n {2}run `npm fund` for details\n/, '');
        return { audited, funded, rest };
      };
      const [npm, ours] = [summary(plain), summary(reflink)];
      const absent = absentPackages(plain);
      const more = ['audited', 'funded'].map((count) => ours[count] - npm[count]);
      const explained = more.every((n) => n >= 0 && n <= absent.length);
      return explained && ours.rest === npm.rest ? keysOf(entriesOf(found, 'stdout')) : [];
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
    // On npm 10, a package that was skipped or left out by `--omit` keeps its bin names, so npm links
    // nobody's.
    known: 'bin of a skipped package on npm 10',
    docs: ACCEPTED,
    explains({ found, plain, npmMajor, run }) {
      if (npmMajor !== 10) return [];
      const packages = lockedPackages(plain);
      const left = absentPackages(plain).filter((at) => ['dev', 'optional', 'peer'].some((type) => packages[at][type] && omitted(run, type)));
      const claimed = new Set(
        [...skippedPackages(plain), ...left].flatMap((location) => {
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
    explains({ found, plain }) {
      return keysOf(
        entriesOf(found, 'node_modules').filter(([, { text }]) => {
          const folder = /^- d (packages\/[^/]+\/node_modules) /.exec(text)?.[1];
          return folder !== undefined && !plain.tree.includes(` ${folder}/`);
        }),
      );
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
    known: 'ideallyInert packages',
    docs: ACCEPTED,
    explains({ found, plain }) {
      const hidden = lockedPackages(plain, 'node_modules/.package-lock.json');
      const inert = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return hidden[location]?.ideallyInert === true && text.endsWith(' -> (absent)');
      });
      if (inert.length === 0) return [];
      return keysOf([...inert, ...entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text))]);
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
    // On npm 10, `npm install` removes packages that became optional, such as an optional peer, when one
    // of them doesn't support this Node. npm keeps them.
    known: 275,
    explains({ found, plain, npmMajor, path }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const optional = (at) => packages[at].optional;
      const unsupported = Object.keys(packages).filter(
        (at) => optional(at) && [...withDependencies(packages, [at])].some((needed) => excludesNode(packages[needed])),
      );
      const kept = [...withDependencies(packages, unsupported)].filter(optional);
      const inside = (path) => kept.some((at) => path === at || path.startsWith(`${at}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
        const target = /^- l \S+ -> (?:\.\.\/)+(.+)$/.exec(text)?.[1];
        if (kind === 'bin-links') return target !== undefined && inside(`node_modules/${target}`);
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return locked ? inside(locked) && text.endsWith(' -> (absent)') : text.startsWith('- ') && inside(file);
      });
      if (files.length === 0) return [];
      return keysOf([...files, ...entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text))]);
    },
  },
  {
    // On npm 10, an update to a version that npm skips says "changed". npm-reflink says "removed".
    known: 'summary of an update npm 10 skips',
    explains({ found, plain, reflink, npmMajor, path, workDir }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const summary = ({ stdout }) => {
        const text = normalizeOutput(stdout, workDir).join('\n');
        const [removed, changed] = ['removed', 'changed'].map((word) => Number(new RegExp(`\\b${word} (\\d+) `).exec(text)?.[1] ?? 0));
        return { removed, changed, rest: text.replace(/(?:, |\b)(?:removed|changed) \d+ packages?(?:, and|,)?/g, '') };
      };
      const [npm, ours] = [summary(plain), summary(reflink)];
      const moved = npm.changed - ours.changed;
      const explained = moved > 0 && moved === ours.removed - npm.removed && moved <= skippedPackages(plain).size;
      return explained && ours.rest === npm.rest ? keysOf(entriesOf(found, 'stdout')) : [];
    },
  },
  {
    // npm prints both kinds of warning while it extracts packages, and the Extract Hook is faster.
    known: 'order of tarball warnings',
    explains({ found, plain, reflink, npmMajor, workDir }) {
      if (npmMajor !== 10) return [];
      const [npm, ours] = [plain, reflink].map(({ stderr }) => {
        const lines = normalizeOutput(stderr, workDir);
        const tarball = lines.filter((line) => line.startsWith('npm warn tarball '));
        const rest = lines.filter((line) => !line.startsWith('npm warn tarball '));
        return { tarball: tarball.length, text: [...tarball, ...rest].join('\n') };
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
      if (path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const location = /^\["packages"\]\["([^"]+)"\]\["inBundle"\]$/.exec(at)?.[1];
        return packages[location] && text.endsWith(': (absent) -> true');
      });
      const fewer = -moreAdded(outputOf(plain, workDir), outputOf(reflink, workDir));
      if (fewer <= 0 || fewer > flags.length) return keysOf(flags);
      return keysOf([...flags, ...entriesOf(found, 'stdout')]);
    },
  },
  {
    // The lockfile has an extraneous entry where an optional peer resolves to. npm-reflink skips it,
    // finds the root's dev package of that name and takes it for more than a dev package.
    known: 284,
    explains({ found, plain, npmMajor, path, run }) {
      if (npmMajor === 10 || path.status !== 'done') return [];
      const packages = lockedPackages(plain);
      const hidden = Object.keys(packages).flatMap((from) =>
        Object.entries(packages[from].peerDependenciesMeta ?? {})
          .filter(([name, { optional }]) => optional && packages[resolveFrom(packages, from, name)]?.extraneous)
          .map(([name]) => `node_modules/${name}`),
      );
      const dev = [...withDependencies(packages, hidden.filter((at) => packages[at]?.dev))].filter((at) => packages[at].dev);
      if (dev.length === 0) return [];
      const inside = (path) => dev.some((at) => path === at || path.startsWith(`${at}/`));
      const flags = entriesOf(found, 'hidden-lockfile').filter(([, { at, text }]) => {
        const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(dev|devOptional)"\]$/.exec(at) ?? [];
        return dev.includes(location) && text.endsWith(field === 'dev' ? ': true -> (absent)' : ': (absent) -> true');
      });
      if (!omitted(run, 'dev')) return keysOf(flags);
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, { kind, path: file, at, text }]) => {
        const target = /^\+ l \S+ -> (?:\.\.\/)+(.+)$/.exec(text)?.[1];
        if (kind === 'bin-links') return target !== undefined && inside(`node_modules/${target}`);
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        return locked ? dev.includes(locked) && text.includes(': (absent) -> ') : text.startsWith('+ ') && inside(file);
      });
      return keysOf([...flags, ...files, ...(files.length > 0 ? entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text)) : [])]);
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
      return keysOf(entriesOf(found, 'stderr').filter(([, { text }]) => warnings.includes(text)));
    },
  },
  {
    // With `linked`, npm 10.8 can't read the package.json of a workspace that an earlier install added.
    // Both sides fail, and what is left in `.store` depends on how far npm got.
    known: 'links left by a failed install with linked',
    explains({ found, plain, reflink, npmMajor, path, testCase }) {
      if (npmMajor !== 10 || path.status !== 'fallback' || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      if (!(plain.exit > 0 && plain.exit === reflink.exit && plain.stderr.includes('npm error code ENOENT'))) return [];
      return keysOf(entriesOf(found, 'bin-links').filter(([, { text }]) => /^[-+] l node_modules\/\.store\//.test(text)));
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
