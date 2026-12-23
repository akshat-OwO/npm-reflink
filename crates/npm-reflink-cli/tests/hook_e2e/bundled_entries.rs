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
        .args(["-e", SCRIPT])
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
