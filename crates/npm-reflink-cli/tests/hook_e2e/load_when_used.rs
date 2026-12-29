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
  Object.keys(require.cache).some(
    (file) => file.startsWith(`${root}/node_modules/`) && file.includes(`/node_modules/${folder}`),
  );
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

const PACOTE_DEFERRED = [
  'sigstore/',
  'tar/',
  'glob/',
  'socks-proxy-agent/',
  'http-proxy-agent/',
  'https-proxy-agent/',
  'npm-packlist/',
  '@npmcli/git/',
  '@npmcli/run-script/',
];

const realPacote = async () => {
  const root = fs.realpathSync(npmDirAsFound);
  assert.ok(turnOn(root));
  const pacote = require(path.join(root, 'node_modules/pacote'));
  for (const folder of PACOTE_DEFERRED) {
    assert.ok(!isLoaded(root, folder), `pacote eagerly loaded ${folder}`);
  }

  const proxyFile = path.join(root, 'node_modules/@npmcli/agent/lib/proxy.js');
  const proxyMod = require(proxyFile);
  const Socks = proxyMod.getProxyAgent('socks5://127.0.0.1:1080');
  assert.ok(!isLoaded(root, 'socks-proxy-agent/'), 'getProxyAgent loaded socks-proxy-agent');
  const [Http, Https] = proxyMod.getProxyAgent('http://127.0.0.1:8080');
  assert.ok(!isLoaded(root, 'http-proxy-agent/'), 'getProxyAgent loaded http-proxy-agent');
  assert.ok(!isLoaded(root, 'https-proxy-agent/'), 'getProxyAgent loaded https-proxy-agent');
  assert.throws(() => proxyMod.getProxyAgent('ftp://127.0.0.1:21'));
  assert.ok(!isLoaded(root, 'socks-proxy-agent/'));
  const socksAgent = new Socks('socks5://127.0.0.1:1080');
  assert.ok(isLoaded(root, 'socks-proxy-agent/'));
  const realSocks = asNode(proxyFile, 'socks-proxy-agent').SocksProxyAgent;
  assert.ok(socksAgent instanceof realSocks);
  assert.ok(socksAgent instanceof Socks);
  const httpAgent = new Http('http://127.0.0.1:8080');
  assert.ok(isLoaded(root, 'http-proxy-agent/'));
  assert.ok(httpAgent instanceof asNode(proxyFile, 'http-proxy-agent').HttpProxyAgent);
  const httpsAgent = new Https('http://127.0.0.1:8080');
  assert.ok(isLoaded(root, 'https-proxy-agent/'));
  assert.ok(httpsAgent instanceof asNode(proxyFile, 'https-proxy-agent').HttpsProxyAgent);

  const globDir = path.join(work, 'glob-check');
  write(path.join(globDir, 'a.txt'), 'a');
  write(path.join(globDir, 'b.txt'), 'b');
  const cacheGlob = require(path.join(root, 'node_modules/cacache/lib/util/glob.js'));
  assert.ok(!isLoaded(root, 'glob/'));
  const found = (await cacheGlob(path.join(globDir, '*.txt'))).sort();
  assert.ok(isLoaded(root, 'glob/'));
  assert.deepEqual(found.map((f) => path.basename(f)), ['a.txt', 'b.txt']);

  const pkgDir = path.join(work, 'pack-dir');
  write(path.join(pkgDir, 'package.json'), JSON.stringify({ name: 'pack-dir', version: '1.0.0' }));
  write(path.join(pkgDir, 'index.js'), 'module.exports = 1;\n');
  const Arborist = require(path.join(root, 'node_modules/@npmcli/arborist'));
  assert.ok(!isLoaded(root, 'npm-packlist/'));
  assert.ok(!isLoaded(root, 'tar/'));
  const tarball = await pacote.tarball(pkgDir, { Arborist });
  assert.ok(Buffer.isBuffer(tarball) && tarball.length > 0);
  assert.ok(isLoaded(root, 'npm-packlist/'));
  assert.ok(isLoaded(root, 'tar/'));
  const dest = path.join(work, 'extracted-dir');
  const tgz = path.join(work, 'pack-dir.tgz');
  fs.writeFileSync(tgz, tarball);
  await pacote.extract(tgz, dest);
  assert.equal(fs.readFileSync(path.join(dest, 'index.js'), 'utf8'), 'module.exports = 1;\n');

  assert.ok(!isLoaded(root, '@npmcli/git/'));
  const gitErr = await failure(() =>
    pacote.resolve(`git+file://${path.join(work, 'missing-git-repo')}`),
  );
  assert.notEqual(gitErr, null);
  assert.ok(isLoaded(root, '@npmcli/git/'));
};

const realMapWorkspaces = async () => {
  const root = fs.realpathSync(npmDirAsFound);
  assert.ok(turnOn(root));
  const mapWorkspaces = require(path.join(root, 'node_modules/@npmcli/map-workspaces'));
  assert.ok(!isLoaded(root, 'glob/'), 'map-workspaces eagerly loaded glob');
  const wsRoot = path.join(work, 'ws-root');
  const pkg = { name: 'ws-root', version: '1.0.0', workspaces: ['packages/*'] };
  write(path.join(wsRoot, 'package.json'), JSON.stringify(pkg));
  write(
    path.join(wsRoot, 'packages/one/package.json'),
    JSON.stringify({ name: 'one', version: '1.0.0' }),
  );
  const found = await mapWorkspaces({ cwd: wsRoot, pkg });
  assert.ok(isLoaded(root, 'glob/'));
  assert.deepEqual([...found.keys()], ['one']);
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

const madeUpSocksAndUnwrap = () => {
  const proxyFile = path.join(root, 'node_modules/@npmcli/agent/lib/proxy.js');
  const socksFile = path.join(root, 'node_modules/socks-proxy-agent/dist/index.js');
  const PROXY_SRC = [
    "const { SocksProxyAgent } = require('socks-proxy-agent')",
    'const SOCKS_PROTOCOLS = new Set(SocksProxyAgent.protocols)',
    'exports.get = (p) => {',
    '  if (SOCKS_PROTOCOLS.has(p)) {',
    '    return SocksProxyAgent',
    '  }',
    '  return null',
    '}',
    '',
  ].join('\n');
  const SOCKS_OK = [
    'class SocksProxyAgent { constructor(u) { this.u = u; } }',
    'SocksProxyAgent.protocols = [',
    "    'socks',",
    "    'socks4',",
    "    'socks4a',",
    "    'socks5',",
    "    'socks5h',",
    '];',
    'exports.SocksProxyAgent = SocksProxyAgent;',
    '',
  ].join('\n');
  write(proxyFile, PROXY_SRC);
  write(
    path.join(root, 'node_modules/socks-proxy-agent/package.json'),
    JSON.stringify({ name: 'socks-proxy-agent', main: 'dist/index.js' }),
  );
  write(socksFile, SOCKS_OK);
  turnOn(root);
  const mod = require(proxyFile);
  assert.ok(!isLoaded(root, 'socks-proxy-agent/'), 'known protocols list defers');
  const Ctor = mod.get('socks5');
  assert.ok(!isLoaded(root, 'socks-proxy-agent/'));
  const inst = new Ctor('socks5://localhost:1080');
  assert.ok(isLoaded(root, 'socks-proxy-agent/'));
  assert.equal(inst.u, 'socks5://localhost:1080');

  write(socksFile, SOCKS_OK.replace("'socks5h',", "'socks5h',\n    'socks6',"));
  turnOn(root);
  require(proxyFile);
  assert.ok(isLoaded(root, 'socks-proxy-agent/'), 'unknown protocol loads eagerly');

  for (const [why, extra] of [
    ['extra dot protocols mention', "SocksProxyAgent.protocols.push('x');\n"],
    ['quoted bracket protocols mention', "SocksProxyAgent['protocols'].push('x');\n"],
    ['double-quoted protocols mention', 'Object.defineProperty(SocksProxyAgent, "protocols", { value: ["x"] });\n'],
  ]) {
    write(socksFile, `${SOCKS_OK}${extra}`);
    turnOn(root);
    require(proxyFile);
    assert.ok(isLoaded(root, 'socks-proxy-agent/'), `${why} loads eagerly`);
  }

  const dirFile = path.join(root, 'node_modules/pacote/lib/dir.js');
  const rsFile = path.join(root, 'node_modules/@npmcli/run-script/index.js');
  write(
    dirFile,
    [
      "const runScript = require('@npmcli/run-script')",
      'exports.run = (opts) => {',
      '  return runScript({',
      '    ...opts,',
      '  })',
      '}',
      '',
    ].join('\n'),
  );
  write(rsFile, "module.exports = (opts) => ({ kind: 'original', opts });\n");
  turnOn(root);
  const dirMod = require(dirFile);
  assert.ok(!isLoaded(root, '@npmcli/run-script/'));
  const orig = require(rsFile);
  const wrapped = (opts) => ({ kind: 'wrapped', opts });
  wrapped.npmReflinkOriginalRunScript = orig;
  require.cache[rsFile].exports = wrapped;
  assert.deepEqual(dirMod.run({ event: 'prepare' }), {
    kind: 'original',
    opts: { event: 'prepare' },
  });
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

realPacote()
  .then(realNpm)
  .then(realMapWorkspaces)
  .then(realQueries)
  .then(madeUpQueries)
  .then(madeUpNpm)
  .then(madeUpSocksAndUnwrap)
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
