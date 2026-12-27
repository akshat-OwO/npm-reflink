# Measuring performance

`docs/benchmarks.md` documents the harness (`scripts/bench.sh`, `scripts/bench-ab.sh`) and where each filesystem runs. This file covers how to make a speed claim that holds. Prefer extending the harness over writing a one-off driver: it already isolates caches, canonicalizes paths, and records tool versions and load.

## Cover every filesystem

Materialization uses `clonefile` on APFS, `FICLONE` on btrfs and xfs, and hardlinks on ext4, so a change that is flat on APFS can matter on Linux, and the reverse. A speed claim needs APFS and Linux btrfs, xfs and ext4.

- The Lima VM (`scripts/sandbox.sh`) is one per machine, `npm-reflink-dev`, bound to the checkout that created it. Run `limactl list` first. If another task's VM exists, wait for it or ask the user; deleting it destroys that task's run.
- The VM and its three 8 GiB disks use several GB. Check free space first (`df -h ~`) and tell the user if it is short.

## Measure cold every time

Every performance change reports the cold rows (`cold`, `cold-nolock`) next to the row it improves. Time cold installs with `scripts/bench.sh --registry mirror`: on the live registry, network stalls swing single cold runs by 3 to 4 times, which hides any real difference.

## Compare branch and main fairly

- For a before-and-after against a release, use `scripts/bench-ab.sh`. It times both builds in one interleaved pass (`bench.sh --build ... --interleave`).
- To compare a pull request with `main` and the latest release on every filesystem without a quiet machine of your own, run the `Benchmark` workflow with the PR's head commit as `commit` (`gh workflow run benchmark.yml -f commit=<sha>`). Trust its build-against-build verdicts, not its absolute times: hosted runners are shared. `docs/benchmarks.md` explains how it judges.
- For a smaller comparison you drive yourself, build both binaries in release mode, give each its own Package Store and npm cache on the same filesystem, and interleave runs of the two, alternating which goes first. Machine state drifts between sessions, so two sessions of the same binary can differ by more than the effect being measured.
- Report the spread (standard deviation or a confidence interval). A difference inside the spread is no change, not a win.
- Before trusting an npm-reflink row, read its path log: it must show `fast-path status=done` (or `noop` for `repeat`). A row that fell back measures npm's normal path.

## PR micro-benchmarks (`scripts/bench-pr.mjs` & `pr-bench.yml`)

Use `scripts/bench-pr.mjs` instead of writing throwaway timing scripts for small-install or hot-path PRs. It runs completely offline against a local loopback registry in isolated canonical directories (`HOME`, `npm_config_cache`, `NPM_REFLINK_DIR`, hook), executes randomized interleaved rounds with an **A/A control** (`base` vs `base` in an independent store/cache), computes medians and 95% paired bootstrap confidence intervals, and stamps exact commit SHAs, binary SHA-256 prefixes, OS/FS, Node/npm versions, and load averages into a ready-to-paste Markdown table.

```bash
node scripts/bench-pr.mjs \
  --head-bin ./target/release/npm-reflink --head-sha "$(git rev-parse --short HEAD)" \
  --base-bin /path/to/base/npm-reflink --base-sha "$(git rev-parse --short origin/main)" \
  --profile all --rounds 7 --aa-control --counters --json-out /tmp/pr-bench.json
```

Available `--profile` values:

- `hook-noop`: no-op `npm --version` with `NODE_OPTIONS` loading `hook.cjs` (verifies `hook.cjs` ran without loading `hook-main`, isolating loader parse/startup cost).
- `small-warm-store` (alias `small-first`): small 12-package `npm ci` with a **warm** Package Store and npm cache, plus a fresh empty `$HOME` (cold hook V8 cache) on every trial.
- `small-empty-store-warm-cache`: small 4-package `npm ci` with a fresh **empty** Package Store and empty `$HOME` on every trial, plus a pre-warmed `npm_config_cache` cloned cleanly per trial.
- `small-empty-store-cold-cache`: small 4-package `npm ci` with a fresh **empty** Package Store, empty `$HOME`, and empty `npm_config_cache` on every trial (downloads from the local loopback registry via prefetch).
- `private-files`: 28-package `npm ci` with `NPM_REFLINK_HARDLINKS=0` (warm store).
- `post-resolve`: 18-package `npm install` without a lockfile (post-resolve Fast-Path, warm store).
- `bundled`: bundled dependencies plus regular dependencies (`npm ci`, warm store).
- `scripts`: `npm ci` with a dependency `postinstall` script (warm store).
- `resolve-peers`: `npm install` without a lockfile, with plugins that share peers and every packument fresh, so the In-Process Resolver does it.
- `resolve-give-up-deep`: the same with a chain of 300 packages whose last one has a stale packument, so the In-Process Resolver reads the whole chain before it leaves the project to npm.
- `resolve-give-up-stale`: about 300 packages whose packuments are all stale, the usual reason for the resolver to leave a project to npm.
- `resolve-app-100`, `-300`, `-1000`: an application-like tree of that many packages with every packument fresh, which the In-Process Resolver installs.
- `resolve-give-up-app-100`, `-300`, `-1000`: such a tree where one of the last packages has a stale packument, so the In-Process Resolver leaves it to npm late.
- `resolve-give-up-app-outdated`: the same with an outdated lockfile of 300 packages and 100 new ones.
- `all`: runs every profile above.

To run the same comparison on GitHub Actions Linux (ext4) and/or macOS (APFS) runners:

```bash
gh workflow run pr-bench.yml -f head=<sha-or-branch> -f base=main -f profile=all -f rounds=7
```

Pass `-f include_release=true` to add the latest published release as a third arm. Results are printed to `$GITHUB_STEP_SUMMARY` and uploaded as `pr-bench-<platform>` artifacts.

## Deterministic work counters (`NPM_REFLINK_COUNTERS=1`)

When a 3–4 ms delta is hard to separate from machine noise, set `NPM_REFLINK_COUNTERS=1` to emit deterministic syscall, materialization, hook, and helper-process spawn counts as single-line JSON on stderr at process exit:

```text
[npm-reflink] counters {"source":"fast-path","fs_lstat":...,"fs_stat":...,"fs_readdir":...,"store_lookup":...,"store_hit":...,"kept_pkg_check":...,"pkg_clonefile":...,"pkg_reflink":...,"pkg_hardlink":...,"pkg_copy":...,"file_reflink":...,"file_hardlink":...,"file_copy":...,"spawn_check_entries":...,"spawn_reap_trash":...,"spawn_node_version":...,"native_fetch_tarballs":...,"native_fetch_fallback":...,"stage4_resolve":...,"stage4_hit":...}
[npm-reflink] counters {"source":"hook","hook_bundle_bytes":...,"hook_v8_cache_bytes":...,"hook_v8_cache_hit":...,"hook_v8_cache_miss":...,"hook_compiled":...,"spawn_fast_path":...,"spawn_worker":...,"spawn_ingest_stream":...,"spawn_reap_trash":...,"spawn_relink_bins":...,"spawn_rollback_publication":...,"spawn_run_scripts":...}
[npm-reflink] counters {"source":"run-scripts","lifecycle_scripts_ran":...}
```

- When `NPM_REFLINK_COUNTERS` is unset, recording is gated by a single relaxed `AtomicBool` load (and one env check in `hook/loader.cjs`) and emits nothing on stderr.
- `stage4_resolve` counts attempts of the [In-Process Resolver](../how-it-works.md#in-process-resolver), and `stage4_hit` the installs it finished without npm. An attempt without a hit was left to Arborist, or was the first of two starts and only offered to download the missing tarballs.
- Never set `NPM_REFLINK_COUNTERS=1` during timed latency rounds. `scripts/bench-pr.mjs --counters` runs all timed rounds with `NPM_REFLINK_COUNTERS` unset and then performs a separate dedicated counter pass to diff `base` vs `head`.
- `spawn_run_scripts` counts the starts of `npm-reflink run-scripts`, and `lifecycle_scripts_ran` the scripts it ran. Both stay 0 when the Build Cache serves every script or npm's lifecycle code runs them. The `scripts` profile of `bench-pr.mjs` is such a case: its store is warm, so no script runs in the timed rounds.
- Current coverage gaps on `main`: private-file isolation walks/copies (`fast_path::own_files`, `Materializer::copy_private`), APFS bulk build-cache listing (`build_cache::bulk` via `getattrlistbulk`), and JS-side saved-npm-answer file checks (`confirm.cjs`/`npm-answer.cjs`) are not yet included in `fs_*`, `kept_pkg_check`, or `file_copy` (their `spawn_fast_path`/`spawn_worker` spawns remain counted).

## Keep the machine quiet

Nothing else heavy runs while timing: no `cargo build` or `cargo test`, no second benchmark, no subagent fetching web pages. Background load skews the timings, and the benchmark's own load can make a concurrent test run fail. `bench.sh` records the load average at the start and end; check it.

## Compare against current tools

- Use the latest published pnpm, bun and npm (`npm view pnpm version`), and record each version with the results. Use the same versions on every machine of a run.
- Check claims about other package managers, such as their implementation language or caching, against their current source, not memory. Both change between releases.
- Give every tool an isolated cache. pnpm without `--cache-dir` keeps registry data in `~/Library/Caches/pnpm`, and its cold runs then aren't cold.
- On macOS, pass canonical paths (`pwd -P`) for work directories and caches. `/tmp` is a symlink to `/private/tmp`, and npm's Arborist mishandles a cache reached through a symlink.
