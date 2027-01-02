use npm_reflink_testing::TempDir;

use super::*;

#[test]
fn hook_build_plan_matches_the_fast_path_digest() {
    if !assert_npm_available() {
        return;
    }
    const SCRIPT: &str = r#"
const { planExtractHookBuild } = require(process.argv[1]);
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const ROOT = path.join(require('node:os').tmpdir(), 'npm-reflink-no-such-project');
const sri = (n) => 'sha512-' + Buffer.alloc(64, n).toString('base64');
// A tree of Arborist-like nodes from `{ location: spec }`.
function tree(spec, where = ROOT) {
  const root = { isRoot: true, isProjectRoot: true, path: where, location: '', children: new Map(), package: {} };
  root.root = root;
  const nodes = new Map([['', root]]);
  for (const loc of Object.keys(spec).sort((a, b) => a.length - b.length)) {
    const s = spec[loc];
    const parent = nodes.get(loc.replace(/\/?node_modules\/(@[^/]+\/)?[^/]+$/, ''));
    const name = loc.slice(loc.lastIndexOf('node_modules/') + 'node_modules/'.length);
    const deps = (names) => Object.fromEntries((names || []).map((n) => [n, '*']));
    const node = {
      name, location: loc, path: path.join(where, loc), parent, root, children: new Map(),
      integrity: s.integrity, resolved: s.resolved, inBundle: Boolean(s.inBundle),
      isLink: Boolean(s.isLink), inert: Boolean(s.inert), optional: false, dev: false,
      peer: false, devOptional: false,
      package: {
        name, dependencies: deps(s.deps), peerDependencies: deps(s.peers),
        scripts: s.scripts || {}, bundleDependencies: s.bundleDependencies, bin: s.bin,
        gypfile: s.gypfile,
      },
      get hasInstallScript() {
        const sc = this.package.scripts;
        return Boolean(sc.preinstall || sc.install || sc.postinstall);
      },
    };
    parent.children.set(name, node);
    nodes.set(loc, node);
  }
  return nodes;
}
const run = { install: 'node build.js' };
const ctx = (gate = () => true) => ({
  fs, path, crypto, config: () => ({ cli: {} }), scriptGate: () => gate, normalizeBin: null,
  toolchain: () => ({ npmVersion: '0.0.0' }),
});
// `kept`: locations an earlier install left in place, so this `rebuild` doesn't build them.
const plan = (nodes, { options = {}, trash = [], gate, kept = [] } = {}) => {
  const arb = { options };
  arb[Symbol.for('trashList')] = new Set(trash.map((loc) => path.join(ROOT, loc)));
  const building = [...nodes.values()].filter((n) => !kept.includes(n.location));
  return planExtractHookBuild(arb, building, ctx(gate)) || [];
};
const digest = (spec, loc = 'node_modules/p', opts) => {
  const found = plan(tree(spec), opts).find((c) => c.location === loc);
  return found ? found.key.subtree : null;
};
const checked = (spec, kept) => {
  const [found] = plan(tree(spec), { kept });
  const names = (list) => list.map((d) => ({ name: d.name, kept: Boolean(d.kept) }));
  return { direct: names(found.dependencies), others: names(found.keptDependencies) };
};
const base = {
  'node_modules/p': { integrity: sri(1), deps: ['d'], peers: ['missing-peer'], scripts: run },
  'node_modules/d': { integrity: sri(2), deps: ['e'] },
  'node_modules/e': { integrity: sri(3) },
};
const [candidate] = plan(tree(base));
const linking = (link, kept) => {
  const where = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'linking-'));
  for (const file of ['p/p.js', 'p/run.js', '.bin/x']) {
    fs.mkdirSync(path.dirname(path.join(where, 'node_modules', file)), { recursive: true });
    fs.writeFileSync(path.join(where, 'node_modules', file), '');
  }
  if (link) {
    fs.symlinkSync(link, path.join(where, 'node_modules/.bin/run'));
  }
  const [found] = plan(
    tree({
      'node_modules/p': { ...base['node_modules/p'], deps: ['d', 'q'], bin: { p: 'p.js', run: 'run.js' } },
      'node_modules/d': { integrity: sri(2), bin: { run: 'cli.js' } },
      'node_modules/q': { integrity: sri(4), bin: { run: 'q.js', q: 'q.js' } },
    }, where),
    { kept },
  );
  return { bins: found.bins.map((file) => path.basename(file)), unlinked: found.key.unlinkedBins };
};
const gypDecision = (gypPackage, loaded, installed) => {
  const where = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'gyp-'));
  const scripts = { postinstall: 'x' };
  const dir = path.join(where, 'node_modules', gypPackage);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'binding.gyp'), '{}');
  fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify({ gypfile: installed, scripts }));
  const spec = {
    'node_modules/p': { integrity: sri(1), deps: ['d'], scripts },
    'node_modules/d': { integrity: sri(2), scripts },
  };
  spec[`node_modules/${gypPackage}`].gypfile = loaded;
  const found = plan(tree(spec, where)).find((c) => c.location === 'node_modules/p');
  return { subtree: found.key.subtree, events: found.events };
};
const out = {
  base: digest(base),
  gypForced: gypDecision('p', undefined, false),
  gypDependencySuppressed: gypDecision('d', false, undefined),
  gypAgreed: ['p', 'd'].flatMap((name) => [
    gypDecision(name, undefined, undefined).subtree,
    gypDecision(name, false, false).subtree,
  ]),
  key: candidate && candidate.key,
  events: candidate && candidate.events,
  candidates: plan(tree(base)).map((c) => c.location),
  nested: digest({
    'node_modules/x': { integrity: sri(9) },
    'node_modules/x/node_modules/p': base['node_modules/p'],
    'node_modules/x/node_modules/d': base['node_modules/d'],
    'node_modules/e': base['node_modules/e'],
  }, 'node_modules/x/node_modules/p'),
  inertPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5), inert: true } }),
  installedPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5) } }),
  depRuns: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } }),
  depDenied: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { gate: (node) => node.location !== 'node_modules/d' },
  ),
  keptPlainDep: digest(base, 'node_modules/p', { kept: ['node_modules/d', 'node_modules/e'] }),
  keptBuiltDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'] },
  ),
  keptDeniedDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'], gate: (node) => node.location !== 'node_modules/d' },
  ),
  linkDep: digest({ ...base, 'node_modules/d': { isLink: true } }),
  gitDep: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], resolved: 'git+ssh://git@example.com/o/r.git#0123456789012345678901234567890123456789' } }),
  noIntegrity: digest({ ...base, 'node_modules/e': {} }),
  trashed: digest(base, 'node_modules/p', { trash: ['node_modules/p'] }),
  denied: digest(base, 'node_modules/p', { gate: () => false }),
  ignoreScripts: digest(base, 'node_modules/p', { options: { ignoreScripts: true } }),
  missingBin: digest({ ...base, 'node_modules/p': { ...base['node_modules/p'], bin: { p: 'cli.js' } } }),
  commandOfSibling: linking(),
  commandOfNewPackage: linking('../d/cli.js', ['node_modules/d', 'node_modules/q']),
  commandKept: linking('../q/q.js', ['node_modules/q']),
  commandLinkedBefore: linking('../p/run.js', ['node_modules/d', 'node_modules/q']),
  noScripts: plan(tree({ 'node_modules/e': { integrity: sri(3) } })).length,
  bundled: plan(tree({
    'node_modules/p': { integrity: sri(1), deps: ['b'], scripts: run },
    'node_modules/b': { integrity: sri(7), deps: ['c'], bundleDependencies: ['c'], scripts: run },
    'node_modules/b/node_modules/c': { inBundle: true, scripts: run },
  })).map((c) => c.location),
  keptDependencies: checked(base, ['node_modules/d', 'node_modules/e']),
  keptTransitive: checked(base, ['node_modules/e']),
  freshDependencies: checked(base, []),
};
process.stdout.write(JSON.stringify(out));
"#;
    let hook = hook_bundle_path();
    let tmp = TempDir::new().unwrap();
    let out = std::process::Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env("TMPDIR", tmp.path())
        .env_remove("NODE_OPTIONS")
        .env_remove("NPM_REFLINK_DEBUG")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        r["commandOfSibling"],
        json!({ "bins": ["p.js"], "unlinked": [":run.js"] }),
        "npm gives `run` to `d`, which sorts first"
    );
    assert_eq!(
        r["commandOfNewPackage"],
        json!({ "bins": ["p.js", "run.js"], "unlinked": ["q:q.js"] }),
        "npm takes `run` from `d`, which it keeps, but `d`'s file stays executable"
    );
    assert_eq!(
        r["commandKept"],
        json!({ "bins": ["p.js"], "unlinked": [":run.js"] }),
        "npm takes `run` from `q` and gives it to `d`"
    );
    assert_eq!(
        r["commandLinkedBefore"],
        json!({ "bins": ["p.js"], "unlinked": [":run.js", "d:cli.js", "q:q.js"] }),
        "npm changes no file behind a link that is right already"
    );
    let base = "bd45670e45bf859d877a1899c1bc509098daaeaf2d1382adddc0ce81bf834004";
    assert_eq!(r["base"], base, "{r}");
    assert_eq!(
        r["gypForced"],
        json!({
            "subtree": "66e2c0416fb2cffb8dc6168685bb9c2b404dde90aa3e470139a18745cdc44d52",
            "events": ["install", "postinstall"],
        }),
        "npm builds although the installed manifest denies it"
    );
    assert_eq!(
        r["gypDependencySuppressed"]["subtree"],
        "c93305f71bf05d361a055474efaca7dba39309363a4ca4af011cd943636e9c97",
        "npm skips a dependency's build that the installed manifest allows"
    );
    let agreed = r["gypAgreed"].as_array().unwrap();
    assert!(agreed.iter().all(|key| *key == agreed[0]), "{r}");
    assert_ne!(agreed[0], r["gypForced"]["subtree"]);
    assert_eq!(r["candidates"], json!(["node_modules/p"]));
    assert_eq!(r["events"], json!(["install"]));
    let sri1 = format!("sha512-{}", "AQEB".repeat(21) + "AQ==");
    assert_eq!(r["key"]["integrity"], sri1.as_str());
    assert_eq!(r["key"]["lockfileIntegrity"], sri1.as_str());
    assert_eq!(r["key"]["npmVersion"], "0.0.0");
    assert_eq!(r["key"]["config"], json!({ "cli": {} }));
    assert_eq!(r["nested"], base);
    assert_eq!(r["inertPeer"], base);
    assert_eq!(r["depDenied"], base, "a dependency whose scripts npm skips");
    assert_eq!(
        r["keptPlainDep"], base,
        "a kept dependency without install scripts"
    );
    for name in ["installedPeer", "depRuns"] {
        assert!(r[name].is_string() && r[name] != base, "{name}: {r}");
    }
    for name in [
        "keptBuiltDep",
        "keptDeniedDep",
        "linkDep",
        "gitDep",
        "noIntegrity",
        "trashed",
        "denied",
        "ignoreScripts",
        "missingBin",
    ] {
        assert!(r[name].is_null(), "{name}: {r}");
    }
    assert_eq!(r["noScripts"], 0);
    assert_eq!(
        r["bundled"],
        json!(["node_modules/p"]),
        "a bundler and its bundled children are never candidates"
    );
    let e = json!([{ "name": "node_modules/e", "kept": true }]);
    for (case, direct_is_kept, others) in [
        ("keptDependencies", true, &e),
        ("keptTransitive", false, &e),
        ("freshDependencies", false, &json!([])),
    ] {
        assert_eq!(
            r[case],
            json!({ "direct": [{ "name": "d", "kept": direct_is_kept }], "others": others }),
            "{case}"
        );
    }
}
