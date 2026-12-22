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
    onOptionalFailure: (item) => {
      log.push(`optional ${item.location}`);
      for (const loc of item.optionalRemovePaths) {
        trashedLocations.add(loc);
      }
    },
  });
  return { result, log, saves, peak: () => peak, trashedLocations };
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
    let tmp = TempDir::new().unwrap();
    let out = Command::new("node")
        .args(["-e", SCRIPT])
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
