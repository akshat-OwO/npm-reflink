use super::*;

const LOAD_WHEN_USED: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');
const [, bundle, npmDirAsFound] = process.argv;
const nodes = Module._load;

const turnOn = (root) => {
  Module._load = nodes;
  Module._pathCache = Object.create(null);
  for (const file of Object.keys(require.cache)) delete require.cache[file];
  require(bundle).loadSignaturesWhenUsed(root);
  return Module._load !== nodes;
};
const isLoaded = (root) =>
  Object.keys(require.cache).some((file) => file.startsWith(`${root}/node_modules/sigstore/`));
const asNode = (file) => {
  const ours = Module._load;
  Module._load = nodes;
  try {
    return require.cache[file].require('sigstore');
  } finally {
    Module._load = ours;
  }
};
const failure = async (work) => {
  try {
    await work();
  } catch (err) {
    return `${err.name} ${err.code} ${err.message}`;
  }
  return null;
};

const realNpm = async () => {
  const root = fs.realpathSync(npmDirAsFound);
  const registry = path.join(root, 'node_modules/pacote/lib/registry.js');
  assert.ok(turnOn(root), 'npm loads its signature checks at once');
  require(registry);
  assert.ok(!isLoaded(root), "pacote loads npm's signature checks at once");
  const waiting = Module._load('sigstore', require.cache[registry], false);
  assert.ok(!isLoaded(root));
  const ours = await failure(() => waiting.verify({}, {}));
  assert.ok(isLoaded(root));
  const real = asNode(registry);
  assert.equal(ours, await failure(() => real.verify({}, {})));
  assert.notEqual(ours, null);
  assert.deepEqual(Object.keys(waiting), Object.keys(real));
  assert.equal(waiting.verify, real.verify);
  assert.ok('verify' in waiting && !('missing' in waiting));
};

const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'signatures-')));
const root = path.join(work, 'node_modules/npm');
const registry = path.join(root, 'node_modules/pacote/lib/registry.js');
const write = (file, text) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
};
const signatures = (text) => write(path.join(root, 'node_modules/sigstore/index.js'), text);
const CHECKS = `const sigstore = require('sigstore')
exports.check = async (bundle, options) => {
  await sigstore.verify(bundle, options)
}
`;

const madeUpNpm = async () => {
  write(registry, CHECKS);
  signatures('exports.verify = async (...args) => { throw new Error(args.join()) }');
  assert.ok(turnOn(root));
  const { check } = require(registry);
  assert.ok(!isLoaded(root));
  assert.equal(await failure(() => check('bundle', 'options')), 'Error undefined bundle,options');
  assert.ok(isLoaded(root));

  signatures("throw Object.assign(new Error('broken'), { code: 'EBROKEN' })");
  turnOn(root);
  const broken = require(registry).check;
  const expected = await failure(() => asNode(registry));
  assert.equal(expected, 'Error EBROKEN broken');
  assert.equal(await failure(broken), expected);
  assert.equal(await failure(broken), expected);

  const loadsAtOnce = (file, why) => {
    turnOn(root);
    require(file);
    assert.ok(isLoaded(root), why);
  };
  signatures('exports.verify = async () => {}');
  const other = path.join(root, 'node_modules/libnpmpublish/lib/registry.js');
  write(other, CHECKS);
  loadsAtOnce(other, 'only pacote waits');
  for (const [why, source] of [
    ['a second use', `${CHECKS}exports.sign = sigstore.sign\n`],
    ['another check', CHECKS.replace('verify(bundle, options)', 'verify(bundle)')],
    ['another name', CHECKS.replaceAll('sigstore.', 'signatures.').replace('const sigstore', 'const signatures')],
  ]) {
    write(registry, source);
    loadsAtOnce(registry, why);
  }
  write(registry, CHECKS);
  turnOn(root);
  require(other);
  require(registry);
  const real = asNode(other);
  assert.equal(Module._load('sigstore', require.cache[registry], false), real, 'loaded before');

  const outside = path.join(work, 'node_modules/pacote/lib/registry.js');
  write(outside, CHECKS);
  write(path.join(work, 'node_modules/sigstore/index.js'), 'globalThis.projectLoaded = true');
  turnOn(root);
  require(outside);
  assert.ok(globalThis.projectLoaded, "a project's own pacote waits");

  fs.rmSync(path.join(root, 'node_modules/sigstore'), { recursive: true });
  fs.rmSync(path.join(work, 'node_modules/sigstore'), { recursive: true });
  turnOn(root);
  assert.match(await failure(() => require(registry)), /MODULE_NOT_FOUND/);
};

const staysOff = () => {
  Module._load = nodes;
  delete require.cache[bundle];
  const hook = require(bundle);
  const patched = function (...args) {
    return nodes.apply(this, args);
  };
  Module._load = patched;
  hook.loadSignaturesWhenUsed(root);
  assert.equal(Module._load, patched, 'another tool changed how modules load');
  process.argv.push('install', '-g', 'npm');
  assert.ok(!turnOn(root), 'npm may replace its own files');
};

realNpm()
  .then(madeUpNpm)
  .then(staysOff)
  .finally(() => fs.rmSync(work, { recursive: true }))
  .catch((err) => {
    console.error(err);
    process.exit(1);
  });
"#;

#[test]
fn npm_loads_its_signature_checks_when_it_uses_them() {
    run_with_npm_dir(LOAD_WHEN_USED);
}

#[test]
fn installing_a_new_package_leaves_npms_signature_checks_out() {
    if !assert_npm_available() {
        return;
    }
    const LIST_MODULES: &str = "process.on('exit', () => { const all = Object.keys(require.cache).join('\\n'); if (all.includes('pacote/lib/registry.js')) require('fs').writeFileSync(process.env.MODULES, all); });";
    let scratch = TempDir::new().unwrap();
    let project = scratch.path().join("project");
    let modules = scratch.path().join("modules.txt");
    let list_modules = scratch.path().join("list-modules.cjs");
    let hook_path = write_isolated_hook(scratch.path());
    fs::create_dir_all(&project).unwrap();
    fs::write(&list_modules, LIST_MODULES).unwrap();
    write_json_file(
        &project.join("package.json"),
        &serde_json::json!({ "name": "project", "version": "1.0.0" }),
    );
    let (tarball, _) = build_tgz(&[(
        "package.json",
        br#"{"name":"added","version":"1.0.0"}"#,
        0o644,
    )]);
    fs::write(scratch.path().join("added.tgz"), tarball).unwrap();
    let out = hooked_npm_cmd(
        &project,
        scratch.path(),
        &scratch.path().join("cache"),
        &scratch.path().join("store"),
        &hook_path,
        true,
    )
    .env(
        "NODE_OPTIONS",
        format!(
            "{} --require \"{}\"",
            node_options_for_hook(&hook_path),
            list_modules.display()
        ),
    )
    .env("MODULES", &modules)
    .args(["install", "../added.tgz", "--no-audit"])
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    assert!(project.join("node_modules/added/package.json").is_file());
    let modules = fs::read_to_string(modules).unwrap();
    assert!(!modules.contains("node_modules/sigstore/"), "{modules}");
}
