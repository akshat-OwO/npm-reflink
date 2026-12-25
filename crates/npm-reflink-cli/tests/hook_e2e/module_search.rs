use super::*;

const COMPARE_WITH_NODE: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');
const [, bundle, npmDir] = process.argv;
const nodes = Module._findPath;

const turnOn = (root) => {
  Module._findPath = nodes;
  delete require.cache[bundle];
  require(bundle).findNpmModulesFaster(root);
  return Module._findPath;
};
const filesOf = (dir) =>
  fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name);
    return entry.isDirectory() ? filesOf(file) : /\.[cm]?js$/.test(entry.name) ? [file] : [];
  });
const answer = (search, request, file) => {
  Module._findPath = search;
  Module._pathCache = Object.create(null);
  const parent = { id: file, filename: file, paths: Module._nodeModulePaths(path.dirname(file)) };
  try {
    return Module._resolveFilename(request, parent);
  } catch (err) {
    return err.code;
  }
};
const compare = (root, requestsOf) => {
  const ours = turnOn(root);
  assert.notEqual(ours, nodes, `the search is off in ${root}`);
  const direct = { asked: 0, found: 0 };
  const seen = new Set();
  for (const file of filesOf(root)) {
    for (const request of requestsOf(file)) {
      const key = `${path.dirname(file)}\0${request}`;
      if (Module.isBuiltin(request) || seen.has(key)) continue;
      seen.add(key);
      const expected = answer(nodes, request, file);
      assert.equal(answer(ours, request, file), expected, `${request} in ${file}`);
      if (path.isAbsolute(expected)) direct.found += 1;
      direct.asked += 1;
    }
  }
  return direct;
};

const REQUIRE = /\brequire(?:\.resolve)?\(\s*(['"])([^'"\n]+)\1/g;
const inNpm = compare(fs.realpathSync(npmDir), (file) =>
  [...fs.readFileSync(file, 'utf8').matchAll(REQUIRE)].map((match) => match[2]),
);
assert.ok(inNpm.found > 1000, `only ${inNpm.found} of ${inNpm.asked} modules of npm found`);

const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'module-search-')));
const root = path.join(work, 'node_modules/npm');
const write = (name, text = '') => {
  fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
  fs.writeFileSync(path.join(root, name), text);
};
write('lib/a.js');
write('lib/both.js');
write('lib/both/index.js');
write('lib/folder/index.js');
write('lib/data.json', '{}');
write('lib/twice.js');
write('lib/twice.json', '{}');
write('lib/shadow.js/index.js');
write('lib/shadow.json', '{}');
write('node_modules/single.js');
write('node_modules/plain/index.js');
write('node_modules/main/package.json', '{"main":"lib/x"}');
write('node_modules/main/lib/x.js');
write('node_modules/exp/package.json', '{"exports":{".":"./o.js","./sub":"./s.js"}}');
write('node_modules/exp/o.js');
write('node_modules/exp/s.js');
write('node_modules/exp/node_modules/plain/index.js');
write('node_modules/@scope/pkg/index.js');
write('node_modules/@scope/pkg/node_modules/@scope/other/index.js');
write('node_modules/@scope/other/index.js');
write('node_modules/near/index.js');
write('node_modules/exp/node_modules/near.js');
write('node_modules/@link/pkg/index.js');
write('node_modules/empty/readme.md');
write('node_modules/plain/node_modules/empty/readme.md');
write('../empty/index.js');
write('../outside/index.js');
fs.symlinkSync('plain', path.join(root, 'node_modules/linked'));
fs.symlinkSync('../../@scope', path.join(root, 'node_modules/exp/node_modules/@link'));
fs.symlinkSync('a.js', path.join(root, 'lib/link.js'));
const names = [
  'single', 'single.js', 'plain', 'plain/', 'plain/index', 'plain/index.js', 'main', 'main/lib',
  'main/lib/x', 'exp', 'exp/sub', 'exp/o.js', '@scope/pkg', '@scope/other', '@scope/none', '@none/x',
  '@link/pkg', 'near', '@scope', 'empty', 'outside', 'linked', 'linked/index', 'missing',
];
const files = ['a', 'a.js', 'both', 'both/', 'folder', 'folder/index', 'data', 'twice', 'shadow', 'link'];
const odd = files.flatMap((name) => [`./${name}`, `../lib/${name}`, `.././lib/${name}`, `./x/../${name}`]);
const outside = ['.', '..', './', '../', '../..', '../../outside', '../../../outside'];
compare(root, () => [...names, ...odd, ...outside]);

const patched = function (...args) {
  return nodes.apply(this, args);
};
Module._findPath = patched;
delete require.cache[bundle];
require(bundle).findNpmModulesFaster(root);
assert.equal(Module._findPath, patched, 'another tool changed the search');
process.argv.push('install', '-g', 'npm');
assert.equal(turnOn(root), nodes, 'npm may replace its own files');
fs.rmSync(work, { recursive: true });
"#;

#[test]
fn modules_of_npm_are_found_where_node_finds_them() {
    run_with_npm_dir(COMPARE_WITH_NODE);
}

#[test]
fn install_scripts_and_what_they_start_keep_nodes_module_loader() {
    if !assert_npm_available() {
        return;
    }
    const SAVE_LOADER: &str = "node -e \"require('fs').writeFileSync('loader.txt', String([require('module')._findPath, require('module')._load]))\"";
    let scratch = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let project = scratch.path().join("project");
    let cache = scratch.path().join("cache");
    let scripts = serde_json::json!({ "postinstall": SAVE_LOADER });
    let _registry = create_warm_fixture(&project, &cache, scripts);
    let out = hooked_npm_cmd(
        &project,
        scratch.path(),
        &cache,
        &scratch.path().join("store"),
        &hook_path,
        true,
    )
    .args(["ci", "--install-strategy=nested"])
    .output()
    .unwrap();
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "{stderr}");
    let found = stderr
        .lines()
        .find_map(|line| {
            line.split_once("npm's modules: found ")?
                .1
                .split(' ')
                .next()
        })
        .and_then(|found| found.parse::<u32>().ok());
    assert!(found > Some(100), "npm runs without the search: {stderr}");

    let nodes = Command::new("node")
        .args([
            "-p",
            "String([require('module')._findPath, require('module')._load])",
        ])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert_eq!(
        fs::read_to_string(project.join("loader.txt")).unwrap(),
        String::from_utf8_lossy(&nodes.stdout).trim_end(),
        "the script's module loader isn't Node's own"
    );
}
