use super::*;

const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { npmScriptConcurrency, scriptPhaseBatches, runPlannedScripts } = require(process.argv[1]);

const dep = (location, event, extra = {}) => ({ location, cwdRel: location, event, ...extra });
const ws = (location, event, extra = {}) => dep(location, event, { isWorkspace: true, ...extra });
const link = (location, event) => ws(location, event, { linksPass: true });

const plan = [
  dep('node_modules/a', 'preinstall'),
  dep('node_modules/b', 'preinstall'),
  dep('node_modules/a', 'install'),
  link('node_modules/w', 'preinstall'),
  link('node_modules/w', 'prepare'),
  link('node_modules/w', 'install'),
];
assert.deepEqual(
  scriptPhaseBatches(plan, [{ before: 2 }, { before: 5 }]).map((b) => [b.start, b.items.length]),
  [[0, 2], [2, 1], [3, 1], [4, 1], [5, 1]],
  'case batches: one batch per phase and pass, a dep install apart from a link install',
);
assert.deepEqual(
  scriptPhaseBatches([dep('x', 'install'), link('y', 'install')], []).map((b) => b.start),
  [0, 1],
  'case batches: the same event in the dependency and link passes',
);

const harness = (scripts, opts = {}) => {
  const log = [];
  let active = 0;
  let peak = 0;
  const trashedLocations = new Set();
  const saves = [];
  const others = [];
  const run = async (item) => {
    active += 1;
    peak = Math.max(peak, active);
    log.push(`start ${item.event} ${item.location}`);
    await new Promise((resolve) => setTimeout(resolve, (opts.delays || {})[item.location] || 5));
    active -= 1;
    log.push(`end ${item.event} ${item.location}`);
    if ((opts.fail || []).includes(item.location)) {
      throw Object.assign(new Error(`failed ${item.location}`), { code: 3 });
    }
  };
  const result = runPlannedScripts(scripts, opts.binPhases || [], {
    limit: opts.limit,
    trashedLocations,
    isBuilt: (item) => (opts.built || []).includes(item.location),
    linkBins: (phase) => log.push(`bins ${phase.before}`),
    saveBuilds: opts.noBuildCache ? null : async (skip) => {
      saves.push([...skip].sort());
      log.push('save');
    },
    run,
    onSkipped: (item) => log.push(`skip ${item.event} ${item.location}`),
    onOtherFailures: (failures) => others.push(...failures.map((err) => err.message)),
    onOptionalFailure: (item) => {
      log.push(`optional ${item.location}`);
      for (const loc of item.optionalRemovePaths) {
        trashedLocations.add(loc);
      }
    },
  });
  return { result, log, saves, others, peak: () => peak, trashedLocations };
};

const post = ['a', 'b', 'c', 'd'].map((n) => dep(`node_modules/${n}`, 'postinstall'));
const pre = ['a', 'b'].map((n) => dep(`node_modules/${n}`, 'preinstall'));

const main = async () => {
  {
    const h = harness([...pre, ...post], { limit: 3, binPhases: [{ before: 2 }] });
    await h.result;
    assert.equal(h.peak(), 3, 'case limit: scripts of one phase run up to the limit at once');
    const bins = h.log.indexOf('bins 2');
    assert.ok(
      h.log.slice(0, bins).filter((l) => l.startsWith('end preinstall')).length === 2 &&
        h.log.slice(0, bins).every((l) => !l.includes('postinstall')),
      `case barrier: bins link after every preinstall and before any postinstall: ${h.log}`,
    );
    assert.equal(h.log.at(-1), 'save', 'case save: builds save after the dependency phases');
  }
  {
    const h = harness(post, { limit: 1 });
    await h.result;
    assert.equal(h.peak(), 1, 'case foreground: a limit of 1 runs one script at a time');
    assert.deepEqual(
      h.log.filter((l) => l.startsWith('start')).map((l) => l.split(' ')[2]),
      post.map((item) => item.location),
      'case foreground: scripts start in plan order',
    );
  }
  {
    const h = harness(post, { limit: 2, built: ['node_modules/a', 'node_modules/b'] });
    await h.result;
    assert.equal(h.peak(), 2, 'case built: Build Cache hits take no script slot');
    assert.ok(!h.log.some((l) => / node_modules\/[ab]$/.test(l)), `case built: ${h.log}`);
  }
  {
    const optional = dep('node_modules/o', 'install', {
      optional: true,
      optionalRemovePaths: ['node_modules/o', 'node_modules/o-child'],
    });
    const h = harness(
      [
        optional,
        dep('node_modules/o-child', 'install'),
        dep('node_modules/o', 'postinstall'),
        dep('node_modules/z', 'postinstall'),
      ],
      { limit: 1, fail: ['node_modules/o'] },
    );
    await h.result;
    assert.deepEqual(
      h.log,
      [
        'start install node_modules/o',
        'end install node_modules/o',
        'optional node_modules/o',
        'skip install node_modules/o-child',
        'skip postinstall node_modules/o',
        'start postinstall node_modules/z',
        'end postinstall node_modules/z',
        'save',
      ],
      'case optional: a failed optional script skips its set in this and later phases, reported',
    );
    assert.deepEqual(h.saves, [['node_modules/o', 'node_modules/o-child']], 'case optional');
  }
  {
    const h = harness([...post, dep('node_modules/a', 'later')], {
      limit: 2,
      fail: ['node_modules/a'],
      delays: { 'node_modules/a': 1, 'node_modules/b': 60 },
    });
    await assert.rejects(h.result, /failed node_modules\/a/, 'case required: the error surfaces');
    assert.deepEqual(
      h.log,
      [
        'start postinstall node_modules/a',
        'start postinstall node_modules/b',
        'end postinstall node_modules/a',
        'end postinstall node_modules/b',
      ],
      'case required: in-flight scripts finish, nothing new starts, no later phase or save',
    );
    assert.deepEqual(h.others, [], 'case required: one failure has no others');
  }
  {
    const locations = post.map((item) => item.location);
    const [a, b, c] = locations;
    const h = harness(post, { limit: 4, fail: [a, b, c], delays: { [a]: 90, [b]: 1, [c]: 40 } });
    await assert.rejects(h.result, /failed node_modules\/b/, 'case several: the first one surfaces');
    assert.deepEqual(h.others, [`failed ${a}`, `failed ${c}`], 'case several: others in plan order');
  }
  {
    const h = harness(
      [
        dep('node_modules/.store/a/node_modules/a', 'install'),
        ws('node_modules/.store/w/node_modules/w', 'install'),
        dep('node_modules/.store/z/node_modules/z', 'postinstall'),
      ],
      { limit: 4 },
    );
    await h.result;
    assert.equal(h.log[0], 'save', `case workspace: builds save before a workspace phase`);
    assert.deepEqual(
      h.saves,
      [['node_modules/.store/a/node_modules/a', 'node_modules/.store/z/node_modules/z']],
      'case workspace: packages whose scripts have not finished are not saved',
    );
  }

  const fakeNpm = (version) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'script-phases-'));
    if (version) {
      const pkg = path.join(dir, 'node_modules', 'promise-call-limit');
      fs.mkdirSync(pkg, { recursive: true });
      fs.writeFileSync(path.join(pkg, 'package.json'), JSON.stringify({ version }));
    }
    return dir;
  };
  const cpus = os.availableParallelism();
  for (const [label, version, foreground, expected] of [
    ['foreground', '3.0.2', true, 1],
    ['promise-call-limit 1', '1.0.2', false, cpus],
    ['promise-call-limit 3', '3.0.2', false, Math.max(1, cpus - 1)],
    ['unresolved', null, false, Math.max(1, cpus - 1)],
  ]) {
    const dir = fakeNpm(version);
    assert.equal(
      npmScriptConcurrency(path, dir, foreground),
      expected,
      `case concurrency: ${label}`,
    );
  }
};
main().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

#[test]
fn hook_runs_dependency_scripts_per_phase_like_arborist() {
    run_in_node(SCRIPT);
}

fn run_in_node(script: &str) {
    let tmp = TempDir::new().unwrap();
    let out = Command::new("node")
        .args(["-e", script])
        .arg(hook_bundle_path())
        .env("TMPDIR", tmp.path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "script phase test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}

const BIN_FIXES: &str = r##"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { linkBinPhase, patchBinLinksFixBin } = require(process.argv[1]);

process.umask(0o022);
const project = () => {
  const where = fs.mkdtempSync(path.join(os.tmpdir(), 'bin-fixes-'));
  for (const dir of ['node_modules/.bin', 'node_modules/tool', 'node_modules/dep']) {
    fs.mkdirSync(path.join(where, dir), { recursive: true });
  }
  fs.symlinkSync('../tool/cli.js', path.join(where, 'node_modules/.bin/tool'));
  return where;
};
const link = {
  linkRelPath: 'node_modules/.bin/tool',
  symlinkTarget: '../tool/cli.js',
  nodePath: 'node_modules/tool',
  targetRelInPkg: 'cli.js',
};

for (const [label, content, mode, linked, createdByInstall, sent, npmMajor = 11] of [
  ['executable', '#!/usr/bin/env node\n', 0o755, false, true, false],
  ['writable by all', '#!/usr/bin/env node\n', 0o777, false, true, true],
  ['writable by all, npm 12', '#!/usr/bin/env node\n', 0o777, false, true, false, 12],
  ['not executable, npm 12', '#!/usr/bin/env node\n', 0o644, false, true, true, 12],
  ['not executable', '#!/usr/bin/env node\n', 0o644, false, true, true],
  ['Windows line ending', '#!/usr/bin/env node\r\n', 0o755, false, true, true],
  ['executable Package Store file', '#!/usr/bin/env node\n', 0o555, true, true, false],
  ['link older than the install', '#!/usr/bin/env node\n', 0o644, false, false, false],
]) {
  const where = project();
  const file = path.join(where, 'node_modules/tool/cli.js');
  fs.writeFileSync(file, content);
  fs.chmodSync(file, mode);
  if (linked) {
    fs.linkSync(file, path.join(where, 'store-file'));
  }
  const calls = [];
  const spawnSync = (bin, args, options) => {
    calls.push(JSON.parse(options.input));
    return { status: 0, stdout: '0' };
  };
  const h = { fs, path, spawnSync, bin: 'x', npmMajor };
  linkBinPhase(h, where, [link], new Set(), createdByInstall);
  assert.deepEqual(calls, sent ? [[link]] : [], `case ${label}`);
}

const npmDir = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-'));
const fixBin = path.join(npmDir, 'node_modules/bin-links/lib/fix-bin.js');
fs.mkdirSync(path.dirname(fixBin), { recursive: true });
fs.writeFileSync(
  fixBin,
  "module.exports = async (file) => require('node:fs').chmodSync(file, 0o755);",
);
const storeExtractedDirs = new Set();
patchBinLinksFixBin({ npmDir, path, fs, storeExtractedDirs });

const main = async () => {
  for (const [label, mode, shared, otherMode] of [
    ["a dependency's own file", 0o644, true, 0o755],
    ['a Package Store file', 0o444, false, 0o444],
  ]) {
    const where = fs.realpathSync(project());
    const command = path.join(where, 'node_modules/tool/cli.js');
    const other = path.join(where, 'node_modules/dep/index.js');
    storeExtractedDirs.add(path.dirname(command) + path.sep);
    fs.writeFileSync(other, "console.log('dep')\n");
    fs.chmodSync(other, mode);
    fs.linkSync(other, command);
    await require(fixBin)(command);
    const [mine, theirs] = [fs.statSync(command), fs.statSync(other)];
    assert.equal(mine.mode & 0o777, 0o755, `case ${label}`);
    assert.equal(mine.ino === theirs.ino, shared, `case ${label}: one file`);
    assert.equal(theirs.mode & 0o777, otherMode, `case ${label}: the other name`);
  }
};
main().catch((err) => {
  console.error(err);
  process.exit(1);
});
"##;

#[test]
#[cfg(unix)]
fn a_command_a_script_replaced_is_made_executable_as_npm_does() {
    run_in_node(BIN_FIXES);
}

const OMITTED_LINK_ISOLATION: &str = r#"
const assert = require('node:assert/strict');
const path = require('node:path');
const { attachOwnFiles } = require(process.argv[1]);

const makeLink = (targetOmitted) => ({
  isLink: true,
  shouldOmit: (omit) => omit.has('dev'),
  target: {
    path: path.resolve('lib'),
    package: { scripts: { prepare: 'build', postinstall: 'post' } },
    shouldOmit: (omit) => targetOmitted && omit.has('dev'),
  },
});

for (const [label, npmVersion, diff, targetOmitted, expectedNormal, expectedIgnored] of [
  ['npm10-external-target', '10.9.11', {}, false, true, true],
  ['npm10-omitted-target', '10.9.11', {}, true, false, false],
  ['npm11.6.1-keeps-omitted-links', '11.6.1', { omit: new Set(['dev']), omitted: new Set() }, false, true, false],
  ['npm11-diff-omits', '11.21.3', { omit: new Set(['dev']) }, false, false, false],
]) {
  const link = makeLink(targetOmitted);
  const arb = {
    options: { omit: ['dev'] },
    diff,
    idealTree: { inventory: new Map([['node_modules/lib', link]]) },
  };
  const x = { path, npmVersion, activeArborist: arb, scriptGate: () => null };
  attachOwnFiles(x);
  assert.equal(x.runsLinkScripts(false), expectedNormal, `case ${label} normal`);
  assert.equal(x.runsLinkScripts(true), expectedIgnored, `case ${label} ignored`);
}
"#;

#[test]
fn omitted_link_isolation_follows_arborist_diff_omission() {
    run_in_node(OMITTED_LINK_ISOLATION);
}
