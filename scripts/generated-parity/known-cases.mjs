// The smallest project we have for each known difference. A run with `--known` installs them and
// reports each one that no longer differs, so that `known-issues.mjs` can't keep a rule nobody needs.
//
// `known` is the name of its rule. `npm` lists the majors whose newest version has the difference, and
// `versions` the first and last version, where we know them. `except` is a range that doesn't have it.
// With `timing`, a case may also not differ. Delete the case together with the rule.

import { order } from './known-issues.mjs';

const manifest = (fields) => ({ name: 'project', version: '1.0.0', ...fields });
const step = (command, ...edits) => ({ edits, run: command.split(' ') });
const set = (section, name, value, file = 'package.json') => ({ file, key: [section, name], value });

const CASES = [
  {
    // npm prints "and audited 2 packages" and "found 0 vulnerabilities". The Fast-Path doesn't.
    known: 'no audit on the Fast-Path',
    npm: [10, 11, 12],
    packages: { a: { '1.0.0': {} } },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' } }) },
    steps: [step('ci')],
  },
  {
    // `b` is no longer only a dev dependency. The Hidden Lockfile keeps `"dev": true` on it.
    known: 'old flags in the Hidden Lockfile',
    npm: [10, 11, 12],
    packages: { a: { '1.0.0': { dependencies: { b: '1.0.0' } } }, b: { '1.0.0': {} } },
    files: { 'package.json': manifest({ devDependencies: { a: '1.0.0' } }) },
    steps: [step('ci'), step('install', set('dependencies', 'b', '^1.0.0'))],
  },
  {
    // npm marks the bundled `b` as extraneous in both lockfiles. npm-reflink doesn't.
    known: 271,
    npm: [10, 11, 12],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' } }) },
    steps: [step('ci'), step('install', set('dependencies', 'a', null), { remove: 'package-lock.json' })],
  },
  {
    // npm 10 links no `tool`, because the skipped `a` claims the name. The Fast-Path links `b`'s.
    known: 'bin of a skipped package',
    npm: [10, 11],
    versions: ['10.8.0', '11.6.1'],
    packages: { a: { '1.0.0': { bin: { tool: 'a.js' }, os: ['win32'] } }, b: { '1.0.0': { bin: { tool: 'b.js' } } } },
    files: { 'package.json': manifest({ dependencies: { b: '1.0.0' }, optionalDependencies: { a: '1.0.0' } }) },
    steps: [step('ci')],
  },
  {
    // npm keeps the empty `packages/a/node_modules`. The Fast-Path deletes it.
    known: 'empty node_modules of a workspace',
    npm: [10, 11, 12],
    packages: { b: { '1.0.0': {}, '2.0.0': {} } },
    files: {
      'package.json': manifest({ dependencies: { b: '2.0.0' }, workspaces: ['packages/*'] }),
      'packages/a/package.json': { name: 'a', version: '1.0.0', dependencies: { b: '1.0.0' } },
    },
    steps: [step('ci'), step('install', set('dependencies', 'b', '1.0.0')), step('ci')],
  },
  {
    // npm leaves out `packages/d/node_modules/a`, and the workspace gets `a` 1.1.0.
    known: 'workspace copy of an overridden package',
    npm: [11],
    versions: ['11.3.0', '11.13.0'],
    packages: { a: { '1.0.0': {}, '1.1.0': {} } },
    files: {
      'package.json': manifest({ dependencies: { a: '^1.0.0' }, workspaces: ['packages/*'], overrides: { a: { b: '1.0.0' } } }),
      'packages/d/package.json': { name: 'd', version: '1.0.0', dependencies: { a: '1.0.0' } },
    },
    steps: [step('ci')],
  },
  {
    // npm installs `lk/node_modules/a` again and prints "added 1 package". npm-reflink prints "up to date".
    known: 'packages of an omitted link',
    npm: [10, 11],
    versions: ['10.8.0', '11.17.0'],
    packages: { a: { '1.0.0': {}, '2.0.0': {} } },
    files: {
      'package.json': manifest({ dependencies: { a: '2.0.0' }, devDependencies: { lk: 'file:lk' } }),
      'lk/package.json': { name: 'lk', version: '1.0.0', dependencies: { a: '1.0.0' } },
    },
    steps: [step('install --omit=dev'), step('install --omit=dev')],
  },
  {
    // npm deletes `b`, which `a` bundles, because it forgets that the skipped `skip` needs `a`.
    known: 'bundled package only a skipped one needs',
    npm: [10, 11],
    versions: ['10.8.0', '11.2.0'],
    packages: {
      skip: { '1.0.0': { optionalDependencies: { a: '1.0.0' }, os: ['win32'] } },
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': {} },
    },
    files: {
      'package.json': manifest({ optionalDependencies: { skip: '1.0.0' }, workspaces: ['packages/*'] }),
      'packages/c/package.json': { name: 'c', version: '1.0.0' },
    },
    steps: [step('install'), step('install --omit=dev')],
  },
  {
    // npm creates an empty `node_modules/a/node_modules/b`. The Fast-Path doesn't.
    known: 'empty folder of an omitted package',
    npm: [11],
    versions: ['11.6.1', '11.6.1'],
    packages: { a: { '1.0.0': {}, '2.0.0': { optionalDependencies: { b: '1.0.0' } } }, b: { '1.0.0': {}, '2.0.0': {} } },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' }, optionalDependencies: { b: '2.0.0' } }) },
    steps: [step('install --omit=optional'), step('install --omit=optional', set('dependencies', 'a', '2.0.0'))],
  },
  {
    // npm leaves an empty `node_modules/a/node_modules`. npm-reflink replaces `a`.
    known: 'package with a shared command before npm 11.6.2',
    npm: [10],
    packages: {
      a: { '1.0.0': { dependencies: { b: '2.0.0' }, bin: { tool: 'a.js' } } },
      b: { '1.0.0': { bin: { tool: 'b.js' } }, '2.0.0': {} },
      c: { '1.0.0': { os: ['win32'], bundleDependencies: ['d'] } },
    },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0', b: '1.0.0' }, optionalDependencies: { c: '1.0.0' } }) },
    steps: [step('install'), step('install', set('dependencies', 'b', '2.0.0'))],
  },
  {
    // npm leaves `node_modules/.package-lock.json`. The Fast-Path deletes `node_modules`.
    known: 'node_modules of an empty install',
    npm: [10, 11, 12],
    packages: { a: { '1.0.0': {} } },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' } }) },
    steps: [step('install'), step('install', set('dependencies', 'a', null)), step('ci')],
  },
  {
    // npm lists the skipped `a` in the Hidden Lockfile. The nightly run has newer versions of npm 11.
    known: 'ideallyInert packages',
    npm: [11],
    versions: ['11.3.0', '11.6.1'],
    packages: { a: { '1.0.0': { os: ['win32'] } }, b: { '1.0.0': {} } },
    files: { 'package.json': manifest({ dependencies: { b: '1.0.0' }, optionalDependencies: { a: '1.0.0' } }) },
    steps: [step('ci')],
  },
  {
    // npm prints "tarball data for ws-d seems to be corrupted" before it says that `@one/kappa` is
    // deprecated, and npm-reflink after it. This is about timing, so it needs these exact packages.
    known: 'order of tarball warnings',
    timing: true,
    npm: [10],
    versions: ['10.8.0', '10.8.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      '@one/kappa': { '1.2.3': {}, '2.0.0': { peerDependencies: { alpha: '>=0.3.0' }, deprecated: '@one/kappa 2.0.0 is old' } },
      alpha: { '1.2.3': { optionalDependencies: { 'lambda.js': '^1.2.3' } } },
      'lambda.js': { '1.2.3': { peerDependencies: { '@one/kappa': '>=0.3.0' } } },
      'zeta-js': { '0.3.0': {} },
    },
    files: {
      'package.json': manifest({ optionalDependencies: { 'lambda.js': '>=1.2.3' }, workspaces: ['packages/*'] }),
      'packages/a/package.json': { name: 'ws-a', version: '1.0.0' },
    },
    steps: [
      step('install', {
        file: 'packages/d/package.json',
        key: [],
        value: {
          name: 'ws-d',
          version: '1.0.0',
          dependencies: { '@one/kappa': '>=2.0.0', 'ws-a': '*' },
          devDependencies: { 'zeta-js': '^0.3.0' },
        },
      }),
      step('install', { file: 'package.json', key: ['overrides'], value: { '@one/kappa': '1.2.3' } }),
    ],
  },
  {
    // `a` bundles `c`, which has a peer dependency on `a`, and the workspace has a `c` of its own. The
    // Hidden Lockfile loses `"inBundle": true` on `node_modules/a/node_modules/c`.
    known: 'inBundle flag in the Hidden Lockfile',
    npm: [11, 12],
    except: ['11.0.0', '11.6.1'],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0', c: '1.0.0', d: '1.0.0' } } },
      b: { '1.0.0': { dependencies: { c: '1.0.0' }, optionalDependencies: { d: '1.0.0' } } },
      c: { '1.0.0': { peerDependencies: { a: '*' } } },
      d: { '1.0.0': { peerDependencies: { a: '*' }, engines: { node: '>=99' } } },
    },
    files: {
      'package.json': manifest({ workspaces: ['packages/*'] }),
      'packages/w/package.json': { name: 'w', version: '1.0.0', dependencies: { c: '1.0.0' } },
    },
    steps: [step('install'), step('install', set('dependencies', 'a', '1.0.0', 'packages/w/package.json'))],
  },
  {
    // `a` 1.0.0 moves in package-lock.json, not in `.store`. Only npm then writes its integrity in the
    // Hidden Lockfile, and the next install drops it.
    known: 'integrity in the Hidden Lockfile with linked',
    npm: [11, 12],
    except: ['11.0.0', '11.7.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: { a: { '1.0.0': {}, '2.0.0': {} } },
    files: {
      'package.json': manifest({ workspaces: ['packages/*'] }),
      'packages/b/package.json': { name: 'b', version: '1.0.0', dependencies: { a: '1.0.0' } },
    },
    steps: [step('ci'), step('install --omit=optional', set('optionalDependencies', 'a', '2.0.0'))],
  },
  {
    // npm still lists `a` in the Hidden Lockfile. Its folder in `.store` is gone.
    known: 'removed package in the Hidden Lockfile with linked',
    npm: [11, 12],
    except: ['11.0.0', '11.7.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' } }) },
    steps: [step('install'), step('install', set('dependencies', 'a', null), set('dependencies', 'b', '1.0.0'), { remove: 'package-lock.json' })],
  },
  {
    // The tarball of `a` lacks the `c` that its bundled `b` needs. npm says "added 2 packages", and
    // npm-reflink 3.
    known: 'package missing from a bundle, with a bundle of its own',
    npm: [10, 11, 12],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0', c: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': { dependencies: { c: '*' } } },
      c: { '1.0.0': { dependencies: { d: '1.0.0' }, bundleDependencies: ['d'], $bundled: { d: '1.0.0' } }, '2.0.0': {} },
      d: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0', c: '2.0.0' } }) },
    steps: [step('install', { remove: 'package-lock.json' })],
  },
  {
    // The tarball of `a` lacks the `c` it should bundle. npm leaves `"peer": true` out for `b`, which `d`
    // has as a peer dependency.
    known: 'peer flag in the Hidden Lockfile',
    npm: [11],
    versions: ['11.6.1', '11.6.2'],
    packages: {
      a: { '0.3.1': { dependencies: { d: '~1.0.0' }, bundleDependencies: ['c'] }, '1.0.0': { dependencies: { 'd-alias': 'npm:d@^2.0.0' } } },
      b: { '1.1.0': { dependencies: { d: '~2.0.0', c: '>=1.0.0 <9' } } },
      c: { '0.3.0': {}, '1.0.0': {} },
      d: { '1.0.0': { optionalDependencies: { a: '^1.0.0' } }, '2.0.0': { peerDependencies: { b: '1.1.0' } } },
    },
    files: { 'package.json': manifest({ devDependencies: { c: '^0.3.0' }, optionalDependencies: { a: '^0.3.1' } }) },
    steps: [step('ci')],
  },
  {
    // npm says "added 4 packages" and npm-reflink says 3. The trees are the same. The skipped `d` needs
    // the package that is already there under the name `c-alias`.
    known: 'added count with linked',
    npm: [11, 12],
    except: ['11.0.0', '11.7.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      a: { '1.0.0': { dependencies: { 'c-alias': 'npm:c@^2.0.0' } }, '2.0.0': { optionalDependencies: { d: '1.0.0' } } },
      c: { '1.0.0': { dependencies: { a: '^1.0.0' } }, '2.0.0': {} },
      d: { '1.0.0': { dependencies: { c: '^2.0.0' }, os: ['win32'] } },
    },
    files: { 'package.json': manifest({ dependencies: { c: '^1.0.0' } }) },
    steps: [step('install', set('dependencies', 'a', '^2.0.0'))],
  },
  {
    // npm says "added 2 packages" the second time. The Fast-Path says 3 each time.
    known: 'second npm ci over a workspace on npm 10',
    npm: [10],
    versions: ['10.8.0', '10.8.0'],
    packages: { b: { '1.0.0': {}, '2.0.0': {} } },
    files: {
      'package.json': manifest({ dependencies: { b: '1.0.0' }, workspaces: ['packages/*'] }),
      'packages/a/package.json': { name: 'a', version: '1.0.0', dependencies: { b: '2.0.0' } },
    },
    steps: [step('ci'), step('ci')],
  },
  {
    // npm says "added 2 packages", and npm-reflink "added 1 package". Only npm-reflink writes
    // `"inBundle": true` on `c`.
    known: 'bundled package counted as added',
    npm: [10, 11, 12],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0', c: '1.0.0' } } },
      b: { '1.0.0': { dependencies: { a: '1.0.0', c: '1.0.0' } } },
      c: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({}) },
    steps: [step('install', set('dependencies', 'a', '1.0.0'))],
  },
  {
    // npm 10 warns that `b` 2.0.0 and `b` 3.0.0 are deprecated, though they don't stay in `node_modules`.
    known: 'deprecated package below a skipped one on npm 10',
    npm: [10],
    packages: {
      a: { '1.0.0': { dependencies: { b: '2.0.0' }, os: ['win32'] } },
      b: { '1.0.0': {}, '2.0.0': { deprecated: 'b 2.0.0 is old' }, '3.0.0': { deprecated: 'b 3.0.0 is old' } },
      c: { '1.0.0': { dependencies: { b: '3.0.0' }, engines: { node: '>=99' } } },
    },
    files: { 'package.json': manifest({ dependencies: { b: '1.0.0' }, optionalDependencies: { a: '1.0.0', c: '1.0.0' } }) },
    steps: [step('ci')],
  },
  {
    // Plain npm deletes the link `tool` below `zeta-js` before it fails. With npm-reflink, npm doesn't
    // get there. This is about timing, so it needs these exact packages.
    known: 'links left by a failed install with linked',
    timing: true,
    npm: [10],
    versions: ['10.8.0', '10.8.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      beta: { '2.0.0': { dependencies: { epsilon: '2.x' } } },
      delta: { '1.0.0': {} },
      mu_1: { '0.3.0': {} },
      'zeta-js': { '2.1.0': { dependencies: { epsilon: '2.0.0' }, bin: { tool: 'bin/tool.js' } } },
      epsilon: { '2.0.0': { peerDependencies: { 'zeta-js': '2.1.0' }, bin: { tool: 'bin/tool.js' } } },
    },
    files: { 'package.json': manifest({ workspaces: ['packages/*'] }) },
    steps: [
      step('install', {
        file: 'packages/d/package.json',
        key: [],
        value: {
          name: 'ws-d',
          version: '1.0.0',
          dependencies: { delta: '^1.0.0', mu_1: '0.3.0' },
          devDependencies: { beta: '>=0.3.1' },
          bin: { alpha: 'bin/alpha.js', tool: 'bin/tool.js' },
        },
      }),
      step('install'),
    ],
  },
  {
    // The bundle of `a` has two commands named `run`, and `.bin/run` is `c`'s. npm makes `d`'s file
    // executable too.
    known: 'mode of a bundled bin without a link',
    npm: [10, 11, 12],
    except: ['11.0.0', '11.6.2'],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0', c: '1.0.0', d: '1.0.0' } } },
      b: { '1.0.0': { dependencies: { c: '1.0.0' } } },
      c: { '1.0.0': { dependencies: { d: '1.0.0' }, peerDependencies: { e: '*' }, bin: { run: 'bin/run.js' } } },
      d: { '1.0.0': { bin: { run: 'bin/run.js' }, $binMode: 0o644 } },
      e: { '1.0.0': { dependencies: { a: '1.0.0' } } },
    },
    files: { 'package.json': manifest({ dependencies: { e: '1.0.0' } }) },
    steps: [step('install', { remove: 'package-lock.json' })],
  },
  {
    // npm skips `a`, and with it `b`. npm's package-lock.json has the `c` that `b` bundles.
    known: 288,
    npm: [10],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, os: ['win32'] } },
      b: { '1.0.0': { bundleDependencies: ['c'], $bundled: { c: '1.0.0' } } },
      c: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({}) },
    steps: [step('install', set('optionalDependencies', 'a', '1.0.0'))],
  },
  {
    // npm says that the bundled `d` is deprecated. `b` needs a newer `c` than the one in the bundle.
    known: 'deprecated package in a bundle',
    npm: [11, 12],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, bundleDependencies: true, $bundled: { b: '1.0.0', c: '1.0.0', d: '1.0.0' } } },
      b: { '1.0.0': { dependencies: { c: '^2.0.0' } } },
      c: { '1.0.0': { dependencies: { d: '^1.0.0' }, peerDependencies: { a: '~2.0.0' } }, '2.0.0': {} },
      d: { '1.0.0': { deprecated: 'd 1.0.0 is old' } },
    },
    files: { 'package.json': manifest({ dependencies: { a: '~1.0.0', b: '^1.0.0' }, overrides: { b: '1.0.0' } }) },
    steps: [step('install', { file: 'package.json', key: ['overrides'], value: null })],
  },
  {
    // npm warns "a@1.0.0: [object Object]". The lockfile it saves doesn't have the value.
    known: 'deprecated value npm does not save',
    npm: [10, 11, 12],
    packages: { a: { '1.0.0': { deprecated: {} } } },
    files: { 'package.json': manifest({}) },
    steps: [step('install', set('dependencies', 'a', '1.0.0'))],
  },
  {
    // `a` bundles `c`, whose own list is `["d", "b"]`. npm-reflink sorts it.
    known: 'order of bundleDependencies in the Hidden Lockfile',
    npm: [10, 11, 12],
    packages: {
      a: { '1.0.0': { dependencies: { c: '1.0.0' }, bundleDependencies: ['c'], $bundled: { b: '1.0.0', c: '1.0.0', d: '1.0.0' } } },
      b: { '1.0.0': {} },
      c: { '1.0.0': { dependencies: { b: '1.0.0', d: '1.0.0' }, bundleDependencies: ['d', 'b'] } },
      d: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({}) },
    steps: [step('install', set('dependencies', 'a', '1.0.0'))],
  },
  {
    // The override gives `a` below `c` the 1.0.0, whose peer dependency needs a second `c`.
    known: 'npm ci rejects its own lockfile',
    npm: [11, 12],
    packages: {
      a: { '1.0.0': { peerDependencies: { c: '>=1 || >=0.3.0' } }, '2.0.0': { dependencies: { d: '^1.0.0' } } },
      b: { '1.0.0': { dependencies: { a: '2.0.0' } }, '2.0.0': {} },
      c: { '2.0.0': { dependencies: { b: '>=2.0.0' } }, '3.0.0-beta.1': { dependencies: { e: '^1.0.0' } } },
      d: { '1.0.0': { peerDependencies: { b: '1.0.0' } } },
      e: { '1.0.0': { dependencies: { a: '^1.0.0' } } },
    },
    files: {
      'package.json': manifest({ devDependencies: { c: '3.0.0-beta.1' }, optionalDependencies: { b: '^1.0.0' }, overrides: { c: { a: '1.0.0' } } }),
    },
    steps: [step('ci')],
  },
  {
    // `a` bundles `c`, which needs the `a` that bundles it, and `b`, which needs a newer `a`.
    known: 'damaged lockfile warning',
    npm: [10, 11],
    versions: ['10.8.0', '11.6.1'],
    packages: {
      a: {
        '1.0.0': { dependencies: { d: '1.0.0' }, optionalDependencies: { b: '1.0.0' }, bundleDependencies: true, $bundled: { b: '1.0.0', c: '1.0.0' } },
        '1.1.0': { optionalDependencies: { b: '~1.0.0' } },
      },
      b: { '1.0.0': { dependencies: { a: '^1.1.0', c: '^1.0.0' } } },
      c: { '1.0.0': { dependencies: { a: '1.0.0' }, engines: { node: '>=99' } } },
      d: { '1.2.3': {} },
    },
    files: { 'package.json': manifest({ dependencies: { a: '^1.0.0' } }) },
    steps: [step('install')],
  },
];

export const KNOWN_CASES = CASES.map(({ known, ...testCase }) => ({
  seed: `known-${String(known).replaceAll(' ', '-')}`,
  npmrc: {},
  publicTarballs: false,
  known,
  ...testCase,
}));

/** Whether a finished run of a known case no longer had its difference. */
export const hasStopped = ({ known, timing }, { status, steps }) =>
  known !== undefined && !timing && status === 'identical' && !steps.some((step) => step.known.includes(known));

/** Whether `version` of npm has the difference of a known case. */
export function appliesTo({ npm, versions, except }, version) {
  const within = ([first, last]) => order(version, first) >= 0 && order(version, last) <= 0;
  if (!npm.includes(Number(version.split('.')[0]))) return false;
  return (!versions || within(versions)) && !(except && within(except));
}
