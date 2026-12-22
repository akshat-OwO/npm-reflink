// Known differences, so that a run fails only on new ones. A rule takes the differences between plain
// npm and npm-reflink after one step and returns the keys of those it explains. `known` is its open issue,
// or a short name when nobody plans to fix it. `docs` is the section that tells users about it. Keep each
// rule narrow, give it a case in known-cases.mjs, and delete both when the difference is gone.
//
// Four open issues need no rule, because no generated project has what they need: #249 (a workspace
// bin that is a symlink), #252 (an uncompressed tarball), #253 (yarn.lock) and #256 (a Git dependency).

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

/** Optional packages for another platform that npm left out, and everything they depend on. */
function skippedPackages(run) {
  const packages = lockedPackages(run);
  const installed = (location) => run.tree.includes(`f ${location}/package.json `);
  const reached = new Set(
    Object.entries(packages)
      .filter(([location, { optional, os, cpu, libc }]) => optional && (os || cpu || libc) && !installed(location))
      .map(([location]) => location),
  );
  for (const location of reached) {
    const { dependencies, optionalDependencies, peerDependencies } = packages[location];
    for (const name of Object.keys({ ...dependencies, ...optionalDependencies, ...peerDependencies })) {
      const target = resolveFrom(packages, location, name);
      if (target) reached.add(target);
    }
  }
  return reached;
}

const COUNTS = /^[-+] (?:(?:added|removed|changed|up to date)\b.*|\d+ packages? (?:is|are) looking for funding| {2}run `npm fund` for details|)$/;

export const RULES = [
  {
    // An install straight from the lockfile runs no audit and prints npm's summary line without it.
    known: 'no audit on the Fast-Path',
    docs: 'docs/platforms.md, "Other limitations"',
    explains({ found, plain, reflink, path, workDir }) {
      if (!['done', 'noop'].includes(path.status)) return [];
      const text = (run) => normalizeOutput(run.stdout, workDir).join('\n');
      const withoutAudit = text(plain)
        .replace(/, and audited \d+ packages? in /, ' in ')
        .replace(/, audited \d+ packages? in /, ' in ')
        .replace(/\nfound 0 vulnerabilities\n/, '');
      const stdout = entriesOf(found, 'stdout');
      if (withoutAudit === text(reflink)) return keysOf(stdout);
      // Something else changes the summary line too. That is for another rule.
      return keysOf(stdout.filter(([, { text: line }]) => line === '- found 0 vulnerabilities'));
    },
  },
  {
    // npm 10 installs what a skipped optional package depends on, and leaves empty folders behind.
    known: 250,
    explains({ found, plain, npmMajor }) {
      if (npmMajor !== 10) return [];
      const skipped = [...skippedPackages(plain)];
      const inside = (path) => skipped.some((location) => path === location || path.startsWith(`${location}/`));
      const above = (path) => skipped.some((location) => location.startsWith(`${path}/`));
      const files = entriesOf(found, 'node_modules', 'bin-links', 'hidden-lockfile').filter(([, entry]) => {
        const { kind, path, at, text } = entry;
        const target = /^[-+] l \S+ -> (?:\.\.\/)+(.+)$/.exec(text)?.[1];
        if (kind === 'bin-links' && target) return text.startsWith('-') && inside(`node_modules/${target}`);
        const locked = /^\["packages"\]\["([^"]+)"\]$/.exec(at)?.[1];
        if (locked) return inside(locked);
        return at === '' && (inside(path) || (/^[-+] d /.test(text) && above(path)));
      });
      if (files.length === 0) return [];
      return keysOf([...files, ...entriesOf(found, 'stdout').filter(([, { text }]) => COUNTS.test(text))]);
    },
  },
  {
    // The lockfiles get other flags than npm's on bundled packages.
    known: 254,
    explains({ found, plain }) {
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(\w+)"\]$/.exec(at) ?? [];
          return ['optional', 'peer'].includes(field) && packages[location]?.inBundle === true;
        }),
      );
    },
  },
  {
    // `npm ci` refuses a lockfile where a transitive dependency is missing or outside its range. npm
    // writes one itself for an optional package it couldn't fetch, and for a package that bundles a
    // version its own `dependencies` don't allow. The two installs share nothing after that.
    known: 263,
    explains({ found, plain, reflink, path }) {
      if (plain.exit !== 1 || reflink.exit !== 0 || path.status !== 'done') return [];
      const locked = Object.entries(lockedPackages(plain)).filter(([location]) => location.includes('node_modules/'));
      const expected = new Set([
        ...locked.flatMap(([, entry]) => Object.keys(entry.optionalDependencies ?? {})),
        ...locked.filter(([, entry]) => entry.inBundle).map(([location]) => location.split('node_modules/').at(-1)),
      ]);
      const refused = [...plain.stderr.matchAll(/^npm error (?:Missing: |Invalid: lock file's )(.+?)@\S* .*$/gm)];
      return refused.length > 0 && refused.every(([, name]) => expected.has(name)) ? [...found.keys()] : [];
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
      const omitted = Object.keys(lockedPackages(plain)).filter((at) => at && !plain.tree.includes(`f ${at}/package.json `));
      const more = ['audited', 'funded'].map((count) => ours[count] - npm[count]);
      const explained = more.every((n) => n >= 0 && n <= omitted.length);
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
    // On npm 10, a skipped optional package keeps its bin names, so npm links nobody's.
    known: 'bin of a skipped package on npm 10',
    docs: ACCEPTED,
    explains({ found, plain, npmMajor }) {
      if (npmMajor !== 10) return [];
      const packages = lockedPackages(plain);
      const claimed = new Set(
        [...skippedPackages(plain)].flatMap((location) => {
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
    // On npm 10, `npm install` removes an optional peer that doesn't support this Node. npm keeps it.
    known: 275,
    explains({ found, plain, npmMajor, path }) {
      if (npmMajor !== 10 || path.status !== 'done-after-resolve') return [];
      const packages = lockedPackages(plain);
      const kept = Object.keys(packages).filter((at) => packages[at].peer && packages[at].optional && packages[at].engines);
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
    // With `linked`, npm also counts a package it didn't add, below a skipped optional one.
    known: 'added count with linked',
    explains({ found, plain, reflink, path, workDir, testCase }) {
      if (path.status !== 'done-after-resolve' || testCase.npmrc?.['install-strategy'] !== 'linked') return [];
      const text = (side) => normalizeOutput(side.stdout, workDir).join('\n');
      const added = /(?<=^added )(\d+) packages?/m;
      const [npm, ours] = [plain, reflink].map((side) => Number(added.exec(text(side))?.[1]));
      if (!(npm > ours)) return [];
      return text(plain).replace(added, '') === text(reflink).replace(added, '') ? keysOf(entriesOf(found, 'stdout')) : [];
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
