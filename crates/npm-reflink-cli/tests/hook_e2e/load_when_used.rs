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
  require(bundle).loadRareModulesWhenUsed(root);
  return Module._load !== nodes;
};
const isLoaded = (root, folder = 'sigstore/') =>
  Object.keys(require.cache).some((file) => file.startsWith(`${root}/node_modules/${folder}`));
const asNode = (file, request = 'sigstore') => {
  const ours = Module._load;
  Module._load = nodes;
  try {
    return require.cache[file].require(request);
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

const QUERY_CODE = '@npmcli/arborist/lib/query-selector-all.js';

const realQueries = async () => {
  const root = fs.realpathSync(npmDirAsFound);
  const tree = path.join(work, 'queried');
  const manifest = (dir, value) =>
    write(path.join(tree, dir, 'package.json'), JSON.stringify({ version: '1.0.0', ...value }));
  manifest('', { name: 'root', dependencies: { a: '1' }, devDependencies: { b: '1' } });
  manifest('node_modules/a', { name: 'a', dependencies: { b: '1' } });
  manifest('node_modules/b', { name: 'b', license: 'MIT' });
  const answers = [];
  for (const ours of [true, false]) {
    assert.ok(turnOn(root));
    if (!ours) Module._load = nodes;
    const Arborist = require(path.join(root, 'node_modules/@npmcli/arborist'));
    assert.equal(isLoaded(root, QUERY_CODE), !ours, "npm's query code");
    const actual = await new Arborist({ path: tree }).loadActual();
    const answer = [];
    for (const query of ['*', ':root > *', '#a > #b', '.dev', '[license=MIT]', ':nonsense(', '']) {
      let found;
      const problem = await failure(async () => {
        found = (await actual.querySelectorAll(query, {})).map((node) => node.location).sort();
      });
      answer.push([query, found, problem]);
    }
    assert.ok(isLoaded(root, QUERY_CODE));
    answers.push(answer);
  }
  assert.deepEqual(answers[0], answers[1]);
  assert.deepEqual(answers[0][2], ['#a > #b', ['node_modules/b'], null]);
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

const NODES = `const querySelectorAll = require('./query-selector-all.js')
class Node {
    // this object gives querySelectorAll somewhere to stash context about a node
  querySelectorAll (query, opts) {
    return querySelectorAll(this, query, opts)
  }
}
module.exports = Node
`;

const madeUpQueries = () => {
  const lib = path.join(root, 'node_modules/@npmcli/arborist/lib');
  const code = 'module.exports = (...args) => args.slice(1)';
  write(path.join(lib, 'query-selector-all.js'), code);
  for (const [why, file, source, waits] of [
    ['the known uses', 'node.js', NODES, true],
    ['a further use', 'node.js', `${NODES}module.exports.all = querySelectorAll\n`, false],
    ['another call', 'node.js', NODES.replace('(this, query, opts)', '(this, query)'), false],
    ['another file', 'edge.js', NODES, false],
  ]) {
    write(path.join(lib, file), source);
    turnOn(root);
    const Node = require(path.join(lib, file));
    assert.equal(isLoaded(root, QUERY_CODE), !waits, why);
    if (waits) assert.deepEqual(new Node().querySelectorAll('*', 1), ['*', 1]);
  }
};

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
  hook.loadRareModulesWhenUsed(root);
  assert.equal(Module._load, patched, 'another tool changed how modules load');
  process.argv.push('install', '-g', 'npm');
  assert.ok(!turnOn(root), 'npm may replace its own files');
};

realNpm()
  .then(realQueries)
  .then(madeUpQueries)
  .then(madeUpNpm)
  .then(staysOff)
  .finally(() => fs.rmSync(work, { recursive: true }))
  .catch((err) => {
    console.error(err);
    process.exit(1);
  });
"#;

#[test]
fn npm_loads_signature_checks_and_query_code_when_it_uses_them() {
    run_with_npm_dir(LOAD_WHEN_USED);
}
