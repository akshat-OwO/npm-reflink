#!/usr/bin/env node
// Standardized PR micro-benchmark harness for npm-reflink.
//
// Runs completely offline against a local loopback npm registry in isolated
// canonical work directories (isolated HOME, npm cache, Package Store, and
// hook) with randomized interleaved rounds, an A/A control arm (base vs base),
// 95% bootstrap confidence intervals, and deterministic NPM_REFLINK_COUNTERS=1
// diffs.
//
// Usage:
//   node scripts/bench-pr.mjs \
//     --head-bin <path> --head-sha <sha> \
//     --base-bin <path> --base-sha <sha> \
//     [--release-bin <path> --release-sha <sha>] \
//     [--npm-bin <dir>] \
//     [--profile <name|all>] \
//     [--rounds <n>] [--aa-control | --no-aa-control] \
//     [--counters | --no-counters] [--json-out <file>] \
//     [--work-dir <dir>] [--keep-work-dir] [--seed <n>]

import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';

import { makeAppTree } from './bench-app.mjs';
import { generateCase } from './generated-parity/generate.mjs';
import { Registry } from './generated-parity/registry.mjs';

export const COUNTER_PREFIX = '[npm-reflink] counters ';
export const PROFILE_NAMES = [
  'hook-noop',
  'small-warm-store',
  'small-empty-store-warm-cache',
  'small-empty-store-cold-cache',
  'private-files',
  'post-resolve',
  'resolve-peers',
  'resolve-give-up-deep',
  'resolve-give-up-stale',
  'resolve-app-100',
  'resolve-app-300',
  'resolve-app-1000',
  'resolve-give-up-app-100',
  'resolve-give-up-app-300',
  'resolve-give-up-app-1000',
  'resolve-give-up-app-outdated',
  'bundled',
  'shadowed-bundle',
  'scripts',
];
export const PROFILE_ALIASES = {
  'small-first': 'small-warm-store',
};

const DEFAULT_ROUNDS = 7;
const BOOTSTRAP_SAMPLES = 2000;

function usage(message) {
  if (message) {
    console.error(`error: ${message}`);
  }
  console.error(
    [
      'usage: node scripts/bench-pr.mjs \\',
      '  --head-bin <path> --head-sha <sha> \\',
      '  --base-bin <path> --base-sha <sha> \\',
      '  [--release-bin <path> --release-sha <sha>] \\',
      '  [--npm-bin <dir>] \\',
      `  [--profile <${[...PROFILE_NAMES, 'all'].join('|')}>] \\`,
      '  [--rounds <n>] [--aa-control | --no-aa-control] \\',
      '  [--counters | --no-counters] [--json-out <file>] \\',
      '  [--work-dir <dir>] [--keep-work-dir] [--seed <n>]',
    ].join('\n'),
  );
  process.exit(message ? 2 : 0);
}

export function parseArgs(argv) {
  const opts = {
    headBin: null,
    headSha: null,
    baseBin: null,
    baseSha: null,
    releaseBin: null,
    releaseSha: null,
    npmBin: null,
    profiles: [],
    rounds: DEFAULT_ROUNDS,
    aaControl: true,
    counters: true,
    jsonOut: null,
    workDir: null,
    keepWorkDir: false,
    seed: 0x5f3759df,
  };

  const fail = (msg) => {
    const err = new Error(msg);
    err.code = 'INVALID_ARGS';
    throw err;
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const nextValue = () => {
      if (i + 1 >= argv.length) {
        fail(`${arg} requires a value`);
      }
      i += 1;
      return argv[i];
    };
    if (arg === '--head-bin') opts.headBin = nextValue();
    else if (arg === '--head-sha') opts.headSha = nextValue();
    else if (arg === '--base-bin') opts.baseBin = nextValue();
    else if (arg === '--base-sha') opts.baseSha = nextValue();
    else if (arg === '--release-bin') opts.releaseBin = nextValue();
    else if (arg === '--release-sha') opts.releaseSha = nextValue();
    else if (arg === '--npm-bin') opts.npmBin = nextValue();
    else if (arg === '--profile') {
      const raw = nextValue();
      for (const item of raw.split(',').map((s) => s.trim()).filter(Boolean)) {
        if (item === 'all') {
          for (const name of PROFILE_NAMES) {
            if (!opts.profiles.includes(name)) opts.profiles.push(name);
          }
        } else {
          const resolved = PROFILE_ALIASES[item] || item;
          if (PROFILE_NAMES.includes(resolved)) {
            if (!opts.profiles.includes(resolved)) opts.profiles.push(resolved);
          } else {
            fail(
              `unknown profile '${item}'; expected one of ${[...PROFILE_NAMES, 'all'].join(', ')}`,
            );
          }
        }
      }
    } else if (arg === '--rounds') {
      const n = Number.parseInt(nextValue(), 10);
      if (!Number.isInteger(n) || n < 1) {
        fail('--rounds must be a positive integer');
      }
      opts.rounds = n;
    } else if (arg === '--aa-control') {
      opts.aaControl = true;
    } else if (arg === '--no-aa-control') {
      opts.aaControl = false;
    } else if (arg === '--counters') {
      opts.counters = true;
    } else if (arg === '--no-counters') {
      opts.counters = false;
    } else if (arg === '--json-out') {
      opts.jsonOut = nextValue();
    } else if (arg === '--work-dir') {
      opts.workDir = nextValue();
    } else if (arg === '--keep-work-dir') {
      opts.keepWorkDir = true;
    } else if (arg === '--seed') {
      const n = Number.parseInt(nextValue(), 10);
      if (!Number.isFinite(n)) fail('--seed must be an integer');
      opts.seed = n >>> 0;
    } else if (arg === '-h' || arg === '--help') {
      opts.help = true;
      return opts;
    } else {
      fail(`unknown argument '${arg}'`);
    }
  }

  if (opts.profiles.length === 0) {
    opts.profiles = [...PROFILE_NAMES];
  }
  if (!opts.headBin) fail('--head-bin is required');
  if (!opts.headSha) fail('--head-sha is required');
  if (!opts.baseBin) fail('--base-bin is required');
  if (!opts.baseSha) fail('--base-sha is required');
  if (opts.releaseBin && !opts.releaseSha) {
    opts.releaseSha = 'release';
  }
  return opts;
}

// --- Deterministic PRNG & Statistics ------------------------------------------------------------

export function createRng(seed) {
  let state = (seed >>> 0) || 1;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function shuffle(items, rng) {
  const out = items.slice();
  for (let i = out.length - 1; i > 0; i -= 1) {
    const j = Math.floor(rng() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

export function median(values) {
  if (values.length === 0) return Number.NaN;
  const sorted = values.slice().sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function quantile(sorted, p) {
  if (sorted.length === 0) return Number.NaN;
  if (sorted.length === 1) return sorted[0];
  const idx = p * (sorted.length - 1);
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
}

export function summarize(values) {
  if (values.length === 0) {
    return { count: 0, median: Number.NaN, mean: Number.NaN, min: Number.NaN, max: Number.NaN };
  }
  const sorted = values.slice().sort((a, b) => a - b);
  const sum = sorted.reduce((a, b) => a + b, 0);
  return {
    count: sorted.length,
    median: median(sorted),
    mean: sum / sorted.length,
    min: sorted[0],
    max: sorted[sorted.length - 1],
  };
}

/**
 * Paired 95% bootstrap confidence interval for `median(candidate) - median(baseline)`.
 * Resampling round indices together preserves interleaved round pairing.
 */
export function bootstrapMedianDiffCI(candidate, baseline, { samples = BOOTSTRAP_SAMPLES, seed = 1 } = {}) {
  const n = Math.min(candidate.length, baseline.length);
  if (n === 0) {
    return {
      deltaMs: Number.NaN,
      deltaPct: Number.NaN,
      ciLowMs: Number.NaN,
      ciHighMs: Number.NaN,
      ciLowPct: Number.NaN,
      ciHighPct: Number.NaN,
    };
  }
  const candMed = median(candidate.slice(0, n));
  const baseMed = median(baseline.slice(0, n));
  const deltaMs = candMed - baseMed;
  const deltaPct = baseMed > 0 ? (deltaMs / baseMed) * 100 : 0;

  const rng = createRng(seed);
  const diffsMs = new Array(samples);
  const diffsPct = new Array(samples);
  const cSample = new Array(n);
  const bSample = new Array(n);

  for (let s = 0; s < samples; s += 1) {
    for (let i = 0; i < n; i += 1) {
      const idx = Math.floor(rng() * n);
      cSample[i] = candidate[idx];
      bSample[i] = baseline[idx];
    }
    const cm = median(cSample);
    const bm = median(bSample);
    const d = cm - bm;
    diffsMs[s] = d;
    diffsPct[s] = bm > 0 ? (d / bm) * 100 : 0;
  }

  diffsMs.sort((a, b) => a - b);
  diffsPct.sort((a, b) => a - b);

  return {
    deltaMs,
    deltaPct,
    ciLowMs: quantile(diffsMs, 0.025),
    ciHighMs: quantile(diffsMs, 0.975),
    ciLowPct: quantile(diffsPct, 0.025),
    ciHighPct: quantile(diffsPct, 0.975),
  };
}

export function classifyVerdict(comparison, aaComparison = null, paths = null) {
  if (paths) {
    const { base, head } = paths;
    if (base && head && base !== head) {
      return `path mismatch (base=${base}, head=${head})`;
    }
    if (head && (head.startsWith('fallback') || head === 'unknown')) {
      return `fallback (${head})`;
    }
  }
  if (!Number.isFinite(comparison.ciLowMs) || !Number.isFinite(comparison.ciHighMs)) {
    return 'inconclusive';
  }
  const noiseFloorMs =
    aaComparison && Number.isFinite(aaComparison.ciLowMs) && Number.isFinite(aaComparison.ciHighMs)
      ? Math.max(Math.abs(aaComparison.ciLowMs), Math.abs(aaComparison.ciHighMs))
      : 0;
  if (comparison.ciLowMs > 0) {
    return comparison.deltaMs > noiseFloorMs ? 'slower' : 'within A/A noise';
  }
  if (comparison.ciHighMs < 0) {
    return Math.abs(comparison.deltaMs) > noiseFloorMs ? 'faster' : 'within A/A noise';
  }
  return 'no change';
}

export function parsePathStatus(stderr) {
  let finalStatus = null;
  let sawFallback = false;
  let sawPrefetch = false;
  let lastFallbackReason = null;
  for (const line of String(stderr || '').split('\n')) {
    const probeMatch =
      /\[npm-reflink-probe\] hook-loaded=(true|false) main-loaded=(true|false)/.exec(line);
    if (probeMatch) {
      if (probeMatch[1] !== 'true') {
        return 'fallback: hook-not-loaded';
      }
      if (probeMatch[2] === 'true') {
        return 'fallback: hook-main-loaded-on-noop';
      }
      return 'hook-noop';
    }
    const fpMatch =
      /\[npm-reflink\] fast-path status=(\S+)(?:\s+reason=("(?:\\.|[^"])*"|\S+))?/.exec(line);
    if (fpMatch) {
      const status = fpMatch[1];
      if (status === 'done' || status === 'noop') {
        finalStatus = sawFallback
          ? `${status}-after-resolve`
          : sawPrefetch
            ? `${status}-after-prefetch`
            : status;
      } else if (status === 'prefetch') {
        sawPrefetch = true;
      } else if (status === 'fallback') {
        sawFallback = true;
        let reason = fpMatch[2] || 'unknown';
        if (reason.startsWith('"') && reason.endsWith('"')) {
          try {
            reason = JSON.parse(reason);
          } catch {
            reason = reason.slice(1, -1);
          }
        }
        lastFallbackReason = reason.trim();
      }
      continue;
    }
    const hookFallback = /\[npm-reflink\] hook fallback:\s*(.+)/.exec(line);
    if (hookFallback) {
      sawFallback = true;
      lastFallbackReason = hookFallback[1].trim();
    }
  }
  if (finalStatus) return finalStatus;
  if (sawFallback) return `fallback: ${lastFallbackReason || 'unknown'}`;
  return 'unknown';
}

// --- Deterministic Counter Parsing & Diffing ----------------------------------------------------

export function parseCounterLines(stderr) {
  const bySource = {};
  const totals = {};
  let hasCounters = false;
  for (const line of String(stderr || '').split('\n')) {
    if (!line.startsWith(COUNTER_PREFIX)) continue;
    const raw = line.slice(COUNTER_PREFIX.length).trim();
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      continue;
    }
    if (!parsed || typeof parsed !== 'object') continue;
    hasCounters = true;
    const source = typeof parsed.source === 'string' ? parsed.source : 'unknown';
    const bucket = (bySource[source] ??= {});
    for (const [key, value] of Object.entries(parsed)) {
      if (key === 'source' || typeof value !== 'number' || !Number.isFinite(value)) continue;
      bucket[key] = (bucket[key] ?? 0) + value;
      totals[key] = (totals[key] ?? 0) + value;
    }
  }
  return { hasCounters, bySource, totals };
}

function normalizeCounterInput(input) {
  if (!input || typeof input !== 'object') {
    return { hasCounters: false, totals: {} };
  }
  if (typeof input.hasCounters === 'boolean' && input.totals && typeof input.totals === 'object') {
    return { hasCounters: input.hasCounters, totals: input.totals };
  }
  const keys = Object.keys(input);
  return { hasCounters: keys.length > 0, totals: input };
}

export function diffCounters(baseInput, headInput) {
  const baseSide = normalizeCounterInput(baseInput);
  const headSide = normalizeCounterInput(headInput);
  if (!baseSide.hasCounters && !headSide.hasCounters) {
    return [];
  }
  const keys = new Set([...Object.keys(baseSide.totals), ...Object.keys(headSide.totals)]);
  const rows = [];
  for (const key of [...keys].sort()) {
    const base = baseSide.hasCounters ? (baseSide.totals[key] ?? 0) : null;
    const head = headSide.hasCounters ? (headSide.totals[key] ?? 0) : null;
    const delta = base !== null && head !== null ? head - base : null;
    rows.push({ key, base, head, delta });
  }
  return rows;
}

// --- Fixture Profiles ---------------------------------------------------------------------------

function makeLinearChainPackages(prefix, count, extra = () => ({})) {
  const packages = {};
  for (let i = 1; i <= count; i += 1) {
    const name = `${prefix}-pkg-${String(i).padStart(2, '0')}`;
    const deps = {};
    if (i < count) {
      deps[`${prefix}-pkg-${String(i + 1).padStart(2, '0')}`] = '1.0.0';
    }
    packages[name] = {
      '1.0.0': {
        ...(Object.keys(deps).length > 0 ? { dependencies: deps } : {}),
        ...extra(i, name),
      },
    };
  }
  return packages;
}

const pluginsOf = (count) =>
  Object.fromEntries(Array.from({ length: count }, (_, i) => [`plugin-${i}`, '^1.0.0']));

/** A host, and plugins that need it as a peer and have dependencies of their own. */
function makePeerPackages(plugins, dependencies) {
  const packages = { host: { '1.0.0': {}, '1.1.0': {} } };
  for (let i = 0; i < plugins; i += 1) {
    const own = Array.from({ length: dependencies }, (_, j) => `dep-${i}-${j}`);
    for (const name of own) packages[name] = { '1.0.0': {}, '1.2.0': {} };
    packages[`plugin-${i}`] = {
      '1.0.0': {
        dependencies: Object.fromEntries(own.map((name) => [name, '^1.0.0'])),
        peerDependencies: { host: '^1.0.0', ...(i > 0 && { 'plugin-0': '*' }) },
      },
    };
  }
  return packages;
}

function buildProfileFixture(profileName) {
  const name = PROFILE_ALIASES[profileName] || profileName;

  if (name === 'hook-noop') {
    return {
      name: 'hook-noop',
      description: 'No-op `npm --version` with `NODE_OPTIONS` loading `hook.cjs` (isolates loader cost)',
      packages: {},
      rootManifest: null,
      command: ['--version'],
      env: {},
      noProject: true,
      isHookNoop: true,
      freshHomeEachTrial: false,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'small-warm-store') {
    const packages = makeLinearChainPackages('small', 12, (i) =>
      i % 4 === 0 ? { bin: { [`small-cli-${i}`]: 'cli.js' } } : {},
    );
    return {
      name: 'small-warm-store',
      description:
        'Small 12-pkg `npm ci` with warm Package Store, fresh empty `$HOME`, and cold hook startup',
      packages,
      rootManifest: {
        name: 'bench-small-warm-store',
        version: '1.0.0',
        dependencies: { 'small-pkg-01': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: true,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'small-empty-store-warm-cache') {
    const packages = makeLinearChainPackages('ewarm', 4, (i) =>
      i === 4 ? { bin: { 'ewarm-cli': 'cli.js' } } : {},
    );
    return {
      name: 'small-empty-store-warm-cache',
      description:
        'Small 4-pkg `npm ci` with fresh empty Package Store, fresh empty `$HOME`, and cloned warm npm cache',
      packages,
      rootManifest: {
        name: 'bench-small-empty-store-warm-cache',
        version: '1.0.0',
        dependencies: { 'ewarm-pkg-01': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: true,
      freshStoreEachTrial: true,
      freshCacheMode: 'clone-warm',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'small-empty-store-cold-cache') {
    const packages = makeLinearChainPackages('ecold', 4, (i) =>
      i === 4 ? { bin: { 'ecold-cli': 'cli.js' } } : {},
    );
    return {
      name: 'small-empty-store-cold-cache',
      description:
        'Small 4-pkg `npm ci` with fresh empty Package Store, fresh empty `$HOME`, and fresh empty npm cache',
      packages,
      rootManifest: {
        name: 'bench-small-empty-store-cold-cache',
        version: '1.0.0',
        dependencies: { 'ecold-pkg-01': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: true,
      freshStoreEachTrial: true,
      freshCacheMode: 'empty',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'private-files') {
    const packages = makeLinearChainPackages('priv', 28, (i) =>
      i % 5 === 0 ? { bin: { [`priv-cli-${i}`]: 'bin.js' } } : {},
    );
    return {
      name: 'private-files',
      description: '28-pkg `npm ci` with `NPM_REFLINK_HARDLINKS=0` (private files, warm store)',
      packages,
      rootManifest: {
        name: 'bench-private-files',
        version: '1.0.0',
        dependencies: { 'priv-pkg-01': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: { NPM_REFLINK_HARDLINKS: '0' },
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: false,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'post-resolve') {
    const packages = makeLinearChainPackages('res', 18);
    return {
      name: 'post-resolve',
      description: '18-pkg `npm install` without lockfile (post-resolve Fast-Path, warm store)',
      packages,
      rootManifest: {
        name: 'bench-post-resolve',
        version: '1.0.0',
        dependencies: { 'res-pkg-01': '^1.0.0' },
      },
      command: ['install', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: false,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: true,
    };
  }

  const resolving = (packages, dependencies, fields) => ({
    name,
    packages,
    rootManifest: { name: `bench-${name}`, version: '1.0.0', dependencies },
    command: ['install', '--no-audit', '--no-fund'],
    env: {},
    noProject: false,
    isHookNoop: false,
    freshHomeEachTrial: false,
    freshStoreEachTrial: false,
    freshCacheMode: 'reuse',
    removeLockfileEachTrial: true,
    // Longer than any run, so that every round finds the packuments fresh.
    cacheControl: 'public, max-age=86400',
    ...fields,
  });

  if (name === 'shadowed-bundle') {
    const { packages, files } = generateCase(name);
    return resolving(packages, files['package.json'].dependencies, {
      description: 'Warm `npm install` that replaces a shipped copy with the registry version',
    });
  }

  if (name === 'resolve-peers') {
    return resolving(makePeerPackages(6, 12), { host: '^1.0.0', ...pluginsOf(6) }, {
      description: '`npm install` without lockfile, 6 plugins with peers and 12 dependencies each (warm store)',
    });
  }

  if (name === 'resolve-give-up-deep') {
    const count = 300;
    const packages = makeLinearChainPackages('deep', count, (i) =>
      i === count ? { $stale: true } : {},
    );
    return resolving(packages, { 'deep-pkg-01': '1.0.0' }, {
      description: '`npm install` without lockfile, a chain of 300 packages whose last one has a stale packument',
    });
  }

  const resolvedAppOf = /^resolve-app-(\d+)$/.exec(name)?.[1];
  if (resolvedAppOf) {
    const app = makeAppTree('app', Number(resolvedAppOf));
    return resolving(app.packages, app.dependencies, {
      description: `\`npm install\` without lockfile, an application of about ${resolvedAppOf} packages (warm store)`,
    });
  }

  const appOf = /^resolve-give-up-app-(\d+)$/.exec(name)?.[1];
  if (appOf) {
    const app = makeAppTree('app', Number(appOf), { stale: true });
    return resolving(app.packages, app.dependencies, {
      description: `\`npm install\` without lockfile, an application of about ${appOf} packages, one of the last with a stale packument`,
    });
  }

  if (name === 'resolve-give-up-app-outdated') {
    const app = makeAppTree('app', 300);
    const added = makeAppTree('added', 100, { stale: true });
    return resolving({ ...app.packages, ...added.packages }, { ...app.dependencies, ...added.dependencies }, {
      description: '`npm install` with an outdated lockfile of about 300 packages, 100 new ones, one of the last with a stale packument',
      removeLockfileEachTrial: false,
      lockfileDependencies: app.dependencies,
    });
  }

  if (name === 'resolve-give-up-stale') {
    return resolving(makePeerPackages(20, 14), { host: '^1.0.0', ...pluginsOf(20) }, {
      description: '`npm install` without lockfile, about 300 packages whose packuments are all stale',
      cacheControl: 'public, max-age=0',
    });
  }

  if (name === 'bundled') {
    const packages = {
      ...makeLinearChainPackages('reg', 10),
      'leaf-a': { '1.0.0': {} },
      'leaf-b': { '1.0.0': { dependencies: { 'leaf-c': '1.0.0' } } },
      'leaf-c': { '1.0.0': {} },
      'leaf-d': { '1.0.0': { bin: { 'leaf-d': 'cli.js' } } },
      'bundler-pkg': {
        '1.0.0': {
          dependencies: {
            'leaf-a': '1.0.0',
            'leaf-b': '1.0.0',
            'leaf-d': '1.0.0',
            'reg-pkg-01': '1.0.0',
          },
          bundleDependencies: ['leaf-a', 'leaf-b', 'leaf-c', 'leaf-d'],
          $bundled: {
            'leaf-a': '1.0.0',
            'leaf-b': '1.0.0',
            'leaf-c': '1.0.0',
            'leaf-d': '1.0.0',
          },
        },
      },
    };
    return {
      name: 'bundled',
      description: 'Bundled dependencies + regular deps `npm ci` (warm store)',
      packages,
      rootManifest: {
        name: 'bench-bundled',
        version: '1.0.0',
        dependencies: { 'bundler-pkg': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: false,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: false,
    };
  }

  if (name === 'scripts') {
    const packages = {
      ...makeLinearChainPackages('scr', 10),
      'scripted-pkg': {
        '1.0.0': {
          dependencies: { 'scr-pkg-01': '1.0.0' },
          scripts: {
            postinstall: "node -e \"require('fs').writeFileSync('built.txt','ok')\"",
          },
        },
      },
    };
    return {
      name: 'scripts',
      description: '11-pkg `npm ci` with a dependency `postinstall` script (warm store)',
      packages,
      rootManifest: {
        name: 'bench-scripts',
        version: '1.0.0',
        dependencies: { 'scripted-pkg': '1.0.0' },
      },
      command: ['ci', '--no-audit', '--no-fund'],
      env: {},
      noProject: false,
      isHookNoop: false,
      freshHomeEachTrial: false,
      freshStoreEachTrial: false,
      freshCacheMode: 'reuse',
      removeLockfileEachTrial: false,
    };
  }

  throw new Error(`unknown profile '${profileName}'`);
}

// --- Environment & Host Metadata ----------------------------------------------------------------

function fileSha256Prefix(filePath, len = 12) {
  const hash = createHash('sha256');
  hash.update(fs.readFileSync(filePath));
  return hash.digest('hex').slice(0, len);
}

function commandOutput(bin, args, env) {
  try {
    return execFileSync(bin, args, { encoding: 'utf8', env, stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  } catch {
    return 'unknown';
  }
}

function detectFilesystem(dir) {
  try {
    if (process.platform === 'linux') {
      const out = execFileSync('df', ['-T', dir], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
      const lines = out.trim().split('\n');
      const cols = lines[lines.length - 1].trim().split(/\s+/);
      return cols[1] || 'unknown';
    }
    if (process.platform === 'darwin') {
      const dfOut = execFileSync('df', [dir], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
      const dfLines = dfOut.trim().split('\n');
      const dev = dfLines[dfLines.length - 1]?.trim().split(/\s+/)[0];
      if (dev) {
        const mountOut = execFileSync('mount', [], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
        for (const line of mountOut.split('\n')) {
          if (line.startsWith(`${dev} on `)) {
            const match = /\(([^,)]+)/.exec(line);
            if (match?.[1]) return match[1].trim();
          }
        }
      }
      return 'apfs';
    }
  } catch {
    // Fall through to unknown.
  }
  return 'unknown';
}

function makeWritableAndRemove(targetPath) {
  if (!fs.existsSync(targetPath)) return;
  const chmodWalk = (dir) => {
    let stat;
    try {
      stat = fs.lstatSync(dir);
    } catch {
      return;
    }
    if (stat.isSymbolicLink()) return;
    if (stat.isDirectory()) {
      try {
        fs.chmodSync(dir, 0o700);
      } catch {
        // Best-effort.
      }
      let entries = [];
      try {
        entries = fs.readdirSync(dir);
      } catch {
        return;
      }
      for (const name of entries) {
        chmodWalk(path.join(dir, name));
      }
    }
  };
  chmodWalk(targetPath);
  fs.rmSync(targetPath, { recursive: true, force: true });
}

function resolveBinInfo(label, binPath, sha) {
  const abs = fs.realpathSync(binPath);
  return {
    label,
    bin: abs,
    sha,
    sha256: fileSha256Prefix(abs),
    version: commandOutput(abs, ['--version'], process.env),
  };
}

function formatNodeRequire(filePath) {
  return /\s/.test(filePath)
    ? `--require="${filePath.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`
    : `--require=${filePath}`;
}

function makeIsolatedEnv({
  pathVar,
  home,
  tmp,
  cache,
  store,
  npmrc,
  registryUrl,
  hookPath,
  extraRequire = null,
  extraEnv = {},
  counters = false,
  debug = false,
}) {
  const env = {
    PATH: pathVar,
    HOME: home,
    TMPDIR: tmp,
    LANG: 'C.UTF-8',
    npm_config_cache: cache,
    npm_config_userconfig: npmrc,
    npm_config_globalconfig: `${npmrc}-global`,
    npm_config_registry: registryUrl,
    npm_config_update_notifier: 'false',
    npm_config_audit: 'false',
    npm_config_fund: 'false',
    npm_config_progress: 'false',
    NPM_REFLINK_DIR: store,
    ...extraEnv,
  };
  const requires = [hookPath, extraRequire].filter(Boolean).map(formatNodeRequire);
  if (requires.length > 0) {
    env.NODE_OPTIONS = requires.join(' ');
  }
  if (counters) {
    env.NPM_REFLINK_COUNTERS = '1';
  }
  if (debug) {
    env.NPM_REFLINK_DEBUG = '1';
  }
  return env;
}

function runNpm({ npmExe, args, cwd, env, label }) {
  return new Promise((resolve, reject) => {
    const t0 = performance.now();
    const child = spawn(npmExe, args, {
      cwd,
      env,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    });
    let stdout = '';
    let stderr = '';
    let timedOut = false;
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk;
    });
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill('SIGKILL');
    }, 120_000);
    child.once('error', (err) => {
      clearTimeout(timer);
      reject(new Error(`${label} failed to spawn npm: ${err.message}`));
    });
    child.once('close', (code, signal) => {
      clearTimeout(timer);
      const elapsedMs = performance.now() - t0;
      if (timedOut) {
        reject(new Error(`${label} timed out after 120s\nstdout:\n${stdout}\nstderr:\n${stderr}`));
        return;
      }
      if (code !== 0) {
        reject(
          new Error(
            `${label} exited with ${signal ? `signal ${signal}` : `status ${code}`}\nstdout:\n${stdout}\nstderr:\n${stderr}`,
          ),
        );
        return;
      }
      resolve({ elapsedMs, stdout, stderr });
    });
  });
}

function prepareHookForArm(armBin, armHome, pathVar) {
  const res = spawnSync(armBin, ['hook', 'path'], {
    encoding: 'utf8',
    env: {
      PATH: pathVar,
      HOME: armHome,
      TMPDIR: armHome,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (res.error || res.status !== 0) {
    throw new Error(
      `failed to prepare hook for ${armBin}: ${res.error?.message || res.stderr || res.status}`,
    );
  }
  return fs.realpathSync(res.stdout.trim());
}

// --- Markdown Formatting ------------------------------------------------------------------------

function fmtMs(value) {
  return Number.isFinite(value) ? value.toFixed(1) : 'n/a';
}

function fmtDelta(comp) {
  if (!comp || !Number.isFinite(comp.deltaMs)) return 'n/a';
  const sign = comp.deltaMs >= 0 ? '+' : '';
  const pctSign = comp.deltaPct >= 0 ? '+' : '';
  return `${sign}${comp.deltaMs.toFixed(1)} ms (${pctSign}${comp.deltaPct.toFixed(1)}%) [${comp.ciLowMs >= 0 ? '+' : ''}${comp.ciLowMs.toFixed(1)}, ${comp.ciHighMs >= 0 ? '+' : ''}${comp.ciHighMs.toFixed(1)}]`;
}

export function formatMarkdownReport(report) {
  const lines = [];
  lines.push('## npm-reflink PR Micro-Benchmark Report');
  lines.push('');
  lines.push('### Metadata');
  lines.push('');
  lines.push(`- **head**: \`${report.builds.head.sha}\` (sha256 \`${report.builds.head.sha256}\`, ${report.builds.head.version})`);
  lines.push(`- **base**: \`${report.builds.base.sha}\` (sha256 \`${report.builds.base.sha256}\`, ${report.builds.base.version})`);
  if (report.builds.release) {
    lines.push(
      `- **release**: \`${report.builds.release.sha}\` (sha256 \`${report.builds.release.sha256}\`, ${report.builds.release.version})`,
    );
  }
  if (report.builds.head.sha256 === report.builds.base.sha256) {
    lines.push('- **WARNING**: `head` and `base` binaries have identical SHA-256 digests.');
  }
  lines.push(
    `- **Host**: ${report.host.platform}/${report.host.arch}, fs=\`${report.host.filesystem}\`, ${report.host.cpu} (${report.host.cores} cores)`,
  );
  lines.push(`- **Tools**: Node ${report.host.nodeVersion}, npm ${report.host.npmVersion}`);
  lines.push(
    `- **Load avg (1m/5m/15m)**: start \`${report.host.loadStart.map((v) => v.toFixed(2)).join(' ')}\` -> end \`${report.host.loadEnd.map((v) => v.toFixed(2)).join(' ')}\``,
  );
  lines.push(`- **Config**: ${report.config.rounds} interleaved rounds/profile, A/A control=${report.config.aaControl ? 'on' : 'off'}, counters=${report.config.counters ? 'on' : 'off'}`);
  lines.push('');

  lines.push('### Latency (medians & 95% paired bootstrap CI)');
  lines.push('');
  const hasRelease = Boolean(report.builds.release);
  const hasAA = Boolean(report.config.aaControl);
  const hasPaths = report.profiles.some((p) => p.arms?.base?.pathStatus || p.arms?.head?.pathStatus);
  const headers = ['Profile'];
  if (hasPaths) headers.push('Path');
  headers.push('Base (ms)', 'Head (ms)', 'Head vs Base (95% CI)');
  if (hasAA) headers.push('A/A control (95% CI)');
  if (hasRelease) headers.push('Head vs Release (95% CI)');
  headers.push('Verdict');
  lines.push(`| ${headers.join(' | ')} |`);
  lines.push(
    `| ${headers
      .map((h) => (h === 'Profile' || h === 'Path' || h === 'Verdict' ? '---' : '---:'))
      .join(' | ')} |`,
  );

  for (const profile of report.profiles) {
    const row = [`\`${profile.name}\``];
    if (hasPaths) {
      const basePath = profile.arms?.base?.pathStatus || 'unknown';
      const headPath = profile.arms?.head?.pathStatus || 'unknown';
      row.push(basePath === headPath ? `\`${headPath}\`` : `\`base=${basePath}, head=${headPath}\``);
    }
    row.push(
      fmtMs(profile.arms.base.summary.median),
      fmtMs(profile.arms.head.summary.median),
      fmtDelta(profile.comparisons.headVsBase),
    );
    if (hasAA) row.push(fmtDelta(profile.comparisons.aaControl));
    if (hasRelease) row.push(fmtDelta(profile.comparisons.headVsRelease));
    row.push(profile.verdict);
    lines.push(`| ${row.join(' | ')} |`);
  }

  if (report.config.counters) {
    lines.push('');
    lines.push('### Deterministic Work Counters (`NPM_REFLINK_COUNTERS=1`)');
    lines.push('');
    for (const profile of report.profiles) {
      lines.push(`#### \`${profile.name}\``);
      lines.push('');
      const rows = (profile.counterDiff || []).filter(
        (r) => (r.base ?? 0) !== 0 || (r.head ?? 0) !== 0,
      );
      if (rows.length === 0) {
        if (profile.arms?.head?.pathStatus === 'hook-noop') {
          lines.push('_No counters emitted (expected: no-op hook exits before loading hook-main)._');
        } else {
          lines.push('_No counters emitted (neither binary supports `NPM_REFLINK_COUNTERS=1`)._');
        }
        lines.push('');
        continue;
      }
      const baseMissing = profile.counters?.base?.hasCounters === false || rows.every((r) => r.base === null);
      const headMissing = profile.counters?.head?.hasCounters === false || rows.every((r) => r.head === null);
      if (baseMissing) {
        lines.push('_Base binary did not emit counters; base counts and deltas are `n/a`._');
        lines.push('');
      } else if (headMissing) {
        lines.push('_Head binary did not emit counters; head counts and deltas are `n/a`._');
        lines.push('');
      }
      lines.push('| Counter | Base | Head | Delta |');
      lines.push('| --- | ---: | ---: | ---: |');
      for (const r of rows) {
        const baseStr = r.base === null ? 'n/a' : String(r.base);
        const headStr = r.head === null ? 'n/a' : String(r.head);
        const deltaStr =
          r.delta === null
            ? 'n/a'
            : r.delta === 0
              ? '0'
              : `${r.delta > 0 ? '+' : ''}${r.delta}`;
        lines.push(`| \`${r.key}\` | ${baseStr} | ${headStr} | ${deltaStr} |`);
      }
      lines.push('');
    }
  }

  return `${lines.join('\n').trimEnd()}\n`;
}

export function countStoreEntries(storeDir) {
  if (!storeDir || !fs.existsSync(storeDir)) return 0;
  const entryKinds = new Set(['packages', 'writable-packages', 'entries', 'writable-entries']);
  let count = 0;
  for (const ver of fs.readdirSync(storeDir, { withFileTypes: true })) {
    if (!ver.isDirectory() || !/^v\d+$/.test(ver.name)) continue;
    const verDir = path.join(storeDir, ver.name);
    for (const kind of fs.readdirSync(verDir, { withFileTypes: true })) {
      if (!kind.isDirectory() || !entryKinds.has(kind.name)) continue;
      const kindDir = path.join(verDir, kind.name);
      for (const shard of fs.readdirSync(kindDir, { withFileTypes: true })) {
        if (!shard.isDirectory() || !/^[0-9a-f]{2}$/i.test(shard.name)) continue;
        const shardDir = path.join(kindDir, shard.name);
        for (const entry of fs.readdirSync(shardDir, { withFileTypes: true })) {
          if (entry.isDirectory() && !entry.name.startsWith('.tmp-')) {
            count += 1;
          }
        }
      }
    }
  }
  return count;
}

function prepareTrialContext({ arm, fixture, suffix, cacheTemplate, pathVar }) {
  const toClean = [];
  let home = arm.home;
  let hookPath = arm.hookPath;
  if (fixture.freshHomeEachTrial) {
    home = path.join(arm.armDir, `home-${suffix}`);
    makeWritableAndRemove(home);
    fs.mkdirSync(home, { recursive: true });
    hookPath = prepareHookForArm(arm.spec.build.bin, home, pathVar);
    toClean.push(home);
  }
  let store = arm.store;
  if (fixture.freshStoreEachTrial) {
    store = path.join(arm.armDir, `store-${suffix}`);
    makeWritableAndRemove(store);
    fs.mkdirSync(store, { recursive: true });
    toClean.push(store);
  }
  let cache = arm.cache;
  if (fixture.freshCacheMode === 'clone-warm') {
    cache = path.join(arm.armDir, `cache-${suffix}`);
    makeWritableAndRemove(cache);
    fs.cpSync(cacheTemplate, cache, { recursive: true });
    toClean.push(cache);
  } else if (fixture.freshCacheMode === 'empty') {
    cache = path.join(arm.armDir, `cache-${suffix}`);
    makeWritableAndRemove(cache);
    fs.mkdirSync(cache, { recursive: true });
    toClean.push(cache);
  }
  return {
    home,
    hookPath,
    store,
    cache,
    cleanup() {
      for (const dir of toClean) {
        makeWritableAndRemove(dir);
      }
    },
  };
}

// --- Runner -------------------------------------------------------------------------------------

export async function runBench(opts) {
  const ownedWorkDir = !opts.workDir;
  const rawWorkDir = opts.workDir
    ? (fs.mkdirSync(opts.workDir, { recursive: true }), opts.workDir)
    : fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-bench-pr-'));
  const workDir = fs.realpathSync(rawWorkDir);

  const npmBinDir = opts.npmBin ? fs.realpathSync(opts.npmBin) : null;
  const pathVar = [npmBinDir, path.dirname(process.execPath), process.env.PATH]
    .filter(Boolean)
    .join(path.delimiter);
  const npmExe = npmBinDir ? path.join(npmBinDir, process.platform === 'win32' ? 'npm.cmd' : 'npm') : 'npm';

  const builds = {
    head: resolveBinInfo('head', opts.headBin, opts.headSha),
    base: resolveBinInfo('base', opts.baseBin, opts.baseSha),
    ...(opts.releaseBin ? { release: resolveBinInfo('release', opts.releaseBin, opts.releaseSha) } : {}),
  };

  const loadStart = os.loadavg();
  const npmVersion = commandOutput(npmExe, ['--version'], { ...process.env, PATH: pathVar });
  const cpus = os.cpus();
  const filesystem = detectFilesystem(workDir);

  const registry = new Registry();
  await registry.start();

  try {
    const tmpDir = path.join(workDir, 'tmp');
    const npmrc = path.join(workDir, 'empty-npmrc');
    fs.mkdirSync(tmpDir, { recursive: true });
    fs.writeFileSync(npmrc, '');

    const armSpecs = [
      { id: 'base', build: builds.base },
      { id: 'head', build: builds.head },
      ...(opts.aaControl ? [{ id: 'base-aa', build: builds.base }] : []),
      ...(builds.release ? [{ id: 'release', build: builds.release }] : []),
    ];

    const rng = createRng(opts.seed);
    const profileResults = [];

    for (const rawProfileName of opts.profiles) {
      const fixture = buildProfileFixture(rawProfileName);
      const profileName = fixture.name;
      if (!fixture.noProject) {
        registry.serve({
          packages: fixture.packages,
          publicTarballs: false,
          cacheControl: fixture.cacheControl,
        });
      }

      const profileDir = path.join(workDir, `profile-${profileName}`);
      // Clear any previous run's template/lockfile/stores when reusing --work-dir so stale
      // loopback registry URLs from an earlier port never survive across runs.
      makeWritableAndRemove(profileDir);
      fs.mkdirSync(profileDir, { recursive: true });

      let lockfileText = null;
      let manifestText = null;
      let cacheTemplate = null;
      let hookProbePath = null;

      if (fixture.isHookNoop) {
        hookProbePath = path.join(profileDir, 'hook-probe.cjs');
        fs.writeFileSync(
          hookProbePath,
          [
            "'use strict';",
            "const fs = require('node:fs');",
            'const p = fs.realpathSync(process.env.NPM_REFLINK_PROBE_HOOK);',
            'const loaded = Object.prototype.hasOwnProperty.call(require.cache, p);',
            'const mainLoaded = Object.keys(require.cache).some((k) => /[\\\\/]hook-main-[^\\\\/]+\\.cjs$/.test(k));',
            'process.stderr.write(`[npm-reflink-probe] hook-loaded=${loaded} main-loaded=${mainLoaded}\\n`);',
            '',
          ].join('\n'),
        );
      }

      if (!fixture.noProject) {
        // Generate canonical package-lock.json once with plain npm (unless profile is lockfile-free).
        const templateDir = path.join(profileDir, 'template');
        fs.mkdirSync(templateDir, { recursive: true });
        fs.writeFileSync(
          path.join(templateDir, 'package.json'),
          `${JSON.stringify(
            { ...fixture.rootManifest, ...(fixture.lockfileDependencies && { dependencies: fixture.lockfileDependencies }) },
            null,
            2,
          )}\n`,
        );
        if (!fixture.removeLockfileEachTrial) {
          const genHome = path.join(profileDir, 'gen-home');
          const genCache = path.join(profileDir, 'gen-cache');
          fs.mkdirSync(genHome, { recursive: true });
          await runNpm({
            npmExe,
            args: ['install', '--package-lock-only', '--no-audit', '--no-fund'],
            cwd: templateDir,
            env: makeIsolatedEnv({
              pathVar,
              home: genHome,
              tmp: tmpDir,
              cache: genCache,
              store: path.join(profileDir, 'gen-store'),
              npmrc,
              registryUrl: registry.url,
            }),
            label: `${profileName}:lockgen`,
          });
        }
        lockfileText = fixture.removeLockfileEachTrial
          ? null
          : fs.readFileSync(path.join(templateDir, 'package-lock.json'), 'utf8');
        manifestText = fixture.lockfileDependencies
          ? `${JSON.stringify(fixture.rootManifest, null, 2)}\n`
          : fs.readFileSync(path.join(templateDir, 'package.json'), 'utf8');

        if (fixture.freshCacheMode === 'clone-warm') {
          cacheTemplate = path.join(profileDir, 'cache-template');
          const seedProj = path.join(profileDir, 'cache-seed-project');
          const seedHome = path.join(profileDir, 'cache-seed-home');
          fs.mkdirSync(cacheTemplate, { recursive: true });
          fs.mkdirSync(seedProj, { recursive: true });
          fs.mkdirSync(seedHome, { recursive: true });
          fs.writeFileSync(path.join(seedProj, 'package.json'), manifestText);
          if (lockfileText !== null) {
            fs.writeFileSync(path.join(seedProj, 'package-lock.json'), lockfileText);
          }
          await runNpm({
            npmExe,
            args: fixture.command,
            cwd: seedProj,
            env: makeIsolatedEnv({
              pathVar,
              home: seedHome,
              tmp: tmpDir,
              cache: cacheTemplate,
              store: path.join(profileDir, 'cache-seed-store'),
              npmrc,
              registryUrl: registry.url,
            }),
            label: `${profileName}:cache-seed`,
          });
          makeWritableAndRemove(seedProj);
          makeWritableAndRemove(seedHome);
        }
      }

      // Prepare each arm's isolated store, npm cache, hook, and warm up once.
      const arms = {};
      for (const spec of armSpecs) {
        const armDir = path.join(profileDir, `arm-${spec.id}`);
        const home = path.join(armDir, 'home');
        const cache = path.join(armDir, 'cache');
        const store = path.join(armDir, 'store');
        const proj = path.join(armDir, 'project');
        fs.mkdirSync(home, { recursive: true });
        fs.mkdirSync(proj, { recursive: true });

        const hookPath = prepareHookForArm(spec.build.bin, home, pathVar);

        const resetProject = () => {
          if (fixture.noProject) return;
          makeWritableAndRemove(path.join(proj, 'node_modules'));
          fs.writeFileSync(path.join(proj, 'package.json'), manifestText);
          if (lockfileText !== null) {
            fs.writeFileSync(path.join(proj, 'package-lock.json'), lockfileText);
          } else {
            fs.rmSync(path.join(proj, 'package-lock.json'), { force: true });
          }
        };

        const arm = {
          spec,
          armDir,
          home,
          cache,
          store,
          proj,
          hookPath,
          resetProject,
          timesMs: [],
        };

        // Warm-up pass populates warm stores/caches (or warms OS binary pages for fresh-store profiles).
        resetProject();
        const warmupTrial = prepareTrialContext({
          arm,
          fixture,
          suffix: 'warmup',
          cacheTemplate,
          pathVar,
        });
        try {
          await runNpm({
            npmExe,
            args: fixture.command,
            cwd: proj,
            env: makeIsolatedEnv({
              pathVar,
              home: warmupTrial.home,
              tmp: tmpDir,
              cache: warmupTrial.cache,
              store: warmupTrial.store,
              npmrc,
              registryUrl: registry.url,
              hookPath: warmupTrial.hookPath,
              extraEnv: fixture.env,
            }),
            label: `${profileName}:${spec.id}:warmup`,
          });
        } finally {
          warmupTrial.cleanup();
        }

        arms[spec.id] = arm;
      }

      // Randomized interleaved timed rounds with NPM_REFLINK_COUNTERS unset.
      for (let round = 0; round < opts.rounds; round += 1) {
        const order = shuffle(armSpecs.map((s) => s.id), rng);
        for (const armId of order) {
          const arm = arms[armId];
          arm.resetProject();
          const trial = prepareTrialContext({
            arm,
            fixture,
            suffix: `r${round}`,
            cacheTemplate,
            pathVar,
          });
          try {
            const { elapsedMs } = await runNpm({
              npmExe,
              args: fixture.command,
              cwd: arm.proj,
              env: makeIsolatedEnv({
                pathVar,
                home: trial.home,
                tmp: tmpDir,
                cache: trial.cache,
                store: trial.store,
                npmrc,
                registryUrl: registry.url,
                hookPath: trial.hookPath,
                extraEnv: fixture.env,
                counters: false,
              }),
              label: `${profileName}:${armId}:r${round}`,
            });
            arm.timesMs.push(elapsedMs);
          } finally {
            trial.cleanup();
          }
        }
      }

      // Separate untimed diagnostic pass (verifies each arm took the expected path).
      for (const spec of armSpecs) {
        if (spec.id === 'base-aa') continue;
        const arm = arms[spec.id];
        arm.resetProject();
        const trial = prepareTrialContext({
          arm,
          fixture,
          suffix: 'diag',
          cacheTemplate,
          pathVar,
        });
        try {
          if (!fixture.noProject) {
            arm.storeEntriesBefore = countStoreEntries(trial.store);
          }
          const diagExtraEnv = fixture.isHookNoop
            ? { ...fixture.env, NPM_REFLINK_PROBE_HOOK: trial.hookPath }
            : fixture.env;
          const { stdout, stderr } = await runNpm({
            npmExe,
            args: fixture.command,
            cwd: arm.proj,
            env: makeIsolatedEnv({
              pathVar,
              home: trial.home,
              tmp: tmpDir,
              cache: trial.cache,
              store: trial.store,
              npmrc,
              registryUrl: registry.url,
              hookPath: trial.hookPath,
              extraRequire: fixture.isHookNoop ? hookProbePath : null,
              extraEnv: diagExtraEnv,
              counters: false,
              debug: !fixture.isHookNoop,
            }),
            label: `${profileName}:${spec.id}:diag`,
          });
          if (!fixture.noProject) {
            arm.storeEntriesAfter = countStoreEntries(trial.store);
          }
          const status = parsePathStatus(stderr);
          arm.pathStatus =
            fixture.isHookNoop && status === 'hook-noop' && stdout.trim() !== npmVersion
              ? 'fallback: unexpected-noop-output'
              : status;
        } finally {
          trial.cleanup();
        }
      }

      // Separate deterministic counter pass (never mixed into timed rounds).
      const counters = {};
      if (opts.counters) {
        for (const armId of ['base', 'head']) {
          const arm = arms[armId];
          arm.resetProject();
          const trial = prepareTrialContext({
            arm,
            fixture,
            suffix: 'counters',
            cacheTemplate,
            pathVar,
          });
          try {
            const { stderr } = await runNpm({
              npmExe,
              args: fixture.command,
              cwd: arm.proj,
              env: makeIsolatedEnv({
                pathVar,
                home: trial.home,
                tmp: tmpDir,
                cache: trial.cache,
                store: trial.store,
                npmrc,
                registryUrl: registry.url,
                hookPath: trial.hookPath,
                extraEnv: fixture.env,
                counters: true,
              }),
              label: `${profileName}:${armId}:counters`,
            });
            counters[armId] = parseCounterLines(stderr);
          } finally {
            trial.cleanup();
          }
        }
      }

      const headVsBase = bootstrapMedianDiffCI(arms.head.timesMs, arms.base.timesMs, {
        seed: opts.seed ^ profileResults.length,
      });
      const aaControl = opts.aaControl
        ? bootstrapMedianDiffCI(arms['base-aa'].timesMs, arms.base.timesMs, {
            seed: (opts.seed + 17) ^ profileResults.length,
          })
        : null;
      const headVsRelease = builds.release
        ? bootstrapMedianDiffCI(arms.head.timesMs, arms.release.timesMs, {
            seed: (opts.seed + 31) ^ profileResults.length,
          })
        : null;

      const armsReport = {};
      for (const [id, arm] of Object.entries(arms)) {
        armsReport[id] = {
          timesMs: arm.timesMs,
          summary: summarize(arm.timesMs),
          ...(arm.pathStatus ? { pathStatus: arm.pathStatus } : {}),
          ...(typeof arm.storeEntriesBefore === 'number'
            ? { storeEntriesBefore: arm.storeEntriesBefore }
            : {}),
          ...(typeof arm.storeEntriesAfter === 'number'
            ? { storeEntriesAfter: arm.storeEntriesAfter }
            : {}),
        };
      }

      profileResults.push({
        name: profileName,
        description: fixture.description,
        arms: armsReport,
        comparisons: {
          headVsBase,
          ...(aaControl ? { aaControl } : {}),
          ...(headVsRelease ? { headVsRelease } : {}),
        },
        verdict: classifyVerdict(headVsBase, aaControl, {
          base: arms.base.pathStatus,
          head: arms.head.pathStatus,
        }),
        ...(opts.counters
          ? {
              counters,
              counterDiff: diffCounters(counters.base, counters.head),
            }
          : {}),
      });
    }

    const report = {
      schemaVersion: 1,
      timestamp: new Date().toISOString(),
      builds,
      host: {
        platform: process.platform,
        arch: process.arch,
        filesystem,
        cpu: cpus[0]?.model || 'unknown',
        cores: cpus.length,
        nodeVersion: process.version,
        npmVersion,
        loadStart,
        loadEnd: os.loadavg(),
      },
      config: {
        profiles: opts.profiles,
        rounds: opts.rounds,
        aaControl: opts.aaControl,
        counters: opts.counters,
        seed: opts.seed,
      },
      profiles: profileResults,
    };

    if (opts.jsonOut) {
      fs.mkdirSync(path.dirname(path.resolve(opts.jsonOut)), { recursive: true });
      fs.writeFileSync(opts.jsonOut, `${JSON.stringify(report, null, 2)}\n`);
    }

    return report;
  } finally {
    await registry.stop();
    if (ownedWorkDir && !opts.keepWorkDir) {
      makeWritableAndRemove(workDir);
    }
  }
}

const isMain =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    usage(err.message);
  }
  if (opts.help) {
    usage();
  }
  const report = await runBench(opts);
  process.stdout.write(formatMarkdownReport(report));
}
