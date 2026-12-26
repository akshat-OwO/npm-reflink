import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  PROFILE_NAMES,
  bootstrapMedianDiffCI,
  classifyVerdict,
  diffCounters,
  formatMarkdownReport,
  median,
  parseArgs,
  parseCounterLines,
  parsePathStatus,
  quantile,
  runBench,
  summarize,
} from './bench-pr.mjs';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('parseArgs parses required flags, defaults, and optional overrides', () => {
  const base = parseArgs([
    '--head-bin',
    '/tmp/head',
    '--head-sha',
    'aaaaaaa',
    '--base-bin',
    '/tmp/base',
    '--base-sha',
    'bbbbbbb',
  ]);
  assert.equal(base.headBin, '/tmp/head');
  assert.equal(base.headSha, 'aaaaaaa');
  assert.equal(base.baseBin, '/tmp/base');
  assert.equal(base.baseSha, 'bbbbbbb');
  assert.deepEqual(base.profiles, PROFILE_NAMES);
  assert.equal(base.rounds, 7);
  assert.equal(base.aaControl, true);
  assert.equal(base.counters, true);
  assert.equal(base.releaseBin, null);
  assert.equal(base.jsonOut, null);

  const custom = parseArgs([
    '--head-bin',
    '/tmp/head',
    '--head-sha',
    '1111111',
    '--base-bin',
    '/tmp/base',
    '--base-sha',
    '2222222',
    '--release-bin',
    '/tmp/rel',
    '--release-sha',
    'v0.9.0',
    '--npm-bin',
    '/opt/npm/bin',
    '--profile',
    'small-first,bundled',
    '--profile',
    'post-resolve',
    '--rounds',
    '5',
    '--no-aa-control',
    '--no-counters',
    '--json-out',
    '/tmp/out.json',
    '--seed',
    '42',
  ]);
  assert.equal(custom.releaseBin, '/tmp/rel');
  assert.equal(custom.releaseSha, 'v0.9.0');
  assert.equal(custom.npmBin, '/opt/npm/bin');
  assert.deepEqual(custom.profiles, ['small-warm-store', 'bundled', 'post-resolve']);
  assert.equal(custom.rounds, 5);
  assert.equal(custom.aaControl, false);
  assert.equal(custom.counters, false);
  assert.equal(custom.jsonOut, '/tmp/out.json');
  assert.equal(custom.seed, 42);

  const emptyStoreAndNoop = parseArgs([
    '--head-bin',
    '/tmp/head',
    '--head-sha',
    '111',
    '--base-bin',
    '/tmp/base',
    '--base-sha',
    '222',
    '--profile',
    'hook-noop,small-empty-store-warm-cache,small-empty-store-cold-cache,small-warm-store,small-first',
  ]);
  assert.deepEqual(emptyStoreAndNoop.profiles, [
    'hook-noop',
    'small-empty-store-warm-cache',
    'small-empty-store-cold-cache',
    'small-warm-store',
  ]);

  const explicitOn = parseArgs([
    '--head-bin',
    '/tmp/head',
    '--head-sha',
    '111',
    '--base-bin',
    '/tmp/base',
    '--base-sha',
    '222',
    '--profile',
    'all',
    '--aa-control',
    '--counters',
  ]);
  assert.deepEqual(explicitOn.profiles, PROFILE_NAMES);
  assert.equal(explicitOn.aaControl, true);
  assert.equal(explicitOn.counters, true);
});

test('parseArgs rejects missing required flags and invalid values', () => {
  assert.throws(() => parseArgs([]), /--head-bin is required/);
  assert.throws(
    () =>
      parseArgs([
        '--head-bin',
        'h',
        '--head-sha',
        '1',
        '--base-bin',
        'b',
        '--base-sha',
        '2',
        '--profile',
        'bogus',
      ]),
    /unknown profile 'bogus'/,
  );
  assert.throws(
    () =>
      parseArgs([
        '--head-bin',
        'h',
        '--head-sha',
        '1',
        '--base-bin',
        'b',
        '--base-sha',
        '2',
        '--rounds',
        '0',
      ]),
    /--rounds must be a positive integer/,
  );
  assert.throws(
    () =>
      parseArgs([
        '--head-bin',
        'h',
        '--head-sha',
        '1',
        '--base-bin',
        'b',
        '--base-sha',
        '2',
        '--unknown-flag',
      ]),
    /unknown argument '--unknown-flag'/,
  );
});

test('stats and paired bootstrap CI detect clear shifts and no-change baselines', () => {
  assert.equal(median([30, 10, 20]), 20);
  assert.equal(median([40, 10, 30, 20]), 25);
  assert.equal(quantile([10, 20, 30, 40, 50], 0.5), 30);

  const summary = summarize([12, 10, 14, 10, 14]);
  assert.equal(summary.count, 5);
  assert.equal(summary.median, 12);
  assert.equal(summary.min, 10);
  assert.equal(summary.max, 14);
  assert.equal(summary.mean, 12);

  const base = [100, 101, 99, 100, 102, 98, 100];
  const slower = [115, 116, 114, 115, 117, 113, 115];
  const faster = [85, 86, 84, 85, 87, 83, 85];
  const same = [100.2, 100.8, 99.1, 100.1, 101.9, 98.2, 99.9];

  const slowCi = bootstrapMedianDiffCI(slower, base, { samples: 1000, seed: 7 });
  const slowCiRepeat = bootstrapMedianDiffCI(slower, base, { samples: 1000, seed: 7 });
  assert.deepEqual(slowCi, slowCiRepeat);
  assert.equal(slowCi.deltaMs, 15);
  assert.ok(slowCi.ciLowMs > 0, `expected ciLowMs > 0, got ${slowCi.ciLowMs}`);
  assert.equal(classifyVerdict(slowCi), 'slower');

  const fastCi = bootstrapMedianDiffCI(faster, base, { samples: 1000, seed: 7 });
  assert.equal(fastCi.deltaMs, -15);
  assert.ok(fastCi.ciHighMs < 0, `expected ciHighMs < 0, got ${fastCi.ciHighMs}`);
  assert.equal(classifyVerdict(fastCi), 'faster');

  const flatCi = bootstrapMedianDiffCI(same, base, { samples: 1000, seed: 7 });
  assert.ok(flatCi.ciLowMs <= 0 && flatCi.ciHighMs >= 0);
  assert.equal(classifyVerdict(flatCi), 'no change');

  const noisyAA = { deltaMs: 2, ciLowMs: -20, ciHighMs: 20 };
  assert.equal(classifyVerdict(slowCi, noisyAA), 'within A/A noise');
  assert.equal(
    classifyVerdict(flatCi, null, { base: 'done', head: 'fallback: cache-miss' }),
    'path mismatch (base=done, head=fallback: cache-miss)',
  );
  assert.equal(
    classifyVerdict(flatCi, null, { base: 'hook-noop', head: 'hook-noop' }),
    'no change',
  );
  assert.equal(
    classifyVerdict(flatCi, null, { base: 'done-after-prefetch', head: 'done-after-prefetch' }),
    'no change',
  );
  assert.equal(
    classifyVerdict(flatCi, null, { base: 'hook-noop', head: 'fallback: hook-not-loaded' }),
    'path mismatch (base=hook-noop, head=fallback: hook-not-loaded)',
  );
  assert.equal(
    classifyVerdict(flatCi, null, { base: 'fallback: cache-miss', head: 'fallback: cache-miss' }),
    'fallback (fallback: cache-miss)',
  );
});

test('parsePathStatus distinguishes fast-path, prefetch, post-resolve, hook-noop, and fallback', () => {
  assert.equal(
    parsePathStatus('[npm-reflink] fast-path status=done plan=0.40ms total=12.00ms\n'),
    'done',
  );
  assert.equal(
    parsePathStatus('[npm-reflink] fast-path status=noop plan=0.20ms total=5.00ms\n'),
    'noop',
  );
  assert.equal(
    parsePathStatus(
      '[npm-reflink] fast-path status=prefetch plan=0.20ms total=2.00ms\n' +
        '[npm-reflink] fast-path status=done plan=0.30ms total=25.00ms\n',
    ),
    'done-after-prefetch',
  );
  assert.equal(
    parsePathStatus(
      '[npm-reflink] fast-path status=fallback reason="missing lockfile" plan=0.10ms total=1.00ms\n' +
        '[npm-reflink] fast-path status=done plan=0.30ms total=25.00ms\n',
    ),
    'done-after-resolve',
  );
  assert.equal(
    parsePathStatus('[npm-reflink-probe] hook-loaded=true main-loaded=false\n'),
    'hook-noop',
  );
  assert.equal(
    parsePathStatus('[npm-reflink-probe] hook-loaded=false main-loaded=false\n'),
    'fallback: hook-not-loaded',
  );
  assert.equal(
    parsePathStatus('[npm-reflink-probe] hook-loaded=true main-loaded=true\n'),
    'fallback: hook-main-loaded-on-noop',
  );
  assert.equal(
    parsePathStatus('[npm-reflink] fast-path status=fallback reason="cache-miss" plan=0.10ms\n'),
    'fallback: cache-miss',
  );
  assert.equal(
    parsePathStatus('[npm-reflink] hook fallback: cache-miss\n'),
    'fallback: cache-miss',
  );
  assert.equal(parsePathStatus('unrelated stderr\n'), 'unknown');
});

test('parseCounterLines and diffCounters preserve missing measurements vs measured zeros', () => {
  const stderr = [
    'npm warn something unrelated',
    '[npm-reflink] counters {"source":"fast-path","fs_lstat":10,"fs_stat":5,"pkg_hardlink":3,"spawn_reap_trash":1}',
    '[npm-reflink] counters {"source":"worker","fs_lstat":2,"file_hardlink":12}',
    '[npm-reflink] counters {"source":"hook","hook_bundle_bytes":120000,"spawn_fast_path":1,"spawn_reap_trash":1}',
    '[npm-reflink] counters {malformed json',
  ].join('\n');

  const parsed = parseCounterLines(stderr);
  assert.equal(parsed.hasCounters, true);
  assert.equal(parsed.bySource['fast-path'].fs_lstat, 10);
  assert.equal(parsed.bySource.worker.fs_lstat, 2);
  assert.equal(parsed.bySource.hook.hook_bundle_bytes, 120000);
  assert.equal(parsed.totals.fs_lstat, 12);
  assert.equal(parsed.totals.fs_stat, 5);
  assert.equal(parsed.totals.pkg_hardlink, 3);
  assert.equal(parsed.totals.file_hardlink, 12);
  assert.equal(parsed.totals.spawn_reap_trash, 2);
  assert.equal(parsed.totals.spawn_fast_path, 1);

  const emptyBase = parseCounterLines('plain stderr without counters\n');
  assert.equal(emptyBase.hasCounters, false);
  const oneSided = diffCounters(emptyBase, parsed);
  const hardlinkRow = oneSided.find((r) => r.key === 'pkg_hardlink');
  assert.deepEqual(hardlinkRow, { key: 'pkg_hardlink', base: null, head: 3, delta: null });

  const bothMeasured = diffCounters(
    { hasCounters: true, totals: { fs_lstat: 12, fs_stat: 5, pkg_hardlink: 3, pkg_clonefile: 0 } },
    { hasCounters: true, totals: { fs_lstat: 8, fs_stat: 5, pkg_hardlink: 0, pkg_clonefile: 3 } },
  );
  assert.deepEqual(bothMeasured, [
    { key: 'fs_lstat', base: 12, head: 8, delta: -4 },
    { key: 'fs_stat', base: 5, head: 5, delta: 0 },
    { key: 'pkg_clonefile', base: 0, head: 3, delta: 3 },
    { key: 'pkg_hardlink', base: 3, head: 0, delta: -3 },
  ]);

  assert.deepEqual(diffCounters(emptyBase, emptyBase), []);
});

test('formatMarkdownReport stamps SHAs, binary digests, metadata, and counter diff tables', () => {
  const md = formatMarkdownReport({
    builds: {
      head: { sha: 'abc1234', sha256: 'deadbeef1234', version: 'npm-reflink 0.8.0' },
      base: { sha: 'def5678', sha256: 'deadbeef1234', version: 'npm-reflink 0.8.0' },
      release: { sha: 'v0.7.0', sha256: 'cafebabe5678', version: 'npm-reflink 0.7.0' },
    },
    host: {
      platform: 'darwin',
      arch: 'arm64',
      filesystem: 'apfs',
      cpu: 'Apple M4',
      cores: 10,
      nodeVersion: 'v24.0.0',
      npmVersion: '11.0.0',
      loadStart: [1.1, 1.2, 1.3],
      loadEnd: [1.4, 1.3, 1.2],
    },
    config: { rounds: 5, aaControl: true, counters: true },
    profiles: [
      {
        name: 'hook-noop',
        arms: {
          base: { summary: { median: 60.0 }, pathStatus: 'hook-noop' },
          head: { summary: { median: 60.1 }, pathStatus: 'hook-noop' },
        },
        comparisons: {
          headVsBase: { deltaMs: 0.1, deltaPct: 0.2, ciLowMs: -1.0, ciHighMs: 1.0 },
          aaControl: { deltaMs: 0.0, deltaPct: 0.0, ciLowMs: -0.8, ciHighMs: 0.8 },
          headVsRelease: { deltaMs: 0.1, deltaPct: 0.2, ciLowMs: -1.0, ciHighMs: 1.0 },
        },
        verdict: 'no change',
        counters: {
          base: { hasCounters: false },
          head: { hasCounters: false },
        },
        counterDiff: [],
      },
      {
        name: 'small-warm-store',
        arms: {
          base: { summary: { median: 50.0 }, pathStatus: 'done' },
          head: { summary: { median: 48.0 }, pathStatus: 'done' },
        },
        comparisons: {
          headVsBase: { deltaMs: -2.0, deltaPct: -4.0, ciLowMs: -3.5, ciHighMs: -0.5 },
          aaControl: { deltaMs: 0.1, deltaPct: 0.2, ciLowMs: -0.4, ciHighMs: 0.4 },
          headVsRelease: { deltaMs: -5.0, deltaPct: -9.4, ciLowMs: -7.0, ciHighMs: -3.0 },
        },
        verdict: 'faster',
        counters: {
          base: { hasCounters: true },
          head: { hasCounters: true },
        },
        counterDiff: [
          { key: 'fs_lstat', base: 40, head: 30, delta: -10 },
          { key: 'zero_metric', base: 0, head: 0, delta: 0 },
        ],
      },
      {
        name: 'private-files',
        arms: {
          base: { summary: { median: 40.0 }, pathStatus: 'done' },
          head: { summary: { median: 40.1 }, pathStatus: 'done' },
        },
        comparisons: {
          headVsBase: { deltaMs: 0.1, deltaPct: 0.2, ciLowMs: -1.0, ciHighMs: 1.0 },
          aaControl: { deltaMs: 0.0, deltaPct: 0.0, ciLowMs: -0.8, ciHighMs: 0.8 },
          headVsRelease: { deltaMs: 0.1, deltaPct: 0.2, ciLowMs: -1.0, ciHighMs: 1.0 },
        },
        verdict: 'no change',
        counters: {
          base: { hasCounters: false },
          head: { hasCounters: true },
        },
        counterDiff: [{ key: 'pkg_hardlink', base: null, head: 12, delta: null }],
      },
    ],
  });

  assert.match(md, /abc1234.*deadbeef1234/);
  assert.match(md, /def5678.*deadbeef1234/);
  assert.match(md, /v0\.7\.0.*cafebabe5678/);
  assert.match(md, /identical SHA-256 digests/);
  assert.match(md, /darwin\/arm64, fs=`apfs`/);
  assert.match(md, /Node v24\.0\.0, npm 11\.0\.0/);
  assert.match(md, /1\.10 1\.20 1\.30/);
  assert.match(md, /\| `hook-noop` \| `hook-noop` \| 60\.0 \| 60\.1 \|/);
  assert.match(md, /expected: no-op hook exits before loading hook-main/);
  assert.match(md, /\| `small-warm-store` \| `done` \| 50\.0 \| 48\.0 \|/);
  assert.match(md, /\| `fs_lstat` \| 40 \| 30 \| -10 \|/);
  assert.doesNotMatch(md, /zero_metric/);
  assert.match(md, /Base binary did not emit counters/);
  assert.match(md, /\| `pkg_hardlink` \| n\/a \| 12 \| n\/a \|/);
});

function findLocalBinary() {
  const candidates = [
    process.env.NPM_REFLINK_BIN,
    path.join(REPO_ROOT, 'target/release/npm-reflink'),
    path.join(REPO_ROOT, 'target/debug/npm-reflink'),
  ].filter(Boolean);
  return candidates.find((p) => fs.existsSync(p)) ?? null;
}

test('local smoke run executes 2 interleaved rounds with A/A control and counters', async (t) => {
  const bin = findLocalBinary();
  if (!bin) {
    if (process.env.NPM_REFLINK_BENCH_PR_REQUIRE_SMOKE === '1') {
      assert.fail('NPM_REFLINK_BENCH_PR_REQUIRE_SMOKE=1 but no local npm-reflink binary exists');
    }
    t.skip('no local npm-reflink binary built yet');
    return;
  }

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'bench-pr-smoke-'));
  const jsonOut = path.join(tmp, 'report.json');
  try {
    const report = await runBench({
      headBin: bin,
      headSha: 'smoke-head',
      baseBin: bin,
      baseSha: 'smoke-base',
      releaseBin: null,
      releaseSha: null,
      npmBin: null,
      profiles: [
        'hook-noop',
        'small-warm-store',
        'small-empty-store-warm-cache',
        'small-empty-store-cold-cache',
      ],
      rounds: 2,
      aaControl: true,
      counters: true,
      jsonOut,
      workDir: null,
      keepWorkDir: false,
      seed: 123,
    });

    assert.equal(report.profiles.length, 4);
    const byName = Object.fromEntries(report.profiles.map((p) => [p.name, p]));

    assert.equal(byName['hook-noop'].arms.base.pathStatus, 'hook-noop');
    assert.equal(byName['hook-noop'].arms.head.pathStatus, 'hook-noop');
    assert.equal(byName['hook-noop'].arms.base.timesMs.length, 2);

    const warmProfile = byName['small-warm-store'];
    assert.equal(warmProfile.arms.base.timesMs.length, 2);
    assert.equal(warmProfile.arms.head.timesMs.length, 2);
    assert.equal(warmProfile.arms['base-aa'].timesMs.length, 2);
    assert.equal(warmProfile.arms.base.pathStatus, 'done');
    assert.equal(warmProfile.arms.head.pathStatus, 'done');
    assert.equal(warmProfile.arms.head.storeEntriesBefore, 12);
    assert.equal(warmProfile.arms.head.storeEntriesAfter, 12);
    assert.ok(Number.isFinite(warmProfile.arms.head.summary.median));
    assert.ok(Number.isFinite(warmProfile.comparisons.headVsBase.ciLowMs));
    assert.ok(Number.isFinite(warmProfile.comparisons.aaControl.ciHighMs));

    const hookTotals = warmProfile.counters.head.bySource.hook;
    const fpTotals = warmProfile.counters.head.bySource['fast-path'];
    assert.ok(hookTotals && hookTotals.hook_bundle_bytes > 0, `missing hook counters: ${JSON.stringify(warmProfile.counters.head)}`);
    assert.equal(hookTotals.hook_v8_cache_hit, 0);
    assert.equal(hookTotals.hook_v8_cache_miss, 1);
    assert.ok(fpTotals, `missing fast-path counters: ${JSON.stringify(warmProfile.counters.head)}`);
    assert.equal(fpTotals.store_lookup, fpTotals.store_hit, `warm store should have 0 misses: ${JSON.stringify(fpTotals)}`);
    const materialized =
      (fpTotals.pkg_clonefile || 0) +
      (fpTotals.pkg_reflink || 0) +
      (fpTotals.pkg_hardlink || 0) +
      (fpTotals.pkg_copy || 0);
    assert.equal(materialized, 12, `expected 12 packages materialized, got ${JSON.stringify(fpTotals)}`);
    for (const row of warmProfile.counterDiff) {
      assert.equal(row.delta, 0, `same binary should have 0 delta for ${row.key}: ${JSON.stringify(row)}`);
    }

    const emptyWarm = byName['small-empty-store-warm-cache'];
    assert.equal(emptyWarm.arms.base.pathStatus, 'done');
    assert.equal(emptyWarm.arms.head.pathStatus, 'done');
    assert.equal(emptyWarm.arms.head.storeEntriesBefore, 0);
    assert.equal(emptyWarm.arms.head.storeEntriesAfter, 4);
    assert.equal(emptyWarm.counters.head.bySource.hook.hook_v8_cache_hit, 0);
    assert.equal(emptyWarm.counters.head.bySource.hook.hook_v8_cache_miss, 1);
    const emptyWarmFp = emptyWarm.counters.head.bySource['fast-path'];
    const emptyWarmMisses = (emptyWarmFp.store_lookup || 0) - (emptyWarmFp.store_hit || 0);
    assert.ok(
      emptyWarmMisses >= 4,
      `expected >= 4 empty-store misses before cacache hydration, got ${JSON.stringify(emptyWarmFp)}`,
    );
    const emptyWarmMat =
      (emptyWarmFp.pkg_clonefile || 0) +
      (emptyWarmFp.pkg_reflink || 0) +
      (emptyWarmFp.pkg_hardlink || 0) +
      (emptyWarmFp.pkg_copy || 0);
    assert.equal(emptyWarmMat, 4, `expected 4 packages materialized, got ${JSON.stringify(emptyWarmFp)}`);

    const emptyCold = byName['small-empty-store-cold-cache'];
    assert.equal(emptyCold.arms.base.pathStatus, 'done-after-prefetch');
    assert.equal(emptyCold.arms.head.pathStatus, 'done-after-prefetch');
    assert.equal(emptyCold.arms.head.storeEntriesBefore, 0);
    assert.equal(emptyCold.arms.head.storeEntriesAfter, 4);
    assert.equal(emptyCold.counters.head.bySource.hook.hook_v8_cache_hit, 0);
    assert.equal(emptyCold.counters.head.bySource.hook.hook_v8_cache_miss, 1);
    const emptyColdTotals = emptyCold.counters.head.totals;
    assert.ok(
      (emptyColdTotals.store_lookup || 0) - (emptyColdTotals.store_hit || 0) >= 4,
      `expected >= 4 empty-store misses on cold cache, got ${JSON.stringify(emptyColdTotals)}`,
    );
    assert.ok(
      (emptyColdTotals.native_fetch_tarballs || 0) > 0,
      `expected native_fetch_tarballs > 0 on cold cache, got ${JSON.stringify(emptyColdTotals)}`,
    );
    assert.equal(
      emptyColdTotals.native_fetch_fallback || 0,
      0,
      `expected native_fetch_fallback = 0 on cold cache, got ${JSON.stringify(emptyColdTotals)}`,
    );
    assert.equal(
      emptyCold.counters.head.bySource.hook?.spawn_worker || 0,
      0,
      `expected no worker spawn on cold cache native fetch, got ${JSON.stringify(emptyCold.counters.head)}`,
    );
    assert.equal(
      emptyCold.counters.head.bySource.hook?.spawn_ingest_stream || 0,
      0,
      `expected no ingest-stream spawn on cold cache native fetch, got ${JSON.stringify(emptyCold.counters.head)}`,
    );

    assert.ok(fs.existsSync(jsonOut));
    const saved = JSON.parse(fs.readFileSync(jsonOut, 'utf8'));
    assert.equal(saved.builds.head.sha256, saved.builds.base.sha256);
    const md = formatMarkdownReport(saved);
    assert.match(md, /smoke-head/);
    assert.match(md, /hook-noop/);
    assert.match(md, /small-warm-store/);
    assert.match(md, /small-empty-store-warm-cache/);
    assert.match(md, /small-empty-store-cold-cache/);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
