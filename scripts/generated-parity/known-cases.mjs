// The smallest project we have for each known difference. A run with `--known` installs them and
// reports each one that no longer differs, so that `known-issues.mjs` can't keep a rule nobody needs.
//
// `known` is the name of its rule. `npm` lists the majors whose newest version has the difference, and
// `versions` the first and last version, where we know them. `except` is a range that doesn't have it.
// With `timing`, a case may also not differ. `cpus` is how many it needs. Delete the case together with the rule.

import os from 'node:os';
import { order } from './known-issues.mjs';
import { lifecycleCase, SEVERAL_FAILURES } from './lifecycle.mjs';

const manifest = (fields) => ({ name: 'project', version: '1.0.0', ...fields });
const step = (command, ...edits) => ({ edits, run: command.split(' ') });
const set = (section, name, value, file = 'package.json') => ({ file, key: [section, name], value });

const CASES = [
  {
    // npm prints one of the two failures. npm-reflink lists the other one below it. Both scripts have to
    // run at once, and npm runs one fewer than there are CPUs.
    known: 'several failed install scripts',
    npm: [10, 11, 12],
    cpus: 3,
    ...lifecycleCase(SEVERAL_FAILURES),
  },
  {
    // npm prints "and audited 2 packages" and "found 0 vulnerabilities". The Fast-Path doesn't.
    known: 'no audit on the Fast-Path',
    npm: [10, 11, 12],
    packages: { a: { '1.0.0': {} } },
    files: { 'package.json': manifest({ dependencies: { a: '1.0.0' } }) },
    steps: [step('ci')],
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
    // The second install adds `b`, which only the skipped `a` needs. Step 1 passes `--audit` so npm
    // makes `node_modules` first.
    known: 'command only a skipped package needs',
    npm: [11],
    versions: ['11.3.0', '11.6.1'],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' }, os: ['win32'] } },
      b: { '1.0.0': { bin: { tool: 'b.js' } } },
      c: { '1.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { c: '1.0.0' }, optionalDependencies: { a: '1.0.0' } }) },
    steps: [step('ci --audit'), step('install')],
  },
  {
    // The skipped `skip` has a link to `b`. npm installs `b` and what is in its folder, but doesn't list them.
    known: 'target of a link in a skipped package',
    npm: [11, 12],
    except: ['11.0.0', '11.6.1'],
    packages: {
      a: { '1.0.0': { dependencies: { b: '1.0.0' } }, '2.0.0': { dependencies: { b: '^2.0.0' } } },
      b: { '1.0.0': { optionalDependencies: { skip: '^1.0.0' } }, '2.0.0': { dependencies: { a: '^1.0.0' } } },
      skip: { '1.0.0': { dependencies: { b: '^2.0.0' }, os: ['win32'] }, '2.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { a: '^2.0.0' }, optionalDependencies: { skip: '^2.0.0' } }) },
    steps: [step('ci')],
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
  {
    // npm skips `a`, and leaves `node_modules/a/node_modules/b` with its bundle.
    known: 'nested bundler of a skipped package',
    npm: [10],
    packages: {
      a: { '1.0.0': { dependencies: { b: '>=2.1.0' }, optionalDependencies: { d: '>=2.1.0' }, os: ['win32'] }, '2.0.0': {} },
      b: {
        '0.3.1': {},
        '2.1.0': { optionalDependencies: { d: '1.2.3' }, bundleDependencies: ['c'], $bundled: { a: '2.0.0', c: '2.0.0', d: '2.1.0' } },
      },
      c: { '2.0.0': { optionalDependencies: { a: '2.0.0' } } },
      d: { '1.2.3': { optionalDependencies: { a: '1.x' } }, '2.1.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { b: '^0.3.1' }, optionalDependencies: { a: '~1.0.0' } }) },
    steps: [step('install')],
  },
  {
    // Removing the override leaves the tree unchanged, yet npm re-extracts the non-bundled `beta`
    // inside the unchanged bundler `delta` and prints "added 1 package". npm-reflink says "up to date".
    known: 'added count for an unchanged package inside a bundle',
    npm: [10, 11, 12],
    packages: {
      '@one/kappa': {
        '1.1.0': { peerDependencies: { beta: '1.0.0' }, peerDependenciesMeta: { beta: { optional: true } } },
        '1.2.3': {},
      },
      delta: {
        '2.0.0': { dependencies: { alpha: '^1.2.3' }, bundleDependencies: true, $bundled: { alpha: '1.2.3', '@one/kappa': '1.1.0', beta: '1.0.0' } },
        '2.1.0': { dependencies: { beta: '^1.2.3', alpha: '^1.2.3' } },
      },
      beta: {
        '1.0.0': { dependencies: { alpha: '>=0.3.0' }, peerDependencies: { delta: '~2.0.0' }, peerDependenciesMeta: { delta: { optional: true } } },
        '1.2.3': {},
      },
      alpha: {
        '1.2.3': { dependencies: { '@one/kappa': '1.1.0', 'delta-alias': 'npm:delta@latest', beta: '^1.0.0' }, bundleDependencies: ['@one/kappa', 'beta'], $bundled: { '@one/kappa': '1.1.0', beta: '1.0.0' } },
      },
    },
    files: { 'package.json': manifest({ dependencies: { delta: '*', '@one/kappa': '^1.1.0' } }) },
    steps: [
      step('ci'),
      step('install', { file: 'package.json', key: ['overrides'], value: { beta: '1.2.3' } }),
      step('install', set('optionalDependencies', 'beta', '1.x')),
      step('install', { file: 'package.json', key: ['overrides'], value: null }),
    ],
  },
  {
    // npm saved `.store/@s/a` in package-lock.json and claims `node_modules/b` and `node_modules/@t/c`
    // for its bundle. It deletes the link of `b`, leaves an empty `@t` folder and lists both.
    known: 'removed bundler drops a required link with linked',
    npm: [12],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      '@s/a': { '1.0.0': { dependencies: { b: '^1.0.0' }, bundleDependencies: ['b'], $bundled: { b: '1.0.0' } } },
      b: { '1.0.0': {}, '2.0.0': { optionalDependencies: { '@t/c': '1.0.0' }, bin: { b: 'b.js' }, funding: 'https://example.com/b', $binMode: 0o644 } },
      '@t/c': { '1.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { '@s/a': '1.0.0', b: '^1.0.0' } }) },
    steps: [
      step('ci'),
      step('install', { remove: 'package-lock.json' }),
      step('install', set('dependencies', '@s/a', null), set('dependencies', 'b', '2.0.0')),
    ],
  },
  {
    // Changing `zeta-js` from an installed version to a skipped optional bundler makes npm 10 crash
    // with ENOENT in `_loadBundlesAndUpdateTrees`. npm-reflink finishes cleanly.
    known: 'npm 10 ENOENT loading a skipped optional bundle',
    npm: [10],
    packages: {
      'zeta-js': {
        '0.3.1': { dependencies: { 'lambda.js': '^2.0.0', nu: '^1.2.3' }, os: ['win32'], bundleDependencies: ['lambda.js', 'nu'], $bundled: { 'lambda.js': '2.0.0', nu: '1.2.3' } },
        '1.2.3': { dependencies: { 'lambda.js': '1.0.0' } },
      },
      nu: { '1.0.0': {}, '1.2.3': { dependencies: { 'lambda.js': '^1.0.0' }, engines: { node: '>=99' } } },
      '@one/alpha': { '1.1.0': { dependencies: { 'lambda.js': '>=2.0.0' } }, '2.0.0': {} },
      'lambda.js': { '1.0.0': {}, '2.0.0': {}, '2.1.0': { optionalDependencies: { 'zeta-js': '^0.3.0' } } },
    },
    files: { 'package.json': manifest({ dependencies: { nu: '1.0.0', '@one/alpha': '^1.1.0' }, optionalDependencies: { 'zeta-js': '^1.1.0' } }) },
    steps: [
      step('ci'),
      step('install', set('devDependencies', 'lambda.js', '2.1'), set('optionalDependencies', 'zeta-js', '^0.3.1')),
    ],
  },
  {
    // npm loads the bundles of `mu_1` and `@two/beta` at once, and the last one decides the `peer` flag of
    // `mu_1`. Its own bundle has another bundle inside, so npm mostly finishes it last.
    known: 'peer flag with several bundles',
    timing: true,
    npm: [11],
    versions: ['11.6.1', '11.6.2'],
    packages: {
      'lambda.js': { '2.0.0': { peerDependencies: { mu_1: '*' } } },
      mu_1: { '3.0.0': { dependencies: { '@two/beta': '0.x' }, bundleDependencies: ['@two/beta'], $bundled: { '@two/beta': '0.3.1' } } },
      '@two/beta': { '0.3.1': { dependencies: { delta: 'latest' }, bundleDependencies: ['delta'] } },
      epsilon: { '1.1.0': { peerDependencies: { 'lambda.js': '>=0.3.0' } } },
      delta: { '0.3.0': { optionalDependencies: { epsilon: '~1.1.0' } } },
    },
    files: {
      'package.json': manifest({ workspaces: ['packages/*'] }),
      'packages/b/package.json': { name: '@one/ws-b', version: '1.0.0', dependencies: { '@two/beta': '^0.3.1', delta: '^0.3.0' } },
    },
    steps: [step('ci')],
  },
  {
    // Arborist crashes in `_moveBackRetiredUnchanged` with ERR_INVALID_ARG_TYPE ("from" received
    // undefined). npm-reflink completes the install cleanly. Step 1 passes `--audit` so both sides
    // start step 2 from the same `node_modules` without diverging on `bin of a skipped package`.
    known: 'npm rollback crash with ERR_INVALID_ARG_TYPE',
    npm: [10],
    packages: {
      'zeta-js': { '1.0.0': { dependencies: { beta: '*', 'lambda.js': '1.0.0' }, bin: { beta: 'bin/beta.js' } } },
      alpha: {
        '2.1.0': { dependencies: { delta: '^0.3.0', 'lambda.js': '~0.3.1', 'mu_1-alias': 'npm:mu_1@1.0.0' }, bin: { run: 'bin/run.js' } },
      },
      beta: { '2.1.0': { bin: { beta: 'bin/beta.js', run: 'bin/run.js' } } },
      '@one/alpha': { '0.3.0': { dependencies: { delta: '^0.3.0', mu_1: '^2.1.0' } }, '2.0.0': {} },
      mu_1: {
        '1.0.0': { dependencies: { 'lambda.js': '0.3.1', epsilon: '2.0.0', nu: '0.3' }, bin: 'cli.js', bundleDependencies: ['epsilon'], $bundled: { epsilon: '2.0.0' } },
        '2.1.0': { dependencies: { delta: '^1.2.3' } },
      },
      delta: { '0.3.0': { bin: { tool: 'bin/tool.js', run: 'bin/run.js' } }, '1.2.3': { dependencies: { nu: '^0.3.0', 'lambda.js': '3.0.0-beta.1', epsilon: '^2.0.0' } } },
      'lambda.js': {
        '0.3.1': { bin: 'cli.js' },
        '1.0.0': { peerDependencies: { '@one/alpha': '*', alpha: '>=1 || >=0.3.0' } },
        '3.0.0-beta.1': { dependencies: { nu: '>=0.3.0 <9' } },
      },
      nu: {
        '0.3.1': { bin: { tool: 'bin/tool.js' } },
        '2.0.0': { dependencies: { epsilon: '~1.1.0' }, bin: 'cli.js' },
      },
      epsilon: { '1.1.0': {}, '2.0.0': {} },
    },
    files: { 'package.json': manifest({ dependencies: { 'lambda.js': '3.0.0-beta.1', 'zeta-js': '1.0.0' }, devDependencies: { '@one/alpha': '^2.0.0' } }) },
    steps: [
      step('ci --omit=peer --audit'),
      step('install --omit=peer', set('devDependencies', '@one/alpha', '2.0.0 || 0.3.0'), set('devDependencies', 'nu', '^2.0.0')),
    ],
  },
  {
    // With `linked` on npm 11, unpacking `@two/beta` beneath the store link `node_modules/nu` races
    // with replacing `node_modules/nu`. Waiting for the link preserves workspaces and keeps `@two/beta`.
    known: 'package extracted below a store link with linked',
    timing: true,
    npm: [11],
    except: ['11.0.0', '11.7.0'],
    npmrc: { 'install-strategy': 'linked' },
    packages: {
      nu: { '2.1.0': { optionalDependencies: { '@two/beta': '^1.1.0' } } },
      '@two/beta': { '1.1.0': { bin: 'cli.js', os: ['linux'], libc: ['musl'] } },
      delta: { '1.0.0': { dependencies: { epsilon: '1.1.0' }, bundleDependencies: ['epsilon'], $bundled: { epsilon: '1.1.0' } }, '2.1.0': { dependencies: { epsilon: '^2.1.0' } } },
      epsilon: { '1.1.0': {}, '2.1.0': {} },
    },
    files: {
      'package.json': manifest({ dependencies: { epsilon: '~1.1.0' }, workspaces: ['packages/*'] }),
      'packages/a/package.json': { name: 'ws-a', version: '1.0.0', dependencies: { delta: '^1.0.0' } },
    },
    steps: [
      step('ci'),
      step('install', set('dependencies', 'delta', '2.1.0'), set('optionalDependencies', 'nu', '2.1.0'), { remove: 'package-lock.json' }),
    ],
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

/** Whether this machine has the CPUs a case needs. */
export const hasCpusFor = ({ cpus = 1 }, available = os.availableParallelism()) => available >= cpus;

/** Whether `version` of npm has the difference of a known case. */
export function appliesTo({ npm, versions, except }, version) {
  const within = ([first, last]) => order(version, first) >= 0 && order(version, last) <= 0;
  if (!npm.includes(Number(version.split('.')[0]))) return false;
  return (!versions || within(versions)) && !(except && within(except));
}
