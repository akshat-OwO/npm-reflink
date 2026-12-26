# Replacing Arborist with a Custom Dependency Resolver

When `package.json` and `package-lock.json` are out of sync, or no lockfile exists, `npm install` lets npm's Arborist resolve the dependency graph (with the Packument Index and Resolution Prefetch), hands the resolved tree to the Fast-Path Install (#162), and lets Arborist save `package-lock.json`. Resolving installs the post-resolve Fast-Path doesn't handle (such as `npm install <pkg>`, `npm update`, or added/replaced packages with install scripts) still reify through Arborist with the Extract Hook, with #160 skipping Arborist's discarded `loadActual` walk on eligible `install-strategy=linked` installs. This project does not replace Arborist with its own dependency resolver in Rust to close the remaining gap to `pnpm` or `bun`.

## Why this is out of scope

After the Packument Index landed ([ADR 0006](../docs/adr/0006-serve-cached-packuments-from-the-packument-index.md), #98), warm `update` installs (`npm install --ignore-scripts --no-audit --no-fund` after adding 8 exact dependencies to `microsoft/TypeScript` @ `050880ce59e3`) are already 2.5× to 4.4× faster than plain npm across every supported filesystem (`scripts/bench.sh --registry mirror --repo typescript --scenario update`, 5 runs, warmup=1, 50 ms RTT / 200 Mbit/s, npm 11.21.3, pnpm 12.26.0, bun 1.4.5, commit `5f39744`):

| Filesystem | Plain `npm install` | `npm install` + npm-reflink | vs plain npm | `pnpm` | `bun` |
| --- | ---: | ---: | ---: | ---: | ---: |
| macOS APFS (Apple M5, Node 26) | 0.778 ± 0.065 s | 0.307 ± 0.004 s | 2.53× faster | 0.207 ± 0.006 s | 0.118 ± 0.006 s |
| Linux Btrfs (Lima VM, Node 24) | 1.133 ± 0.035 s | 0.270 ± 0.007 s | 4.20× faster | 0.110 ± 0.004 s | 0.037 ± 0.002 s |
| Linux XFS `reflink=1` (Lima VM, Node 24) | 1.127 ± 0.023 s | 0.259 ± 0.014 s | 4.35× faster | 0.112 ± 0.008 s | 0.020 ± 0.005 s |
| Linux ext4 (Lima VM, Node 24) | 1.099 ± 0.009 s | 0.266 ± 0.021 s | 4.13× faster | 0.117 ± 0.005 s | 0.024 ± 0.005 s |

Single-run `npm --timing` + `NPM_REFLINK_DEBUG=1` profiles (19/19 Packument Index hits, 21/21 Extract Hook store hits) show that Materialization is not the bottleneck on Linux and cannot be compressed further on APFS:

| Phase | macOS APFS | Linux Btrfs | Linux XFS | Linux ext4 |
| --- | ---: | ---: | ---: | ---: |
| Node + npm startup and module load | ~118 ms | ~90 ms | ~89 ms | ~83 ms |
| `idealTree:init` (load lockfile) | 27 ms | 35 ms | 49 ms | 32 ms |
| `idealTree:buildDeps` (resolve new deps) | 45 ms | 57 ms | 42 ms | 56 ms |
| `reify:unpack` (21 packages from store) | 72 ms | 38 ms | 21 ms | 24 ms |
| `reify:save` (lockfile + Hidden Lockfile) | 14 ms | 17 ms | 16 ms | 17 ms |

On APFS, `reify:unpack` is bound by APFS serializing directory `clonefile(2)` calls in the kernel (`date-fns`'s 5,326 files stall concurrent clones); `bun` hits the same limit. On Linux, `reify:unpack` is already 21–38 ms. Across all four filesystems, Node/npm startup plus Arborist's lockfile read/resolve/write alone (~195–210 ms) already meets or exceeds `pnpm`'s entire install time.

On large repositories (`gutenberg`), #146 showed that Arborist's `reify` step—not resolution alone—drove the multi-second gap on warm `update` installs. #160 (skipping Arborist's discarded `loadActual` walk on `install-strategy=linked`) and #162 (in-place linked updates and post-`buildIdealTree` Fast-Path handoff) addressed that Materialization and reify cost while keeping Arborist for dependency resolution and `package-lock.json` generation. What remains is Node/npm startup and Arborist's lockfile read, resolution, and save.

Closing that gap would require skipping Arborist and implementing dependency resolution and lockfile generation in Rust. Reproducing Arborist's hoisting (`placeDep`), peer-dependency resolution and conflicts, overrides, workspaces, dependency flag computation, HTTP cache freshness semantics ([ADR 0002](../docs/adr/0002-delegate-network-fetches-to-npm.md)), and exact `package-lock.json` v3 output across npm 10, 11, and 12 carries too much drift risk against **Parity with npm**. The project's priority is correctness, bug fixes, and beating plain npm in every scenario rather than racing `pnpm`/`bun` by reimplementing Arborist.

## What was added since

[ADR 0018](../docs/adr/0018-resolve-simple-projects-without-arborist.md) adds the strictly scoped design this note asked for: the In-Process Resolver resolves projects without overrides, workspaces, bundles or non-registry dependencies, only while every packument is fresh in npm's cache. It resolves peer dependencies by Arborist's own rules, and leaves every project where npm would report `ERESOLVE`, as an error or a warning, to npm. Everything else still goes to Arborist, and widening that set stays out of scope unless a proposal brings byte-for-byte `package-lock.json` evidence for the added case on every npm version it covers. npm 10, and npm 11 before 11.11.0, always go to Arborist.

## Prior requests

- #97: "Warm update installs: the gap to pnpm is npm startup, Arborist and APFS clones"
- #146: "`npm install` with an out-of-date lockfile falls back to npm and trails pnpm by seconds on large repos" (reify and Materialization gap addressed in #160 and #162 without replacing Arborist)
