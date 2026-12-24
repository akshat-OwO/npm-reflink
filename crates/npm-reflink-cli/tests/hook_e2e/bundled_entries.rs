use super::*;

#[test]
fn reading_a_bundle_reports_a_change_only_when_npm_writes_one() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const path = require('node:path');
const { postResolveReadBundles } = require(process.argv[1]);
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
const outside = { children: new Map(), edgesOut: new Map() };
const read = (before, { installed = {}, placed = [], isOnDisk = true, bundleFlags, calcDepFlags }) => {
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
    children: new Map([['inner', inner]]),
    edgesOut: new Map(),
  };
  const written = () => JSON.stringify(Shrinkwrap.metaFromNode(inner, '/p'));
  const was = written();
  const reported = postResolveReadBundles({
    bundlers: [bundler],
    nodes: [bundler, inner, outside],
    result: { diff: { added: placed, changed: [] }, bundleFlags },
    installed,
    isOnDisk: () => isOnDisk,
    calcDepFlags,
  });
  return { reported, differs: written() !== was, inner };
};

let kept = 0;
for (const before of states) {
  for (const after of states) {
    const what = `${JSON.stringify(before)} -> ${JSON.stringify(after)}`;
    const installed = { [LOCATION]: after };
    const unchanged = read(before, { installed });
    assert.equal(unchanged.reported, unchanged.differs, `installed ${what}`);
    kept += unchanged.reported ? 0 : 1;
    const { resolved, integrity, ...flags } = after;
    const computed = read(before, { installed, bundleFlags: { [LOCATION]: flags } });
    assert.equal(computed.reported, computed.differs, `computed ${what}`);
    const placed = read(before, {
      placed: ['node_modules/bundler'],
      calcDepFlags: (bundler) => Object.assign(bundler.children.get('inner'), flags),
    });
    assert.equal(placed.reported, placed.differs, `placed ${what}`);
  }
}
assert.ok(kept > states.length, 'states that differ only in what npm leaves out');

const skipped = { dev: true, optional: true };
const { reported, inner } = read(skipped, { installed: { [LOCATION]: skipped } });
assert.deepEqual([reported, inner.devOptional], [false, true]);

const marksPeer = read({}, {
  placed: ['node_modules/bundler'],
  isOnDisk: false,
  calcDepFlags: () => { outside.peer = true; },
});
assert.equal(marksPeer.reported, true, 'npm marks a package that only the bundle needs as a peer');

const [bundler, { resolved }] = ['node_modules/bundler', tarball];
const locked = { ...tarball, optional: true, devOptional: true };
for (const [what, options, expected] of [
  ['skipped for this platform', { placed: [bundler], isOnDisk: false }, [false, resolved, true]],
  ['downloaded on its own', { placed: [bundler, LOCATION] }, [false, resolved, true]],
  ['in the tarball', { placed: [bundler] }, [true, null, false]],
]) {
  const calcDepFlags = () => {};
  const { reported, inner } = read(locked, { ...options, calcDepFlags });
  const kept = [inner.resolved, !inner.extraneous];
  assert.deepEqual([reported, ...kept], expected, what);
  assert.equal(inner.integrity, inner.resolved && tarball.integrity, what);
}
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

fn run_with_npm_dir(script: &str) {
    if !assert_npm_available() {
        return;
    }
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        assert!(
            !require_npm_parity(),
            "could not resolve the active npm directory"
        );
        return;
    };
    let out = Command::new("node")
        .args(["-e", script])
        .arg(hook_bundle_path())
        .arg(&npm_dir)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "bundled entries test failed: {}",
        stderr_str(&out),
    );
}
