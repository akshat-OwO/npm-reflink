# Sandboxes and benchmarks

This document describes the Lima Linux testing sandbox (`sandbox/lima/npm-reflink.yaml`, `scripts/sandbox.sh`), the `hyperfine` benchmark harness (`scripts/bench.sh`), and where the results go.

## Lima Linux sandbox

`sandbox/lima/npm-reflink.yaml` defines an Ubuntu 24.04 (`aarch64`, `vmType: vz`) Lima VM for testing `npm-reflink` on Linux filesystems from an Apple Silicon Mac.

### Layout and disk lifecycle

- **Repository mount:** The host repository is mounted read-only at `/workspace` over `virtiofs`. Cargo compiles into a VM-local `CARGO_TARGET_DIR` (`$HOME/.cache/npm-reflink-target`) so Linux build artifacts never touch the macOS worktree. The instance keeps the mount of the checkout that created it, so `sandbox.sh` refuses to reuse it from another clone or git worktree; run `scripts/sandbox.sh down` first.
- **Extra filesystem disks:** `scripts/sandbox.sh up` creates three 8 GiB sparse raw Lima disks (`limactl disk create --size 8GiB --format raw`) named `npm-reflink-dev-btrfs`, `npm-reflink-dev-xfs`, and `npm-reflink-dev-ext4`. On first boot the guest formats them as `btrfs`, `xfs` (`-m reflink=1`), and `ext4`, mounts them at `/mnt/btrfs`, `/mnt/xfs`, and `/mnt/ext4`, and records them in `/etc/fstab` by filesystem label (`reflink-btr`, `reflink-xfs`, `reflink-ext`).
- **Clean teardown:** Using dedicated Lima `additionalDisks` keeps all sandbox state under Lima's managed disk directory. `scripts/sandbox.sh down` stops and deletes only the fixed `npm-reflink-dev` instance and those three disks, leaving no running VMs, no leftover disks, and no files inside the repo.
- **Provisioned tools:**
  - Rust toolchain matching `rust-toolchain.toml` (`1.99.1`, `rustfmt`, `clippy`)
  - Node 24 LTS installed via `nvm`
  - `npm` 10, 11, and `latest` installed into `/opt/npm-reflink/npm-{10,11,latest}` with `/usr/local/bin/npm-{10,11,latest}` wrappers
  - `pnpm` (latest major), `bun`, `hyperfine`, `btrfs-progs`, `xfsprogs`, `e2fsprogs`

### Commands

```bash
# Create the 3 extra disks (if missing), boot npm-reflink-dev, and verify probes
scripts/sandbox.sh up

# Run `cargo test --workspace` (with npm@latest path parity) plus the
# npm-reflink-fs matrix on /mnt/btrfs (reflink), /mnt/xfs (reflink),
# and /mnt/ext4 (hardlink), each paired with a distinct cross-device EXDEV mount
scripts/sandbox.sh test

# Open an interactive login shell in /workspace, or run a single command
scripts/sandbox.sh shell
scripts/sandbox.sh shell -- rustc --version

# Stop and delete npm-reflink-dev and its 3 extra disks
scripts/sandbox.sh down
```

## Benchmark harness (`scripts/bench.sh`)

`scripts/bench.sh` runs `hyperfine` benchmarks on real repositories. `typescript` and `gutenberg` are pinned to the same commits as the vendored lockfile fixtures in `crates/npm-reflink-core/tests/fixtures/README.md`:

| Repo key | Upstream repository | Pinned commit | Lockfile packages | Fast-Path status |
| --- | --- | --- | ---: | --- |
| `t3` | `oven-sh/bun`, directory `bench/install` | `1f134a132c3bd62135ca14b5f4e2ed1697615332` | 241 (generated) | Eligible |
| `typescript` | `microsoft/TypeScript` | `050880ce59e30b356b686bd3144efe24f875ebc8` (`v6.0.3`) | 395 | Eligible (root `overrides` `"typescript@*": "$typescript"` verified against the locked tree) |
| `gutenberg` | `WordPress/gutenberg` | `b57a0d1f92ff5e7de75be1d371f0870da903b3a2` | 3,413 | Eligible on an npm with the modern isolated layout (`install-strategy = "linked"` in `.npmrc`); falls back on npm 10 and older npm 11 |
| `vscode` | `microsoft/vscode` | `661626d0e72f97806550790a98fb87116c9db825` (`1.148.0`) | 1,471 (generated) | Eligible (`legacy-peer-deps=true` verified against the locked tree) |

VS Code moved to pnpm in `1.146.0` and ships no `package-lock.json`. For `vscode`, the harness removes `pnpm-lock.yaml`, `pnpm-workspace.yaml` and `.pnpmfile.mjs` from each worktree. It generates a `package-lock.json` once per scratch directory with `npm install --package-lock-only` (with `allow-remote=all`: npm 12 otherwise refuses the tarball URL it reads a registry package's bundled dependencies from in that mode; timed runs keep npm's defaults) and gives every tool that lockfile, so all six install the same tree of the root `package.json`. That tree is npm's resolution on the day the lockfile was generated, not VS Code's pnpm tree, and pnpm-only settings (overrides, patches, `packageExtensions`) do not apply. The tree has peer conflicts that VS Code's pnpm settings ignore, so each worktree gets an `.npmrc` with `legacy-peer-deps=true`, the setting VS Code's own `.npmrc` carried until `1.145.0`.

`t3` is the create-t3-app project that [bun.sh](https://bun.sh/) benchmarks installs with, so its numbers compare with bun's own. It is a directory inside the `oven-sh/bun` repository, so the harness downloads its six files at the pinned commit and commits them into a local repository with a fixed author and date. It ships only `bun.lock`, so the harness generates a `package-lock.json` for it the same way it does for `vscode`, and bun migrates that lockfile like the other repos.

### Methodology

- **Scratch directory:** All shallow clones, temporary `git worktree` checkouts, isolated tool caches/stores, and `hyperfine` JSON outputs live outside the repository under `--work-dir` (default: `/tmp/npm-reflink-bench`, or `NPM_REFLINK_BENCH_DIR`; `/mnt/<fs>/npm-reflink-bench` when run via `--lima`). Relative `--work-dir` paths are resolved against the current directory. `bench.sh` writes a `.npm-reflink-bench` marker into the scratch directory, refuses to use an existing non-empty directory without it, and `--clean` only deletes a directory that has it. Run `scripts/bench.sh --clean` (or `scripts/bench.sh --lima --clean`) to remove the scratch directory.
- **Same-filesystem stores:** Each tool's cache or store (`npm_config_cache`, `pnpm --store-dir`, `BUN_INSTALL_CACHE_DIR`) is placed inside `--work-dir` on the same mount as the worktrees so copy-on-write clones and hardlinks exercise the filesystem under test without polluting the user's home caches.
- **Scenarios:** each one is a state of the cache or store, the lockfile, and `node_modules`, after pnpm's and bun's benchmarks.

  | Scenario | Cache or store | Lockfile | `node_modules` | Real-world case |
  | --- | --- | --- | --- | --- |
  | `cold` | empty | yes | no | CI without a cache |
  | `cold-nolock` | empty | no | no | a new project, or CI without a cache or lockfile |
  | `warm-worktree` | warm | yes | no | a fresh clone or worktree on a developer machine |
  | `warm-nolock` | warm | no | no | adding dependencies, or deleting the lockfile to update everything |
  | `repeat` | warm | yes | yes | running install again when nothing changed |
  | `update` | warm | out of date | yes | adding dependencies to an installed project |

  Each timed run gets a fresh `git worktree add --detach`. The -nolock scenarios delete `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml`, `bun.lock`, `bun.lockb` and `yarn.lock` from it first, and `npm ci` refuses to run without a lockfile, so `npm-ci` and `npm-reflink` skip them. They keep their own cache per tool (`caches/<repo>/<tool>-nolock`), and `warm-nolock` warms it with one install without a lockfile, so the cache holds the packuments a resolving install reads. npm's registry responses allow 300 seconds of caching, so a `warm-nolock` run starts with packuments npm may have to revalidate, as on a developer machine.

  `update` follows pnpm's "updated dependencies" case. Before each timed run, the harness installs a fresh worktree with its lockfile, then adds eight standalone packages at exact versions (`UPDATE_DEPENDENCIES` in `bench.sh`) to `package.json`. pnpm's own list pins React 15 and Babel 6, whose peer dependencies conflict with these repos. The timed install must resolve them, update the lockfile, and add them to the existing `node_modules`. `npm ci` fails when `package.json` and the lockfile disagree, so `npm-ci` and `npm-reflink` skip it. For `npm-reflink-install` the Fast-Path Install falls back, because the lockfile is out of date, and npm installs with the Extract Hook. The path log shows that.
- **Tools:**
  - `npm-ci`: `npm ci --ignore-scripts --no-audit --no-fund`
  - `npm-install`: `npm install --ignore-scripts --no-audit --no-fund`
  - `pnpm`: `pnpm install --frozen-lockfile --ignore-scripts --store-dir <dir> --cache-dir <dir>` using a `pnpm-lock.yaml` generated once via `pnpm import` (disposable `pnpm` worktrees strip `packageManager` / `devEngines.packageManager` from `package.json` so `pnpm` does not reject repos pinned to `npm`). The -nolock scenarios pass `--no-frozen-lockfile`. `--cache-dir` keeps pnpm's packument cache and lockfile verification state in the tool's cache directory, so a `cold` reset clears them. Without it they go to the user's cache directory and stay warm across samples.
  - `bun`: `bun install --ignore-scripts` starting from `package-lock.json` (`bun` migrates `package-lock.json` on fresh worktrees).
  - `npm-reflink`: `npm ci --ignore-scripts --no-audit --no-fund` with `NODE_OPTIONS=--require <hook>`. The binary is `--npm-reflink-bin`, `$NPM_REFLINK_BENCH_BIN`, or the release build in `${CARGO_TARGET_DIR:-target}/release/npm-reflink` (build it with `cargo build --release -p npm-reflink-cli`; inside the Lima VM, build it there). The harness writes the hook with `npm-reflink hook path` under a scratch `HOME`, and puts the Package Store (`NPM_REFLINK_DIR`) and npm cache in the tool's cache directory, so the real `~/.npm-reflink` is never touched. Before the `warm-worktree` timings it installs one worktree with `NPM_REFLINK_DEBUG=1` and prints whether the hook took the Fast-Path Install or fell back, to `results/<repo>-<scenario>-<tool>-path.log`. After the `repeat` timings it does the same in the timed worktree, so the probe adds no untimed install before the first sample. After the `warm-nolock` timings it installs one more worktree without lockfiles, as each timed run starts, and warns when that install didn't take the post-resolve Fast-Path (`post-resolve fast-path: status=done`). After the `cold` timings it runs one more cold install the same way, from an empty cache and Package Store, (the cold timeline probe, below).
  - `npm-reflink-install`: `npm install --ignore-scripts --no-audit --no-fund` with the hook, set up like `npm-reflink`, with its own Package Store and npm cache. It gets the same debug runs as `npm-reflink`. In `repeat` the Fast-Path Install compares `node_modules` against the Hidden Lockfile, and when the two match it exits without changing the tree. The one exception is a `.bin` link that npm's own repeat install re-points, which it re-points the same way. Its debug line then reads `fast-path status=noop`. Only then does the row measure a no-op: when the repo is ineligible for the Fast-Path Install (`gutenberg` on npm 10 and older npm 11, with `install-strategy=linked`), the row measures npm's own `npm install` with the Extract Hook. Check the `repeat` path log before comparing.
- **Why there are two npm-reflink tools:** `npm ci` deletes and rebuilds `node_modules` on every run, so in `repeat` the `npm-reflink` row measures a full rebuild. `pnpm install` and `bun install` exit early when `node_modules` is already current. `npm-reflink-install` is the matching no-op for npm-reflink, so compare `repeat` against that row when its path log shows `fast-path status=noop`. In `cold` and `warm-worktree`, both npm-reflink tools start without `node_modules` and do the same work.
- **Materialization timings:** For a fresh tree, look for `[npm-reflink] materialize` in the debug path log. Confirm `post-resolve fast-path: status=done` for `warm-nolock`. The `parents`, `packages` and `symlinks` fields report elapsed time summed across depth levels. `packages` measures the parallel batch once, including the wait for workers. On APFS, `parents` and `symlinks` also run on up to 4 threads and are measured the same way; other filesystems create them on one thread. Setup and task planning account for the rest of `materialize`. The separate `bin_links` phase splits into `bin_mark` and `bin_link`. `bin_link` checks each distinct bin target once, then creates the `.bin` directories and links and fixes each target's mode and line ending, on up to 4 threads on APFS and on one thread elsewhere. `hidden_lockfile` splits into `install_scripts`, `hidden_format` and `hidden_write`. `install_scripts` decides `hasInstallScript` for each package of a linked install from the Package Store's install-script record, reading `package.json` only for entries the record doesn't list yet. `hidden_format` builds the Hidden Lockfile, and `hidden_write` writes the staged file.
- **Several builds in one pass (`--build <label>=<path>`):** each `--build` adds an npm-reflink build. The hooked tools then run once per build, each with its own hook, Package Store and npm cache, and their rows, caches, worktrees and path logs are named `<tool>@<label>`, such as `npm-reflink-install@main`. `--build-commit <label>=<sha>` gives the commit of a binary outside a git checkout of it. Without `--build`, the one build from `--npm-reflink-bin` keeps the plain tool names. Every build records its own mirror entries for its Resolution Prefetch guesses (family `npm-reflink@<label>`).
- **Cold timeline:** after a tool's `cold` timings, the harness runs one more cold install of it, untimed, from an empty cache. With `--registry mirror`, the mirror records each response of that install into `results/<repo>-cold-<tool>-timeline.ndjson`: when the request arrived, when its first and last body bytes left, its size and its connection. The report's "Cold timeline" table shows, per tool, when the first request arrived and the last byte left, how long the install ran after that, how much of the download window the emulated link sent nothing, and the mean number of requests in flight. For the hooked tools, the probe's `NPM_REFLINK_DEBUG=1` log (`results/<repo>-cold-<tool>-path.log`) also shows whether the cold runs take the Fast-Path Install, and its `timeline` lines (epoch milliseconds) mark when the Fast-Path Prefetch started, when its last download arrived and reached the Package Store, and when the final Fast-Path run started and ended. A second table splits npm-reflink's time after the last byte into those steps. The probe adds one cold install per tool and repo to a run.
- **Interleaved rounds (`--interleave`):** without it, each tool gets one hyperfine call with all its runs, one tool after another, so a change on the machine between two tools' turns, such as a noisy neighbor or a busy disk, shows up as a difference between them. With it, each scenario runs in rounds: every round times every tool and build once, in a new random order, and the rounds of each one are merged into one hyperfine JSON file. `--runs` and `--cold-runs` set the number of rounds, and the warmup runs only in the first round. Untimed setup (warming caches, path probes, seeding `repeat`) runs for all of them before the first round.
- **Disk as the run goes (`--prune`):** runs the -nolock scenarios first and deletes their caches after them, then deletes each repo's clone, worktrees and caches once its disk use is measured. The registry mirror, lockfiles and results stay. The run then needs room for the largest repo's caches, not for every repo's.
- **Preparing once (`--prepare-only`):** clones each repo, generates its lockfiles and, with `--registry mirror`, records the mirror for every selected tool and build, then stops without timing. A later run in the same `--work-dir`, or in a copy of its `npm-locks`, `pnpm-locks` and `registry` directories, reuses them, so separate machines install the same trees from the same packuments.
- **Worktree normalization:** Every worktree has `packageManager`, `volta` and `devEngines.packageManager` removed from `package.json`, and `.nvmrc` and `.node-version` deleted, so toolchain shims (corepack, volta, version managers) run the Node and npm under test. Relative release-age cooldowns (`min-release-age` / `minimum-release-age` in `.npmrc`, `minimumReleaseAge` in `pnpm-workspace.yaml` and `bunfig.toml`) are stripped too, so mirror replay does not drift with wall-clock time between recording and timed runs. `bench.sh` exits if `npm --version` differs inside a worktree.
- **Clean environment:** `bench.sh` unsets `NODE_OPTIONS` and the `NPM_REFLINK*` variables at startup, so the npm, pnpm and bun baselines never load a hook from a shell set up by `npm-reflink enable`, and npm-reflink runs load only the scratch hook (its path quoted inside `NODE_OPTIONS`, so a `--work-dir` with spaces works).
- **Config isolation:** No run reads the user's configuration. npm and pnpm get empty user and global npmrc files (`npm_config_userconfig`, `npm_config_globalconfig`), pnpm reads its global rc from an empty `XDG_CONFIG_HOME` with `pnpm_config_minimum_release_age=0` (disabling pnpm's built-in 24-hour release-age default), and bun runs with an empty `HOME`, because it reads `~/.npmrc` and `~/.bunfig.toml` and has no setting to move them. If bun does not start with an empty `HOME` (a toolchain shim may need it), `bench.sh` warns and keeps the real one. npm's update check is off (`npm_config_update_notifier=false`), so it never queries the registry during a run, and inherited `npm_config_min_release_age` / `npm_config_before` variables are cleared. All of this lives under `<work-dir>/isolation`.
- **Registry (`--registry live|mirror`):** `live`, the default, installs from `registry.npmjs.org`, so `cold` and the -nolock scenarios include whatever the network does during the run. `mirror` replays a local copy of every registry response instead, over an emulated link, after [pnpm's benchmark registry](https://github.com/pnpm/benchmarks):
  1. Lockfiles are still generated from the live registry.
  2. `scripts/bench-registry.mjs` records, once per scratch directory, every response the selected tools fetch: one cold install per tool family (npm, pnpm, bun) with the lockfile, and one without it when a -nolock scenario runs. npm-reflink fetches through npm's pacote, so the npm installs cover its lockfile installs. Without a lockfile, its [Resolution Prefetch](how-it-works.md#resolution-prefetch) may download versions npm doesn't install, so `npm-reflink-install` records its own -nolock and `update` installs, with `NPM_REFLINK_RESOLVE_PREFETCH_DRAIN=1` so that the walk and every download it queued finish before npm goes on. For `warm-nolock`, each hooked build then installs again with the populated cache and a fresh worktree. This records speculative requests that only appear with a warm cache. Markers in `<work-dir>/registry/recorded` keep later runs from recording again, so every run replays the same packuments. Delete `<work-dir>/registry` to record afresh.
  3. The timed runs install from the mirror on `127.0.0.1:<--registry-port>` (default 48731). Every new connection waits one round trip before its first request, every response waits one round trip before its first byte (`--rtt-ms`, default 50), and all responses share one bandwidth cap (`--bandwidth-mbit`, default 200), so a tool gains nothing by opening more connections. The mirror speaks plain HTTP, so there is no TLS handshake.
  4. The harness rewrites each worktree's `package-lock.json` so its tarball URLs point at the mirror, as a team that installs through a registry mirror commits them. Otherwise npm would rewrite each URL itself (`replace-registry-host`), which sends npm-reflink's Fast-Path to npm, and bun would fetch from `registry.npmjs.org`. npm gets the mirror as `npm_config_registry`, pnpm as `--registry`, and bun as `BUN_CONFIG_REGISTRY`.
  5. A request the mirror never recorded gets a 404 and a line in `<work-dir>/registry/misses.log`, and `bench.sh` rejects that scenario's timing for that tool: npm skips an optional package it can't fetch and still exits 0, so the run may have installed less than the others. It renames the hyperfine JSON to `*.rejected.json`, leaves the row out of the summary, and exits 1 after the suite. Every request is logged in `access.log`.

     In CI, a `warm-nolock` miss can trigger one retry before the harness rejects the row. Between attempts, the harness downloads only missing tarballs whose URL and SHA-512 match the recorded package metadata. It discards all tools’ timings and caches for that scenario and repeats the comparison against the local mirror. A metadata miss, failed verification or second miss still fails the benchmark. Local runs keep strict offline replay by default.
- **Statistics and metadata:** the summary table reports hyperfine's mean, standard deviation, median, minimum and maximum, and the peak resident memory of the largest process (hyperfine 2 and later; `n/a` before). `results/run-meta.json` records the start and finish time, the host (OS, CPU, cores, memory, filesystem), the free disk at the start, the version of every tool, every npm-reflink build (`builds`: label, version, commit, and whether its checkout had changes, taken from the git checkout that holds the binary; set `NPM_REFLINK_BENCH_COMMIT` or `--build-commit` for a binary from elsewhere, such as a release download; `scripts/bench-ab.sh` takes `NPM_REFLINK_BENCH_BASELINE_COMMIT` for its baseline), whether the run was interleaved, the registry mode and link settings, and the load average at the start and the end. The top-level `npmReflinkCommit` names the first build. On Linux, `cpuStealPercent` is the share of CPU time the hypervisor took from the machine during the run: on a shared host, more than a few percent means the timings carry other tenants' load. On GitHub Actions, `host.ci` names the runner image.
- **Read-only store cleanup:** Store Entries can be read-only (everywhere except macOS APFS), so the `cold` reset and `--clean` restore owner write permission before deleting.
- **Disk usage per worktree (`du` vs `df` delta):** For each tool with a warm cache/store on the target mount, the harness creates a fresh worktree, runs `sync` (plus `btrfs filesystem sync` on Btrfs), records `df -Pk` used blocks, installs `node_modules`, syncs again, and compares `du -sk node_modules` (logical tree size) against the actual `df -Pk` allocated block delta. Copy-on-write clones (`clonefile`, `FICLONE`) and hardlinks report the full logical size in `du`, while the `df` delta captures the actual new blocks allocated per worktree.

### Usage

```bash
# Quick host pass (typescript only; cold=1, warm-worktree=2, repeat=2, warmup=0)
scripts/bench.sh --quick

# Full host pass (t3 + typescript + gutenberg + vscode, all six scenarios;
# cold=3, warm=5, repeat=5, warmup=1)
scripts/bench.sh

# Replay a recorded registry over a 50 ms, 200 Mbit/s link instead of the live registry
scripts/bench.sh --registry mirror
scripts/bench.sh --registry mirror --rtt-ms 100 --bandwidth-mbit 50

# Only the scenarios without a lockfile
scripts/bench.sh --repo t3 --scenario cold-nolock

# Run inside the running npm-reflink-dev Lima VM across /mnt/btrfs, /mnt/xfs, /mnt/ext4
scripts/bench.sh --lima --quick

# Target a single repo or Lima mount
scripts/bench.sh --repo gutenberg --quick
scripts/bench.sh --repo vscode --quick
scripts/bench.sh --lima --mount /mnt/xfs --quick

# Time three npm-reflink builds against npm, pnpm and bun in interleaved rounds,
# deleting each repo's caches when it is done
scripts/bench.sh --registry mirror --interleave --prune \
  --build main=/tmp/main/npm-reflink --build release=/tmp/v0.4.0/npm-reflink \
  --build-commit release=<sha>

# Clean up scratch clones, worktrees, and caches
scripts/bench.sh --clean
scripts/bench.sh --lima --clean
```

### Git dependency suite (`--repo git-deps`)

`scripts/bench.sh --repo git-deps` runs `scripts/bench-git-deps.mjs` instead of the hyperfine suite. It compares `npm ci`, `npm ci` with a baseline npm-reflink build (`--baseline-bin`, for example a release build of `main`), and `npm ci` with the build under test (`--npm-reflink-bin`) on a project with Git dependencies. It is not part of `--repo all`.

- **Project:** the registry packages of `scripts/bench-fixtures/git-deps` (a pinned lockfile of about 1,300 packages) plus five Git dependencies from local repositories: two `github:` shorthands, whose host tarballs a stub serves from `git archive` after two round trips, and three `git+file:` repositories that pacote clones. One hosted dependency builds with esbuild in `prepare`, and one cloned dependency builds with TypeScript.
- **Registry:** the suite records its own mirror (`scripts/bench-registry.mjs`) with each tool's cold install and with a debug run of each build per scenario, then replays it over the `--rtt-ms` and `--bandwidth-mbit` link. A request the mirror never recorded fails the suite.
- **Scenarios:** `cold` (empty npm cache, empty Package Store, no Git Memo); `registry-bump` (installed once, then 20 registry packages removed from the Package Store and the npm cache before each run); `git-bump` (installed once, then each run moves the TypeScript dependency to a new commit). `--scenario` picks one.
- **Rounds:** `--runs` rounds (default 8). Each round runs every scenario once per tool, in random tool order.
- **Scratch directory:** `<work-dir>/git-deps`. The script marks it with `.npm-reflink-bench-git-deps` and refuses an existing non-empty directory without the marker, because each run deletes what the previous one left there.
- **Result:** `benchmarks/benchmark_<YYYY-MM-DD>_<HHMM>_git-deps.md` and `.json`, with each build's Fast-Path decisions from the debug runs. The suite exits 1 when, in some scenario, the build under test has a higher median than the baseline and the two ranges do not overlap.

```bash
scripts/bench.sh --repo git-deps --runs 12 \
  --npm-reflink-bin target/release/npm-reflink --baseline-bin /tmp/main/release/npm-reflink
```

## Release benchmarks

### On GitHub Actions (`.github/workflows/benchmark.yml`)

The `Benchmark` workflow runs on demand (**Actions → Benchmark → Run workflow**, or `gh workflow run benchmark.yml`) on GitHub's free hosted runners. It times npm, pnpm, bun and npm-reflink at `main`, at the latest release and, when the `commit` input names one, at that commit too, such as a pull request's head. The other inputs pick the project, the scenario, the filesystems, the number of sample jobs per filesystem and project (default 3) and the node, npm, pnpm and bun versions. A full run is 48 bench jobs: 4 filesystems × 4 projects × 3 samples. The free plan runs 5 macOS jobs at a time, so it takes about 6 hours.

| Job | Runs on | Does |
| --- | --- | --- |
| `resolve` | Linux | Resolves `main`, the latest release tag and the commit to SHAs, and the node, npm, pnpm and bun inputs to exact versions that every job then installs, and builds the job matrices. |
| `build` | one per OS | Builds `main` and the commit in release mode, and downloads the release archive and checks its checksum. |
| `lockfiles` | Linux | Generates the lockfiles once from the live registry (`bench.sh --prepare-only --registry live`). |
| `prepare` | one per OS | Records the registry mirror with every tool and build (`bench.sh --prepare-only --registry mirror`). Each OS records its own, since npm, pnpm and bun fetch platform-specific optional packages. |
| `bench` | filesystem × project × sample | Frees disk, mounts the filesystem, and runs `scripts/bench-ci/run-sample.sh`: `bench.sh --registry mirror --interleave --prune` for its project. First it waits, up to 15 minutes, for the 1-minute load average to drop to the core count: a macOS runner can start at a load of 30 on 3 cores. One job per project keeps each under GitHub's 6-hour job limit: on the 3-core macOS runner, `gutenberg` alone takes about 3 hours and all four projects take more than 6. The matrix lists the longest projects first, so they start first when runners are scarce. |
| `report` | Linux | Runs `scripts/bench-aggregate.mjs` and `scripts/bench-report.mjs` over every sample, writes the verdicts and the report's tables to the job summary, and uploads the `benchmark-report` artifact. |

| Filesystem | Runner | Work directory |
| --- | --- | --- |
| APFS | `macos-latest` (Apple Silicon) | the runner's disk |
| ext4 | `ubuntu-latest` | the runner's ext4 disk with the most free space, `/` or `/mnt` |
| Btrfs, XFS (`reflink=1`) | `ubuntu-latest` | a loop device (direct I/O when the kernel allows it) on a sparse image on that disk, sized to its free space |

Disk: `scripts/bench-ci/free-disk.sh` runs before anything is timed. On Linux it deletes preinstalled toolchains the benchmark never uses (.NET, Android, Haskell, CodeQL, Java) and Docker images. On macOS it deletes Android, extra Xcode versions and simulator runtimes one at a time, only until enough is free, because deleting on APFS is slow. The job fails at that point when less than 40 GiB (35 GiB on APFS) is free, instead of halfway through a run. `--prune` then deletes each repo's caches before the next repo starts.

How to read the results:

- **Builds against each other.** Every sample job timed all builds in the same rounds on one machine, so a build-against-build comparison within a job is fair even on a shared runner. `verdicts.md` judges each case per job with the report's test (mean more than 3% higher and the ranges of runs don't overlap), and confirms a slowdown only when most jobs agree. The workflow fails when the judged build is confirmed slower than another build: the commit when one is given, otherwise `main`.
- **Absolute times.** Hosted runners share hosts with other tenants, and the CPU model can change between jobs. For each project and scenario, the report takes every row from the quietest sample job, the one with the lowest geometric mean of medians, because noise only adds time, and takes the whole row from one job so the tools in it stay comparable. Hosted runners hand out different CPU models from job to job, so each project's headline times use only the largest group of its jobs on one CPU model and core count. Every job still counts for the verdicts, since each compares builds on one machine. The numbers describe a GitHub-hosted runner, not a developer machine: the free macOS runner has 3 cores, so absolute times are higher than on most Macs.
- **What to commit.** Download `benchmark-report`, copy `benchmark_<date>.md`, `.json` and `.html` into `benchmarks/`, and write the notes. The per-build results directories are in `aggregate/`, if you want to rerun `bench-report.mjs` with `--readme`.

### On your own machines (`scripts/bench-ab.sh`)

For a machine you control, run the suite on each filesystem with the previous release as a baseline:

| Filesystem | Where | How |
| --- | --- | --- |
| APFS | a Mac, on its own disk | `scripts/bench-ab.sh` |
| Btrfs, XFS (`reflink=1`), ext4 | a Linux machine or VM with the filesystem mounted (a loop device works), about 40 GB free | `scripts/bench-ab.sh` with `--work-dir` on that filesystem |

- Run one benchmark at a time on a machine. A VM on the Mac shares its CPUs with the APFS run.
- Use the same node, npm, pnpm, bun and hyperfine versions on every machine. `results/run-meta.json` records them, and the report prints them per filesystem.

`scripts/bench-ab.sh` runs `scripts/bench.sh --registry mirror --interleave` once per repo, with the build under test as `--build head=...` and the baseline as `--build baseline=...`. Both builds and every other tool share each round, in random order, in one scratch directory and against one recorded mirror, each build with its own Package Store and npm cache. `scripts/bench-aggregate.mjs --split` then writes `<work-dir>/results-head` (every tool, with the build under test) and `<work-dir>/results-baseline` (the baseline's rows) for `bench-report.mjs`.

```bash
# macOS (APFS)
cargo build --release -p npm-reflink-cli
scripts/bench-ab.sh --work-dir /tmp/bench-apfs \
  --npm-reflink-bin target/release/npm-reflink --baseline-bin /path/to/v0.4.0/npm-reflink

# Linux, with the filesystem under test mounted at /mnt/xfs
scripts/bench-ab.sh --work-dir /mnt/xfs/bench \
  --npm-reflink-bin target/release/npm-reflink --baseline-bin /path/to/v0.4.0/npm-reflink
```

## Recording a run

Results live in [`benchmarks/`](../benchmarks/), one set of files per run, named after the date and local time the run finished. `scripts/bench-report.mjs` writes them from the results directories:

```bash
node scripts/bench-report.mjs --out benchmarks/benchmark_<YYYY-MM-DD>_<HHMM> --readme README.md \
  --baseline "macOS APFS=/tmp/bench-apfs/results-baseline" \
  "macOS APFS=/tmp/bench-apfs/results-head" \
  "Linux XFS (reflink=1)=/mnt/xfs/bench/results-head"
```

- `benchmark_<YYYY-MM-DD>_<HHMM>.md`: machines and versions, install time per project, disk per worktree, the Fast-Path status of each probe, the cold timeline, and, with `--baseline`, a table against the baseline that marks each regression. Write the notes between `<!-- NOTES:START -->` and `<!-- NOTES:END -->`; a rerun keeps them.
- `benchmark_<YYYY-MM-DD>_<HHMM>.json`: the parsed numbers.
- `benchmark_<YYYY-MM-DD>_<HHMM>.html`: every number in the JSON on one page, to open in a browser. It shows the change against the baseline for each case, every confirmed slowdown, and every tool in every scenario, with the mean, spread and run count on hover. The page comes from the template `scripts/bench-report.html`. After you change the template, rewrite a page from its JSON with `node scripts/bench-report.mjs --html benchmarks/<run>.json`. Skip `benchmark_2026-12-08_0525`: it compares two baselines (each entry in `baselines` and `regressions` names its release, and `cleared` lists flags a re-check didn't reproduce), and the template would merge them into one. Change its JSON and the copy of it embedded in its page instead.
- `--readme` rewrites the tables between `<!-- BENCH:START -->` and `<!-- BENCH:END -->` in the README.
- `--commit-note "<text>"` adds text after the commit in the README intro, for example to say which rows another build timed.

Keep old runs. They show how the numbers moved between releases. Runs before 0.3.0 have an `.svg` chart instead of README tables.
