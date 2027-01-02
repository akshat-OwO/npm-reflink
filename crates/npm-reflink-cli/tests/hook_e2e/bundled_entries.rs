use super::*;

#[test]
fn reading_a_bundle_reports_a_change_only_when_npm_writes_one() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const path = require('node:path');
const { postResolveApplyBundles, postResolveDiff, postResolveReadBundles } = require(
  process.argv[1],
);
const arborist = path.dirname(
  require.resolve('@npmcli/arborist/package.json', { paths: [process.argv[2]] }),
);
const Shrinkwrap = require(path.join(arborist, 'lib', 'shrinkwrap.js'));

const FLAGS = ['extraneous', 'dev', 'optional', 'devOptional', 'peer'];
const LOCATION = 'node_modules/bundler/node_modules/inner';
const tarball = {
  resolved: 'https://registry.npmjs.org/inner/-/inner-1.0.0.tgz',
  integrity: 'sha512-AAAA',
};
const states = [];
for (let bits = 0; bits < 2 ** FLAGS.length; bits++) {
  const flags = Object.fromEntries(FLAGS.map((flag, i) => [flag, Boolean(bits & (1 << i))]));
  states.push(flags, { ...flags, ...tarball });
}
const outside = { location: 'node_modules/outside', children: new Map(), edgesOut: new Map() };
const read = async (
  before,
  { installed = {}, placed = [], skipped, isOnDisk = true, bundleFlags, calcDepFlags },
) => {
  const inner = {
    ...{ resolved: null, integrity: null, ...before },
    location: LOCATION,
    path: `/p/${LOCATION}`,
    realpath: `/p/${LOCATION}`,
    name: 'inner',
    packageName: 'inner',
    package: { version: '1.0.0' },
    inBundle: true,
    children: new Map(),
    edgesOut: new Map(),
  };
  const bundler = {
    location: 'node_modules/bundler',
    depth: 1,
    children: new Map([['inner', inner]]),
    edgesOut: new Map(),
  };
  const tree = {
    inventory: new Map([
      [bundler.location, bundler],
      [inner.location, inner],
      [outside.location, outside],
    ]),
  };
  bundler.root = tree;
  inner.root = tree;
  const written = () => JSON.stringify(Shrinkwrap.metaFromNode(inner, '/p'));
  const was = written();
  const result = { diff: { added: placed, changed: [] }, skipped, bundleFlags };
  const reported = placed.length > 0
    ? (
        await postResolveApplyBundles({
          fs: require('node:fs'),
          arb: { options: {} },
          tree,
          bundlers: { loaded: [bundler], unloaded: [] },
          skipped: {},
          result,
          isOnDisk: () => isOnDisk,
          calcDepFlags,
        })
      ).changed
    : postResolveReadBundles({
        bundlers: [bundler],
        result,
        installed,
      });
  if (skipped) {
    const inventory = new Map([[bundler.location, bundler]]);
    const { children } = postResolveDiff(result, { inventory });
    assert.deepEqual(children.map(({ action, ideal }) => [action, ideal.location]), [['ADD', bundler.location]]);
  }
  return { reported, differs: written() !== was, inner };
};

(async () => {
  let kept = 0;
  for (const before of states) {
    for (const after of states) {
      const what = `${JSON.stringify(before)} -> ${JSON.stringify(after)}`;
      const installed = { [LOCATION]: after };
      const unchanged = await read(before, { installed });
      assert.equal(unchanged.reported, unchanged.differs, `installed ${what}`);
      kept += unchanged.reported ? 0 : 1;
      const { resolved, integrity, ...flags } = after;
      const computed = await read(before, { installed, bundleFlags: { [LOCATION]: flags } });
      assert.equal(computed.reported, computed.differs, `computed ${what}`);
      const placed = await read(before, {
        placed: ['node_modules/bundler'],
        calcDepFlags: (bundler) => Object.assign(bundler.children.get('inner'), flags),
      });
      assert.equal(placed.reported, placed.differs, `placed ${what}`);
    }
  }
  assert.ok(kept > states.length, 'states that differ only in what npm leaves out');

  const skipped = { dev: true, optional: true };
  const { reported, inner } = await read(skipped, { installed: { [LOCATION]: skipped } });
  assert.deepEqual([reported, inner.devOptional], [false, true]);

  const marksPeer = await read({}, {
    placed: ['node_modules/bundler'],
    isOnDisk: false,
    calcDepFlags: () => { outside.peer = true; },
  });
  assert.equal(marksPeer.reported, true, 'npm marks a package that only the bundle needs as a peer');

  const [bundler, { resolved }] = ['node_modules/bundler', tarball];
  const locked = { ...tarball, optional: true, devOptional: true };
  for (const [what, options, expected] of [
    ['counted but skipped bundler', { placed: [bundler], skipped: [bundler] }, [false, resolved, true]],
    ['skipped for this platform', { placed: [bundler], isOnDisk: false }, [false, resolved, true]],
    ['downloaded on its own', { placed: [bundler, LOCATION] }, [false, resolved, true]],
    ['in the tarball', { placed: [bundler] }, [true, null, false]],
  ]) {
    const calcDepFlags = () => {};
    const { reported, inner } = await read(locked, { ...options, calcDepFlags });
    const kept = [inner.resolved, !inner.extraneous];
    assert.deepEqual([reported, ...kept], expected, what);
    assert.equal(inner.integrity, inner.resolved && tarball.integrity, what);
  }
})().catch((err) => { console.error(err); process.exitCode = 1; });
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn a_bundled_package_npm_fetched_again_is_saved_as_installed() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const path = require('node:path');
const { postResolveFetchedBundled, postResolveUseInstalledManifests } = require(process.argv[1]);
const arborist = path.dirname(
  require.resolve('@npmcli/arborist/package.json', { paths: [process.argv[2]] }),
);
const Node = require(path.join(arborist, 'lib', 'node.js'));
const Shrinkwrap = require(path.join(arborist, 'lib', 'shrinkwrap.js'));

const at = (name) => `node_modules/bundler/node_modules/${name}`;
const packed = { version: '1.0.0', inBundle: true, dependencies: { kept: '^1.0.0' } };
const fromRegistry = {
  ...{ name: 'fetched', version: '1.0.0', dependencies: { kept: '^1.0.0' } },
  ...{ _from: 'fetched@latest', _integrity: 'sha512-AAAA', deprecated: 'fetched is old' },
};
const load = () => {
  const root = new Node({ path: '/p', pkg: { dependencies: { bundler: '1.0.0' } } });
  const pkg = {
    ...{ name: 'bundler', version: '1.0.0' },
    ...{ dependencies: { fetched: '*' }, bundleDependencies: ['fetched'] },
  };
  const bundler = new Node({ parent: root, name: 'bundler', pkg });
  const fetched = new Node({ parent: bundler, name: 'fetched', pkg: fromRegistry });
  fetched.integrity = null;
  const kept = new Node({ parent: bundler, name: 'kept', pkg: { name: 'kept', version: '1.0.0' } });
  return { bundler, fetched, kept };
};
const found = ({ bundler }, added = []) =>
  postResolveFetchedBundled([bundler], { diff: { added, changed: [] } });

const tree = load();
assert.deepEqual(found(tree), [tree.fetched]);
assert.deepEqual(found(tree, ['node_modules/bundler']), [tree.fetched], 'its bundler is unpacked');
assert.deepEqual(found(tree, [at('fetched')]), [], 'it was downloaded on its own');

for (const installed of [null, {}, { [at('fetched')]: { link: true, resolved: 'x' } }]) {
  assert.equal(postResolveUseInstalledManifests([tree.fetched], installed), false);
  assert.equal(tree.fetched.package, fromRegistry);
}
assert.equal(postResolveUseInstalledManifests([tree.fetched], { [at('fetched')]: packed }), true);
const { version, dependencies, ...others } = Shrinkwrap.metaFromNode(tree.fetched, '/p');
assert.deepEqual([version, dependencies], [packed.version, packed.dependencies]);
assert.deepEqual(['integrity', 'deprecated', 'name'].filter((key) => key in others), []);
assert.equal(tree.fetched.edgesOut.get('kept').to, tree.kept);

const {
  postResolveTreeFacts, postResolvePutBackBundled, postResolveKeepInstalledBundles,
} = require(process.argv[1]);
const ideal = load();
const actual = load();
const root = ideal.bundler.root;
delete root.inert;
(async () => {
  const context = { path, arboristLib: path.join(arborist, 'lib'), installed: {}, options: {} };
  ideal.bundler.integrity = actual.bundler.integrity = 'sha512-AAAA';
  const nested = new Node({
    parent: ideal.fetched, name: 'shared', optional: true,
    pkg: { name: 'shared', version: '1.0.0', os: ['never'] },
  });
  const shared = new Node({
    parent: root, name: 'shared', optional: true,
    pkg: { name: 'shared', version: '1.0.0' },
  });
  const unsupported = () => postResolveTreeFacts(root, context).unsupported;
  assert.deepEqual(unsupported(), [at('fetched') + '/node_modules/shared']);
  const arb = { loadActual: async () => actual.bundler.root };
  assert.equal(await postResolvePutBackBundled(arb, root, context), null);
  assert.notEqual(nested.root, root);
  assert.equal(root.inventory.get('node_modules/shared'), shared);
  assert.deepEqual(unsupported(), []);

  const installed = {
    [ideal.bundler.location]: { integrity: ideal.bundler.integrity },
    [at('extra')]: { version: '1.0.0', optional: true, extraneous: true, inBundle: true, os: ['never'] },
  };
  const bundles = { loaded: [ideal.bundler], unloaded: [] };
  assert.equal(postResolveKeepInstalledBundles(bundles, { tree: root, installed }), true);
  assert.deepEqual(unsupported(), [at('extra')]);

  ideal.bundler.package.dependencies = { z: '1.0.0', a: '1.0.0' };
  const second = new Node({
    parent: root, name: 'a-b',
    pkg: { name: 'a-b', version: '1.0.0', bundleDependencies: ['x'] },
  });
  const first = new Node({
    parent: root, name: 'a_b',
    pkg: { name: 'a_b', version: '1.0.0', bundleDependencies: ['x'] },
  });
  assert.equal(postResolveTreeFacts(root, context).depOrder, undefined);
  assert.equal(postResolveTreeFacts(root, context).bundleOrder, undefined);
  const withOrder = postResolveTreeFacts(root, { ...context, includeDepOrder: true });
  assert.deepEqual(
    withOrder.depOrder,
    { [ideal.bundler.location]: { dependencies: ['z', 'a'] } },
  );
  assert.deepEqual(
    withOrder.bundleOrder,
    [first.location, second.location, ideal.bundler.location],
  );
  const prevRoot = new Node({ path: root.path, pkg: { name: 'root', version: '1.0.0' } });
  new Node({ parent: prevRoot, name: 'a_b', pkg: { name: 'a_b', version: '1.0.0' } });
  assert.deepEqual(
    postResolveTreeFacts(root, { ...context, includeDepOrder: true, actualTree: prevRoot }).bundleOrder,
    [second.location, ideal.bundler.location, first.location],
  );
})().catch((err) => { console.error(err); process.exitCode = 1; });
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn a_bundle_with_a_version_its_own_packages_reject_goes_to_npm() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { postResolveRejectedInBundle } = require(process.argv[1]);
const load = (name) => require(require.resolve(name, { paths: [process.argv[2]] }));
const [npa, semver] = [load('npm-package-arg'), load('semver')];

const bundler = 'node_modules/@s/bundler';
const at = (name) => `${bundler}/node_modules/${name}`;
const resolved = 'https://registry.npmjs.org/x/-/x-1.0.0.tgz';
const integrity = 'sha512-x';
const shipped = { version: '1.0.0' };
const needs = (range, field = 'dependencies') => ({ ...shipped, [field]: { '@s/other': range } });
const rejected = `${at('@s/other')} doesn't fit ${at('user')}`;
const nested = `${at('user')}/node_modules/@s/other`;
const downloaded = { package: { _from: 'x' } };
const skipped = { package: { _from: 'x', os: ['nowhere'] } };
const present = { package: {} };
const resolves = (to) => ({ edgesOut: new Map([['@s/other', { to }]]) });
const downloads = { [at('user')]: resolves(downloaded), [at('@s/other')]: present };
const check = (user, options) => {
  const { installed = {}, resolved: to = downloads } = options;
  const { legacyPeerDeps = false, npmVersion = '10.9.11' } = options;
  const entries = {
    [bundler]: { version: '1.0.0', resolved, bundleDependencies: ['user'] },
    [at('user')]: user,
    [at('@s/other')]: shipped,
    'node_modules/@s/other': { ...shipped, resolved },
    ...installed,
  };
  return postResolveRejectedInBundle(
    { loaded: [{ location: bundler }] },
    {
      tree: { inventory: new Map(Object.entries(to)) },
      installed: JSON.parse(JSON.stringify(entries)),
      isDownloaded: (node) => node !== skipped,
      ...{ legacyPeerDeps, npmVersion, npa, semver },
    },
  );
};
for (const [what, user, expected, options = {}] of [
  ['another major', needs('^2.0.0'), rejected],
  ['the last npm that moves packages', needs('2.x'), rejected, { npmVersion: '11.6.1' }],
  ['the first npm that keeps them', needs('2.x'), null, { npmVersion: '11.6.2' }],
  ['optional', needs('2.x', 'optionalDependencies'), rejected],
  ['peer', needs('2.x', 'peerDependencies'), rejected],
  ['peer that npm ignores', needs('2.x', 'peerDependencies'), null, { legacyPeerDeps: true }],
  ['alias', needs('npm:y@2'), rejected],
  ['tag', needs('latest'), rejected],
  ['it fits', needs('^1.0.0'), null],
  ['any version', needs(''), null],
  ['an alias fits', needs('npm:y@1'), null],
  ['npm counts it as bundled', { ...needs('2.x'), inBundle: true }, null],
  ['npm downloaded it', { ...needs('2.x'), resolved }, null],
  ['the bundle ships none', needs('2.x'), null, { installed: { [at('@s/other')]: undefined } }],
  ['npm downloaded the other', needs('2.x'), null, { installed: { [at('@s/other')]: { ...shipped, resolved } } }],
  ['npm downloaded it without a URL', { ...needs('2.x'), integrity }, null],
  ['npm downloaded the other without a URL', needs('2.x'), null, { installed: { [at('@s/other')]: { ...shipped, integrity } } }],
  ['a nested copy fits', needs('2.x'), null, { installed: { [nested]: { version: '2.0.0' } } }],
  ['the bundler is not installed', needs('2.x'), null, { installed: { [bundler]: undefined } }],
  ['npm moves the package', needs('2.x'), rejected, { resolved: { [at('@s/other')]: present } }],
  ['npm drops the other', needs('2.x'), rejected, { resolved: { [at('user')]: resolves(present) } }],
  ['npm skips the new copy', needs('2.x'), null, { resolved: { ...downloads, [at('user')]: resolves(skipped) } }],
  ['npm keeps both', needs('2.x'), null, { resolved: { ...downloads, [at('user')]: resolves(present) } }],
]) {
  assert.equal(check(user, options), expected, what);
}
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn a_bundle_behind_a_registry_mirror_is_downloaded_before_the_install_starts() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { postResolveAwaitedFirst } = require(process.argv[1]);

const registry = 'https://mirror.example/';
const at = (host, name, fields = {}) =>
  ({ name, resolved: `https://${host}/${name}/-/${name}-1.0.0.tgz`, package: {}, ...fields });
const npmjs = 'registry.npmjs.org';
const bundles = { package: { bundleDependencies: ['inner'] } };
const bundler = at(npmjs, 'bundler', { optional: true, ...bundles });
const shrunk = at(npmjs, 'shrunk', { optional: true, hasShrinkwrap: true });
const required = at(npmjs, 'required', bundles);
const plain = at(npmjs, 'plain', { optional: true });
const mirrored = at('mirror.example', 'mirrored', { optional: true, ...bundles });
const ordinary = at('mirror.example', 'ordinary');
for (const [what, downloads, options, expected] of [
  ['nothing downloads', [], { registry }, []],
  ['only the bundle is missing', [bundler, shrunk], { registry }, [bundler, shrunk]],
  ['the install follows the others', [ordinary, bundler, mirrored], { registry }, [bundler]],
  ['npm needs a package it installs', [bundler, plain], { registry }, []],
  ['npm needs a required bundler', [bundler, required], { registry }, []],
  ['npm keeps the URL', [bundler], { registry, replaceRegistryHost: 'never' }, []],
  ['no mirror', [bundler], { registry: `https://${npmjs}/` }, []],
]) {
  assert.deepEqual(postResolveAwaitedFirst(downloads, options), expected, what);
}
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn post_resolve_bundle_order_uses_installed_state_and_schedules_across_categories() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { PassThrough } = require('node:stream');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { postResolveApplyBundles, tryPostResolve } = require(process.argv[1]);
const arborist = path.dirname(require.resolve('@npmcli/arborist/package.json', { paths: [process.argv[2]] }));
const arboristLib = path.join(arborist, 'lib');
const Node = require(path.join(arboristLib, 'node.js'));
const Shrinkwrap = require(path.join(arboristLib, 'shrinkwrap.js'));

function makeSpawn(reply, captured) {
  return () => {
    const child = new EventEmitter();
    const chunks = [];
    child.stdin = new PassThrough();
    child.stdout = new PassThrough();
    child.stdin.on('data', (chunk) => chunks.push(String(chunk)));
    child.stdin.on('end', () => {
      const raw = chunks.join('');
      const sep = raw.indexOf('\0');
      captured.push(JSON.parse(raw.slice(sep + 1)));
      child.stdout.end(`${JSON.stringify(reply)}\n`);
      child.emit('close', 0, null);
    });
    child.kill = () => {};
    return child;
  };
}

async function makeProjectTree(dir) {
  const root = new Node({
    path: dir,
    pkg: { name: 'proj', version: '1.0.0', dependencies: { alpha: '1.0.0', zeta: '2.0.0', target: '1.0.0' } },
  });
  const meta = await Shrinkwrap.load({ path: dir });
  meta.filename = path.join(dir, 'package-lock.json');
  meta.save = async () => {};
  root.meta = meta;
  const alpha = new Node({
    parent: root, name: 'alpha', integrity: 'sha512-AAAA',
    pkg: { name: 'alpha', version: '1.0.0', bundleDependencies: ['inner'], dependencies: { inner: '1.0.0' } },
  });
  new Node({
    parent: alpha, name: 'inner', inBundle: true,
    pkg: { name: 'inner', version: '1.0.0', peerDependencies: { target: '1.0.0' }, peerDependenciesMeta: { target: { optional: true } } },
  });
  const zeta = new Node({
    parent: root, name: 'zeta', integrity: 'sha512-ZZZZ',
    pkg: { name: 'zeta', version: '2.0.0', bundleDependencies: ['inner'], dependencies: { inner: '1.0.0' } },
  });
  new Node({ parent: root, name: 'target', pkg: { name: 'target', version: '1.0.0' } });
  return { root, alpha, zeta };
}

(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'post-resolve-order-'));
  try {
    fs.mkdirSync(path.join(dir, 'node_modules'), { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'node_modules', '.package-lock.json'),
      JSON.stringify({
        name: 'proj', lockfileVersion: 3,
        packages: {
          'node_modules/zeta': { version: '1.0.0', integrity: 'sha512-OLD' },
        },
      }),
    );

    const runTry = async (command) => {
      process.env.npm_command = command;
      const { root } = await makeProjectTree(dir);
      const captured = [];
      const loaded = [];
      class FakeArborist {
        constructor(opts) { this.options = opts; }
        async loadActual({ root: node }) { loaded.push(node.location); }
      }
      const arb = Object.assign(new FakeArborist({ audit: false, binLinks: false, save: false }), {
        path: dir,
        actualTree: null,
        buildIdealTree: async () => root,
      });
      const reply = {
        status: 'done',
        diff: { added: ['node_modules/alpha'], changed: ['node_modules/zeta'], uncounted: [], removed: [] },
      };
      const x = {
        fs, path, npmDir: process.argv[2], npmVersion: '11.6.1', arboristLib,
        resolveDownloading: new Set(), resolveLookups: new Map(), resolveInflight: new Map(),
        resolvePrefetched: new Set(), postResolve: { args: [] }, bin: 'stub',
        spawn: makeSpawn(reply, captured),
      };
      const res = await tryPostResolve(x, { readReifySource: () => '' }, arb, { save: false });
      assert.equal(res, root);
      return { facts: captured[0], loaded };
    };

    const updated = await runTry('install');
    assert.deepEqual(updated.facts.bundleOrder, ['node_modules/alpha', 'node_modules/zeta']);
    assert.deepEqual(updated.loaded, ['node_modules/zeta']);

    const freshCi = await runTry('ci');
    assert.deepEqual(freshCi.facts.bundleOrder, ['node_modules/zeta', 'node_modules/alpha']);

    const { root, alpha, zeta } = await makeProjectTree(dir);
    const deepHost = new Node({ parent: root, name: 'holder', pkg: { name: 'holder', version: '1.0.0' } });
    const shrunk = new Node({
      parent: deepHost, name: 'shrunk', hasShrinkwrap: true,
      pkg: { name: 'shrunk', version: '1.0.0', _hasShrinkwrap: true },
    });
    shrunk.hasShrinkwrap = true;
    const skippedBundle = new Node({
      parent: deepHost, name: 'deep',
      pkg: { name: 'deep', version: '1.0.0', bundleDependencies: ['leaf'] },
    });
    const storeDir = path.join(dir, 'store-shrunk');
    fs.mkdirSync(storeDir, { recursive: true });
    const steps = [];
    class SpyArborist {
      constructor(opts) { this.options = opts; }
      async loadVirtual({ root: node }) { steps.push(`shrinkwrap:${node.location}`); }
      async loadActual({ root: node }) { steps.push(`unloaded:${node.location}`); }
    }
    const orderIndex = new Map([
      [zeta.location, 0],
      [alpha.location, 1],
      [skippedBundle.location, 2],
      [shrunk.location, 3],
    ]);
    await postResolveApplyBundles({
      fs,
      arb: { constructor: SpyArborist, options: {} },
      tree: root,
      bundlers: { loaded: [alpha], unloaded: [zeta] },
      skipped: {
        [shrunk.location]: { unpacks: true, storeEntry: storeDir },
        [skippedBundle.location]: { unpacks: false },
      },
      result: { diff: { added: [alpha.location, zeta.location], changed: [], uncounted: [], removed: [] } },
      orderIndex,
      isOnDisk: () => false,
      calcDepFlags: (node) => { steps.push(`calc:${node.location}`); },
    });
    assert.deepEqual(steps, [
      `shrinkwrap:${shrunk.location}`,
      `unloaded:${zeta.location}`,
      `calc:${alpha.location}`,
      `calc:${skippedBundle.location}`,
    ]);
    const idleTree = {
      inventory: {
        get() { return null; },
        values() { throw new Error('should not scan inventory when there is no bundle work'); },
      },
    };
    assert.deepEqual(
      await postResolveApplyBundles({
        fs,
        arb: { constructor: SpyArborist, options: {} },
        tree: idleTree,
        bundlers: { loaded: [], unloaded: [] },
        skipped: {},
        result: { diff: { added: [], changed: [], uncounted: [], removed: [] } },
        orderIndex: null,
        isOnDisk: () => false,
        calcDepFlags: () => {},
      }),
      { changed: false, skippedChanged: false, unloadedCount: 0 },
    );

    const shadowRoot = new Node({
      path: dir,
      pkg: { name: 'proj', version: '1.0.0', dependencies: { asks: '1.0.0', other: '1.0.0' }, optionalDependencies: { host: '1.0.0', deep: '1.0.0' } },
    });
    new Node({
      parent: shadowRoot, name: 'asks',
      pkg: { name: 'asks', version: '1.0.0', peerDependencies: { target: '1.0.0' }, peerDependenciesMeta: { target: { optional: true } } },
    });
    const shadowTarget = new Node({ parent: shadowRoot, name: 'target', peer: true, pkg: { name: 'target', version: '1.0.0' } });
    shadowTarget.peer = true;
    const shadowOther = new Node({ parent: shadowRoot, name: 'other', pkg: { name: 'other', version: '1.0.0' } });
    const shadowHost = new Node({
      parent: shadowRoot, name: 'host', optional: true,
      pkg: { name: 'host', version: '1.0.0', bundleDependencies: ['target'], dependencies: { target: '1.0.0', other: '1.0.0' } },
    });
    const shadowDeep = new Node({
      parent: shadowRoot, name: 'deep', optional: true,
      pkg: { name: 'deep', version: '1.0.0', bundleDependencies: ['inner'], dependencies: { host: '1.0.0' } },
    });
    const seenEdges = [];
    await postResolveApplyBundles({
      fs,
      arb: { constructor: SpyArborist, options: {} },
      tree: shadowRoot,
      bundlers: { loaded: [], unloaded: [] },
      skipped: {
        [shadowHost.location]: { unpacks: true },
        [shadowDeep.location]: { unpacks: false },
      },
      result: { diff: { added: [], changed: [], uncounted: [], removed: [] } },
      orderIndex: new Map([[shadowHost.location, 0], [shadowDeep.location, 1]]),
      isOnDisk: () => false,
      calcDepFlags: (node) => {
        seenEdges.push([node.location, [...shadowHost.edgesOut.keys()].sort()]);
        assert.equal(shadowHost.edgesOut.get('other').to, shadowOther);
        assert.equal(shadowHost.edgesOut.has('target'), false);
      },
    });
    assert.deepEqual(seenEdges, [
      [shadowHost.location, ['other']],
      [shadowDeep.location, ['other']],
    ]);
    assert.equal(shadowHost.edgesOut.get('target').to, shadowTarget);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})().catch((err) => { console.error(err); process.exitCode = 1; });
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn post_resolve_detach_keep_installed_and_linked_workspace_skip_regressions() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  loadRootOnlyActualTree,
  postResolveDetachAbsent,
  postResolveKeepInstalledBundles,
} = require(process.argv[1]);
const arboristLib = path.join(
  path.dirname(require.resolve('@npmcli/arborist/package.json', { paths: [process.argv[2]] })),
  'lib',
);
const Node = require(path.join(arboristLib, 'node.js'));

(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hook-regressions-'));
  try {
    fs.writeFileSync(
      path.join(dir, 'package.json'),
      JSON.stringify({ name: 'root', version: '1.0.0', workspaces: ['packages/*'] }),
    );
    fs.mkdirSync(path.join(dir, 'node_modules'), { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'node_modules', '.package-lock.json'),
      JSON.stringify({ name: 'root', lockfileVersion: 3, packages: {} }),
    );
    const cache = { loaded: false, Node: null, realpath: null, readPkg: null };
    const wsArb = { path: dir, installLinks: false, legacyPeerDeps: false, actualTree: null };
    assert.equal(
      await loadRootOnlyActualTree(wsArb, { fs, path, arboristLib, cache }),
      null,
      'projects with workspaces must not skip loadActual',
    );

    const root = new Node({ path: dir, pkg: { name: 'root', version: '1.0.0' } });
    const clearedAfterBundle = new Node({
      parent: root,
      name: 'cleared',
      pkg: { name: 'cleared', version: '1.0.0' },
    });
    clearedAfterBundle.dev = false;
    const kept = new Node({ parent: root, name: 'kept', pkg: { name: 'kept', version: '1.0.0' } });
    kept.dev = false;
    postResolveDetachAbsent(root, {
      skipped: new Set(),
      omitted: new Set([clearedAfterBundle]),
      options: { omit: ['dev'] },
      reifySource: '',
    });
    assert.equal(clearedAfterBundle.parent, null);
    assert.equal(kept.parent, root);

    const bundlerRoot = new Node({ path: dir, pkg: { name: 'root', version: '1.0.0' } });
    const bundler = new Node({
      parent: bundlerRoot,
      name: 'bundler',
      pkg: { name: 'bundler', version: '1.0.0', bundleDependencies: ['extra'] },
    });
    const extra = new Node({
      parent: bundler,
      name: 'extra',
      inBundle: true,
      pkg: { name: 'extra', version: '1.0.0' },
    });
    extra.extraneous = true;
    extra.dev = true;
    extra.optional = true;
    extra.devOptional = true;
    extra.peer = true;
    const changed = postResolveKeepInstalledBundles(
      { loaded: [bundler], unloaded: [] },
      {
        tree: bundlerRoot,
        installed: {
          'node_modules/bundler': { version: '1.0.0', bundleDependencies: ['extra'] },
          'node_modules/bundler/node_modules/extra': {
            version: '1.0.0',
            inBundle: true,
            extraneous: true,
          },
        },
      },
    );
    assert.equal(changed, false);
    assert.deepEqual(
      [extra.extraneous, extra.dev, extra.optional, extra.devOptional, extra.peer],
      [true, true, true, true, true],
      'extraneous bundled node retains loadActual all-true flags',
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})().catch((err) => { console.error(err); process.exitCode = 1; });
"#;

    run_with_npm_dir(SCRIPT);
}

#[test]
fn post_resolve_declines_only_half_detached_inventory_nodes() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { postResolveTreeDecline } = require(process.argv[1]);

const node = (location, name, parent, extra = {}) => ({
  location,
  name,
  parent,
  children: new Map(),
  ...extra,
});
const root = node('', 'app', null, {
  isProjectRoot: true,
  package: { name: 'app', version: '1.0.0' },
  meta: { filename: '/p/package-lock.json' },
});
const ws = node('packages/a', 'ws-a', null, { isWorkspace: true, fsParent: root });
const wsLink = node('node_modules/ws-a', 'ws-a', root, { isLink: true, target: ws });
const hoisted = node('node_modules/part', 'part', root);
const nested = node('packages/a/node_modules/part', 'part', ws);
const bundled = node('node_modules/part/node_modules/inner', 'inner', hoisted, { inBundle: true });
const skipped = node('node_modules/opt', 'opt', root, { inert: true, ideallyInert: true });
root.children.set('ws-a', wsLink);
root.children.set('part', hoisted);
root.children.set('opt', skipped);
ws.children.set('part', nested);
hoisted.children.set('inner', bundled);
root.inventory = new Map(
  [root, ws, wsLink, hoisted, nested, bundled, skipped].map((n) => [n.location, n]),
);

assert.equal(postResolveTreeDecline({}, root, { ignoreScripts: true }), null);

ws.children.delete('part');
assert.equal(
  postResolveTreeDecline({}, root, { ignoreScripts: true }),
  'detached packages/a/node_modules/part',
);
"#;

    let out = std::process::Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
