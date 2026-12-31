use super::*;

const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { attachPrefetchTarballs, attachPrefetchWalk, createStoreProbe, installPacoteExtract } = require(process.argv[1]);

const sri = (name) => `sha512-${crypto.createHash('sha512').update(name).digest('base64')}`;
const hexOf = (name) => crypto.createHash('sha512').update(name).digest('hex');
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'prefetch-skips-'));
const write = (file, value) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, typeof value === 'string' ? value : JSON.stringify(value));
};
const storeEntry = (store, dir, name) => {
  const hex = hexOf(name);
  const at = path.join(store, 'v2', dir, hex.slice(0, 2), hex.slice(2));
  fs.mkdirSync(at, { recursive: true });
  return at;
};
const locked = (name, version = '1.0.0', integrity = sri(`${name}@${version}`)) => ({
  version,
  resolved: `https://registry.example/${name}/-/${name}-${version}.tgz`,
  integrity,
});
const lockPackages = {
  '': { dependencies: { a: '^1.0.0', b: '^1.0.0', c: '^1.0.0' } },
  'node_modules/a': locked('a'),
  'node_modules/b': locked('b'),
  'node_modules/c': locked('c'),
};
const linkedHidden = {
  'node_modules/a': { resolved: 'node_modules/.store/a@1.0.0-k/node_modules/a', link: true },
  'node_modules/.store/a@1.0.0-k/node_modules/a': locked('a'),
  'node_modules/.store/b@1.0.0-k/node_modules/b': locked('b', '1.0.0', sri('b@0.9.0')),
  'node_modules/.store/a@1.0.0-k/node_modules/c': {
    resolved: 'node_modules/.store/c@1.0.0-k/node_modules/c',
    link: true,
  },
};
const hoistedHidden = { 'node_modules/a': locked('a') };

const emptyStore = path.join(scratch, 'empty-store');
const store = path.join(scratch, 'store');
storeEntry(store, 'packages', 'c@1.0.0');

const queued = async (label, { strategy, hidden, storeRoot, hiddenOnly }) => {
  const root = path.join(scratch, label);
  write(path.join(root, 'package-lock.json'), { lockfileVersion: 3, packages: lockPackages });
  if (hidden) {
    write(path.join(root, 'node_modules', '.package-lock.json'), { packages: hidden });
  }
  process.env.NPM_REFLINK_DIR = storeRoot;
  const p = {
    tarballs: true,
    omit: new Set(),
    deps: { npa: { resolve: () => ({ registry: true }) }, pickRegistry: () => 'https://registry.example/' },
    opts: strategy ? { installStrategy: strategy } : {},
    tally: { queued: 0, stored: 0 },
    local: { versions: 0 },
    registrySpec: (name) => ({ name }),
    packumentFor: ({ name }) => {
      const { version, resolved, integrity } = locked(name);
      return { name, version, dist: { tarball: resolved, integrity } };
    },
    pick: (manifest) => manifest,
    ci: false,
    fs,
    path,
    root,
    idleTarballs: 0,
    ctx: { inflight: new Map(), ensureClient: () => assert.fail(`${label}: worker contacted`) },
  };
  attachPrefetchWalk(p);
  attachPrefetchTarballs(p);
  if (hiddenOnly) {
    p.locked = hidden;
    await p.queueLockedTarballs({ packages: hidden, hidden: true });
    await p.resolveEdge('shared', '*', 15, null);
    const transitive = p.queue.map((job) => job.name);
    await p.resolveEdge('shared', '*', 15, '');
    return { transitive, direct: p.queue.map((job) => job.name) };
  }
  await p.queueLockedTarballs({ packages: lockPackages, hidden: false });
  return { queued: p.queue.map((job) => job.name).sort(), stored: p.tally.stored };
};

const countingFs = () => {
  const seen = [];
  return {
    seen,
    fs: { lstatSync: (at, opts) => (seen.push(at), fs.lstatSync(at, opts)) },
  };
};

(async () => {
  const lockedCases = [
    ['linked-tree', { strategy: 'linked', hidden: linkedHidden, storeRoot: emptyStore }, ['b', 'c'], 0],
    ['linked-tree-stored', { strategy: 'linked', hidden: linkedHidden, storeRoot: store }, ['b'], 1],
    ['hoisted-over-linked', { strategy: 'hoisted', hidden: linkedHidden, storeRoot: emptyStore }, ['a', 'b', 'c'], 0],
    ['linked-tree-hoisted-keys', { strategy: 'linked', hidden: hoistedHidden, storeRoot: emptyStore }, ['b', 'c'], 0],
    ['hoisted-tree', { hidden: hoistedHidden, storeRoot: emptyStore }, ['b', 'c'], 0],
  ];
  for (const [label, input, names, stored] of lockedCases) {
    assert.deepEqual(await queued(label, input), { queued: names, stored }, label);
  }

  const bundle = { ...locked('a'), bundleDependencies: ['b'] };
  const bundled = { 'node_modules/a': bundle };
  const storedBundle = { 'node_modules/.store/a@1-k/node_modules/a': bundle };
  for (const [strategy, hidden, transitive] of [
    ['linked', bundled, []],
    ['linked', storedBundle, ['shared']],
    ['linked', hoistedHidden, ['shared']],
    ['hoisted', bundled, ['shared']],
  ]) {
    const result = await queued('hidden-only', { strategy, hidden, hiddenOnly: true, storeRoot: emptyStore });
    assert.deepEqual(result, { transitive, direct: ['shared'] }, strategy);
  }

  for (const platform of [path.posix, path.win32]) {
    const root = platform.resolve('project');
    const link = platform.join('node_modules', '@scope', 'parent');
    const children = new Map([[link, { isStoreLink: true }]]);
    const pacote = {};
    installPacoteExtract({
      path: platform, pacote, stats: { bypass: 0 },
      activeArborist: { idealTree: { path: root, children } },
      originalExtract: (spec, dest) => dest,
      extractPrepared: () => null,
      getFetcher: () => { throw new Error('hook selected'); },
    });
    const extract = (dest, installStrategy = 'linked') =>
      pacote.extract('child', dest, { installStrategy, integrity: sri('child') });
    const child = platform.join(root, link, 'node_modules', 'child');
    assert.equal(extract(child), child);
    assert.throws(() => extract(child, 'hoisted'), /hook selected/);
    for (const loc of [link, link + '-other', 'node_modules/.store/key']) {
      const dest = loc === link ? platform.join(root, loc) : platform.join(root, loc, 'node_modules/child');
      assert.throws(() => extract(dest), /hook selected/);
    }
    let settled = false;
    let release;
    const gate = new Promise((resolve) => { release = resolve; });
    const events = [];
    const gatedPacote = {};
    installPacoteExtract({
      path: platform,
      pacote: gatedPacote,
      stats: { bypass: 0 },
      activeArborist: { idealTree: { path: root, children } },
      pendingStoreLinks: new Map([[platform.join(root, link), gate.then(() => { settled = true; })]]),
      originalExtract: (spec, dest) => {
        events.push(['extract', settled, dest]);
        return dest;
      },
      extractPrepared: () => null,
      getFetcher: () => { throw new Error('hook selected'); },
    });
    const pendingCall = gatedPacote.extract('child', child, { installStrategy: 'linked', integrity: sri('child') });
    assert.deepEqual(events, []);
    release();
    assert.equal(await pendingCall, child);
    assert.deepEqual(events, [['extract', true, child]]);
    children.clear();
    assert.throws(() => extract(child), /hook selected/);
  }

  const probeAt = (root, label, expect) => {
    const counted = countingFs();
    const holds = createStoreProbe(counted.fs, path, root);
    const opened = counted.seen.length;
    for (const [name, want] of expect) {
      assert.equal(holds(sri(name)), want, `${label}: ${name}`);
    }
    return counted.seen.length - opened;
  };
  assert.equal(probeAt(path.join(scratch, 'missing'), 'no-store', [['c@1.0.0', false]]), 0, 'no-store probes');
  assert.equal(probeAt(emptyStore, 'empty-store', [['c@1.0.0', false]]), 0, 'empty-store probes');

  const kinds = path.join(scratch, 'kinds');
  storeEntry(kinds, 'writable-packages', 'w@1');
  storeEntry(kinds, 'packages', 'r@1');
  storeEntry(kinds, 'entries', 'legacy@1');
  const fileHex = hexOf('file@1');
  write(path.join(kinds, 'v2', 'packages', fileHex.slice(0, 2), fileHex.slice(2)), '');
  const linkHex = hexOf('link@1');
  fs.mkdirSync(path.join(kinds, 'v2', 'packages', linkHex.slice(0, 2)), { recursive: true });
  fs.symlinkSync(storeEntry(kinds, 'other', 'link@1'), path.join(kinds, 'v2', 'packages', linkHex.slice(0, 2), linkHex.slice(2)));
  const shardHex = hexOf('shard-link@1');
  const elsewhere = path.join(scratch, 'elsewhere', shardHex.slice(0, 2));
  fs.mkdirSync(path.join(elsewhere, shardHex.slice(2)), { recursive: true });
  fs.symlinkSync(elsewhere, path.join(kinds, 'v2', 'writable-packages', shardHex.slice(0, 2)));
  probeAt(kinds, 'entry-kinds', [
    ['w@1', true],
    ['r@1', true],
    ['legacy@1', false],
    ['file@1', false],
    ['link@1', false],
    ['shard-link@1', false],
  ]);

  const misses = Array.from({ length: 63 }, (_, i) => [`gone-${i}@1`, false]);
  probeAt(kinds, 'early-misses-keep-probing', [...misses, ['r@1', true], ...misses, ['w@1', true]]);
  const cutoff = countingFs();
  const holds = createStoreProbe(cutoff.fs, path, kinds);
  for (let i = 0; i < 64; i += 1) {
    holds(sri(`gone-${i}@1`));
  }
  const before = cutoff.seen.length;
  assert.equal(holds(sri('r@1')), false, 'miss-streak cutoff');
  assert.equal(cutoff.seen.length, before, 'miss-streak cutoff probes');

  fs.rmSync(scratch, { recursive: true, force: true });
})().catch((err) => {
  fs.rmSync(scratch, { recursive: true, force: true });
  console.error(err);
  process.exit(1);
});
"#;

#[test]
fn resolution_prefetch_skips_installed_and_stored_tarballs() {
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "resolution prefetch skip test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}
