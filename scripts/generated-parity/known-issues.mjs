// Differences that already have an open issue. A rule takes the differences between plain npm and
// npm-reflink after one step and returns the keys of those its issue explains. Keep each rule as
// narrow as its issue, and delete it in the pull request that fixes the issue.
//
// Four open issues need no rule, because no generated project has what they need: #249 (a workspace
// bin that is a symlink), #252 (an uncompressed tarball), #253 (yarn.lock) and #256 (a Git dependency).

import { normalizeOutput } from '../nightly-parity/compare.mjs';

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

function lockedPackages({ locks }) {
  try {
    return JSON.parse(locks['package-lock.json']).packages ?? {};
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

const RULES = [
  {
    // An install straight from the lockfile prints npm's summary line without the audit.
    issue: 237,
    explains({ found, plain, reflink, path, workDir }) {
      if (!['done', 'noop'].includes(path.status)) return [];
      const text = (run) => normalizeOutput(run.stdout, workDir).join('\n');
      const withoutAudit = text(plain)
        .replace(/, and audited \d+ packages? in /, ' in ')
        .replace(/, audited \d+ packages? in /, ' in ')
        .replace(/\nfound 0 vulnerabilities\n/, '');
      return withoutAudit === text(reflink) ? keysOf(entriesOf(found, 'stdout')) : [];
    },
  },
  {
    // npm 10 installs what a skipped optional package depends on, and leaves empty folders behind.
    issue: 250,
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
    // The Fast-Path keeps lockfile fields that npm drops or recomputes: `libc` on npm 10, and the
    // flags of bundled packages.
    issue: 254,
    explains({ found, plain, npmMajor }) {
      const packages = lockedPackages(plain);
      return keysOf(
        entriesOf(found, 'hidden-lockfile', 'package-lock').filter(([, { at, text }]) => {
          const [, location, field] = /^\["packages"\]\["([^"]+)"\]\["(\w+)"\]$/.exec(at) ?? [];
          if (field === 'libc') return npmMajor === 10 && text.includes(': (absent) -> ');
          return ['optional', 'peer'].includes(field) && packages[location]?.inBundle === true;
        }),
      );
    },
  },
  {
    // A deprecation warning names the alias, not the package.
    issue: 255,
    explains({ found, testCase }) {
      const aliases = new Map();
      for (const definition of Object.values(testCase.packages).flatMap(Object.values)) {
        for (const [name, spec] of Object.entries(definition.dependencies ?? {})) {
          const target = /^npm:(.+)@/.exec(spec)?.[1];
          if (target) aliases.set(name, target);
        }
      }
      const keys = [];
      for (const [key] of entriesOf(found, 'stderr')) {
        const [, name, rest] = /^stderr\0\+npm warn deprecated (.+?)(@\d.*)$/.exec(key) ?? [];
        const real = `stderr\0-npm warn deprecated ${aliases.get(name)}${rest}`;
        if (aliases.has(name) && found.has(real)) keys.push(key, real);
      }
      return keys;
    },
  },
  {
    // `npm ci` refuses a lockfile that misses a transitive dependency. In a lockfile plain npm wrote,
    // that can only be an optional one it couldn't fetch. The two installs share nothing after that.
    issue: 263,
    explains({ found, plain, reflink, path }) {
      if (plain.exit !== 1 || reflink.exit !== 0 || path.status !== 'done') return [];
      const missing = [...plain.stderr.matchAll(/^npm error (?:Missing|Invalid): .*$/gm)].map(([line]) => line);
      const optional = new Set(
        Object.entries(lockedPackages(plain))
          .filter(([location]) => location.includes('node_modules/'))
          .flatMap(([, entry]) => Object.keys(entry.optionalDependencies ?? {})),
      );
      const name = (line) => /^npm error Missing: (.+)@[^@]* from lock file$/.exec(line)?.[1];
      return missing.length > 0 && missing.every((line) => optional.has(name(line))) ? [...found.keys()] : [];
    },
  },
  {
    // After npm resolved the tree and nothing had to be installed, the Hidden Lockfile keeps its old
    // flags. npm writes the ones it also saves in package-lock.json.
    issue: 265,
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
    issue: 266,
    explains({ found, plain, reflink, path, run, workDir }) {
      if (path.status !== 'done-after-resolve' || !run.some((arg) => arg.startsWith('--omit='))) return [];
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
      const more = ours.audited >= npm.audited && ours.funded >= npm.funded;
      return more && ours.rest === npm.rest ? keysOf(entriesOf(found, 'stdout')) : [];
    },
  },
  {
    // After npm resolved the tree, bundled packages that nothing needs lose `extraneous`.
    issue: 271,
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
    issue: 272,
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
    // `npm ci` keeps the folder of a workspace's `node_modules` when it has nothing to put there.
    issue: 273,
    explains({ found, plain, run }) {
      if (run[0] !== 'ci') return [];
      return keysOf(
        entriesOf(found, 'node_modules').filter(([, { text }]) => {
          const folder = /^- d (packages\/[^/]+\/node_modules) /.exec(text)?.[1];
          return folder !== undefined && !plain.tree.includes(` ${folder}/`);
        }),
      );
    },
  },
];

/**
 * Splits differences into the unknown ones and the issues that explain the rest. `diverged` says that
 * a known one left other files behind, so later steps no longer start from the same project.
 */
export function splitKnown(context) {
  const unknown = new Map(context.found);
  const issues = [];
  let diverged = false;
  for (const { issue, explains } of RULES) {
    const keys = [...new Set(explains({ ...context, found: unknown }))];
    if (keys.length === 0) continue;
    issues.push(issue);
    for (const key of keys) {
      diverged ||= !['stdout', 'stderr'].includes(unknown.get(key).kind);
      unknown.delete(key);
    }
  }
  return { unknown, issues, diverged };
}
