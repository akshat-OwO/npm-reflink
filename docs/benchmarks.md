# Sandboxes and benchmarks

| Goal | Start here |
| --- | --- |
| Time a local install | [Run the harness](#usage) |
| Test Linux filesystems on a Mac | [Create a Lima sandbox](#lima-linux-sandbox) |
| Compare Git dependency installs | [Run the Git suite](#git-dependency-suite---repo-git-deps) |
| Compare releases | [Run locally or on GitHub Actions](#release-benchmarks) |
| Publish results | [Record a run](#recording-a-run) |

Read the [measurement guide](agents/performance.md) before reporting a speed change.

## Lima Linux sandbox

On Apple Silicon, `sandbox/lima/npm-reflink.yaml` defines an Ubuntu 24.04 arm64 VM using `vz`.

### Layout and disk lifecycle

The VM mounts the checkout read-only at `/workspace` through virtiofs. Cargo writes to `$HOME/.cache/npm-reflink-target` inside the guest. The VM stays bound to its original checkout. Tear down your own instance before switching worktrees.

`scripts/sandbox.sh up` creates three 8 GiB sparse raw disks. On first boot the guest formats them and records their labels in `/etc/fstab`.

| Disk | Mount | Label |
| --- | --- | --- |
| `npm-reflink-dev-btrfs` | `/mnt/btrfs` | `reflink-btr` |
| `npm-reflink-dev-xfs` (reflink enabled) | `/mnt/xfs` | `reflink-xfs` |
| `npm-reflink-dev-ext4` | `/mnt/ext4` | `reflink-ext` |

`scripts/sandbox.sh down` removes the `npm-reflink-dev` instance and its three managed disks.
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

### Projects without npm lockfiles

VS Code switched to pnpm in 1.146.0. The harness removes `pnpm-lock.yaml`, `pnpm-workspace.yaml` and `.pnpmfile.mjs`. It resolves the root manifest once per scratch directory with `npm install --package-lock-only`. Every tool gets that snapshot. pnpm overrides, patches and package extensions don't apply.

npm 12 needs `allow-remote=all` during generation to inspect bundled dependencies. Timed runs keep the default. Each worktree uses `legacy-peer-deps=true` for peer conflicts, as VS Code did through 1.145.0.

`t3` is the create-t3-app fixture from [Bun's benchmarks](https://bun.sh/). The harness downloads six pinned files and commits them locally with a fixed author and date. The fixture ships only `bun.lock`, so the harness generates an npm lockfile as above. Bun migrates it during installation.

### Methodology

Keep worktrees, clones, tool caches and hyperfine output together on the filesystem under test. Choose `--work-dir` relative to the current directory or set `NPM_REFLINK_BENCH_DIR`. Defaults are `/tmp/npm-reflink-bench` locally and `/mnt/<fs>/npm-reflink-bench` under Lima.

The harness rejects nonempty directories without a `.npm-reflink-bench` marker. Only marked directories qualify for `--clean`. Use `scripts/bench.sh --clean` or `scripts/bench.sh --lima --clean`.

#### Starting state

| Scenario | Cache or store | Lockfile | `node_modules` | Real-world case |
| --- | --- | --- | --- | --- |
| `cold` | empty | yes | no | CI without a cache |
| `cold-nolock` | empty | no | no | a new project, or CI without a cache or lockfile |
| `warm-worktree` | warm | yes | no | a fresh clone or worktree on a developer machine |
| `warm-nolock` | warm | no | no | adding dependencies, or deleting the lockfile to update everything |
| `repeat` | warm | yes | yes | running install again when nothing changed |
| `update` | warm | out of date | yes | adding dependencies to an installed project |

Each timed run starts in a fresh detached worktree. Both `-nolock` scenarios remove npm, shrinkwrap, pnpm, Bun and Yarn lockfiles. Each tool gets a separate `caches/<repo>/<tool>-nolock` cache. One unlocked install warms it. npm may revalidate registry metadata after 300 seconds.

For `update`, install the locked tree first. Add eight exact versions from `UPDATE_DEPENDENCIES` to the manifest. The timed command resolves them, updates the lockfile and adds packages. These packages avoid peer conflicts in pnpm's React 15 and Babel 6 example.

Both `npm ci` variants skip unlocked and update cases because they require a matching lockfile. Check the path log to see which installer handled an update.

#### Tools

- `npm-ci`: `npm ci --ignore-scripts --no-audit --no-fund`
- `npm-install`: `npm install --ignore-scripts --no-audit --no-fund`
- `pnpm`: `pnpm install --frozen-lockfile --ignore-scripts --store-dir <dir> --cache-dir <dir>` using a `pnpm-lock.yaml` generated once via `pnpm import` (disposable `pnpm` worktrees strip `packageManager` / `devEngines.packageManager` from `package.json` so `pnpm` does not reject repos pinned to `npm`). The -nolock scenarios pass `--no-frozen-lockfile`. `--cache-dir` keeps pnpm's packument cache and lockfile verification state in the tool's cache directory, so a `cold` reset clears them. Without it they go to the user's cache directory and stay warm across samples.
- `bun`: `bun install --ignore-scripts` starting from `package-lock.json` (`bun` migrates `package-lock.json` on fresh worktrees).
- `npm-reflink` runs `npm ci --ignore-scripts --no-audit --no-fund` with `NODE_OPTIONS=--require <hook>`.
- `npm-reflink-install` runs the same flags with `npm install`. When the Hidden Lockfile matches, it can skip the install except for command links npm would change.

Supply `--npm-reflink-bin` or `NPM_REFLINK_BENCH_BIN`. Otherwise build `cargo build --release -p npm-reflink-cli` on the target machine. The harness looks in `${CARGO_TARGET_DIR:-target}/release/npm-reflink`. Each tool gets a private cache and store. The harness runs `npm-reflink hook path` under a scratch `HOME`.

#### Check which path ran

Read `results/<repo>-<scenario>-<tool>-path.log`. Both hooked tools run untimed probes with `NPM_REFLINK_DEBUG=1`.

| Scenario | Probe |
| --- | --- |
| `warm-worktree` | Install once before timing. |
| `repeat` | Check the timed worktree afterwards. Ineligible projects such as Gutenberg on npm 10 use the Extract Hook. |
| `warm-nolock` | Install in another unlocked worktree afterwards. Look for `post-resolve fast-path: status=done`. |
| `cold` | Start with empty caches after timing and collect the timeline. |

For `repeat`, compare pnpm and Bun with `npm-reflink-install` when its log says `fast-path status=noop`. The `npm-reflink` row runs `npm ci` and rebuilds the tree. In `cold` and `warm-worktree` both start without an installed tree.

#### Timing and build options

Look for `[npm-reflink] materialize` on fresh installs. These timings measure elapsed time for whole batches, including worker waits. Setup and planning account for the remainder.

| Phase | What it measures |
| --- | --- |
| `parents`, `packages`, `symlinks` | Time across tree depths. Packages run in parallel. Parents and symlinks use up to four threads on APFS and one elsewhere. |
| `bin_links` | `bin_mark` and `bin_link`. The latter checks distinct targets, creates directories and links, and fixes modes and line endings. It uses the same thread limits as symlinks. |
| `hidden_lockfile` | `install_scripts` reads linked package records and falls back to manifests. `hidden_format` builds the file and `hidden_write` stages it. |

- **Several builds in one pass (`--build <label>=<path>`):** each `--build` adds an npm-reflink build. The hooked tools then run once per build, each with its own hook, Package Store and npm cache, and their rows, caches, worktrees and path logs are named `<tool>@<label>`, such as `npm-reflink-install@main`. `--build-commit <label>=<sha>` gives the commit of a binary outside a git checkout of it. Without `--build`, the one build from `--npm-reflink-bin` keeps the plain tool names. Every build records its own mirror entries for its Resolution Prefetch guesses (family `npm-reflink@<label>`).

#### Cold timeline

Each tool and repository gets one extra cold install. In mirror mode, `results/<repo>-cold-<tool>-timeline.ndjson` records request arrival, first and last byte times, response size and connection.

The report shows the download window, idle time, mean requests in flight and time after the final byte. For hooked installs the path log records epoch milliseconds for prefetch start, last download, store publication and final Fast-Path start and end. The second table breaks down that final interval.

#### Controlling the run

- **Interleaved rounds (`--interleave`):** without it, each tool gets one hyperfine call with all its runs, one tool after another, so a change on the machine between two tools' turns, such as a noisy neighbor or a busy disk, shows up as a difference between them.

  With it, each scenario runs in rounds: every round times every tool and build once, in a new random order, and the rounds of each one are merged into one hyperfine JSON file. `--runs` and `--cold-runs` set the number of rounds, and the warmup runs only in the first round. Untimed setup (warming caches, path probes, seeding `repeat`) runs for all of them before the first round.
- **Disk as the run goes (`--prune`):** runs the -nolock scenarios first and deletes their caches after them, then deletes each repo's clone, worktrees and caches once its disk use is measured. The registry mirror, lockfiles and results stay. The run then needs room for the largest repo's caches, not for every repo's.
- **Preparing once (`--prepare-only`):** clones each repo, generates its lockfiles and, with `--registry mirror`, records the mirror for every selected tool and build, then stops without timing. A later run in the same `--work-dir`, or in a copy of its `npm-locks`, `pnpm-locks` and `registry` directories, reuses them, so separate machines install the same trees from the same packuments.

#### Isolating configuration

- **Worktree normalization:** Every worktree has `packageManager`, `volta` and `devEngines.packageManager` removed from `package.json`, and `.nvmrc` and `.node-version` deleted, so toolchain shims (corepack, volta, version managers) run the Node and npm under test.

  Relative release-age cooldowns (`min-release-age` / `minimum-release-age` in `.npmrc`, `minimumReleaseAge` in `pnpm-workspace.yaml` and `bunfig.toml`) are stripped too, so mirror replay does not drift with wall-clock time between recording and timed runs. `bench.sh` exits if `npm --version` differs inside a worktree.
- **Clean environment.** The harness clears `NODE_OPTIONS` and `NPM_REFLINK*` so baselines never inherit your hook. Hooked runs load only the scratch hook and quote its path to support spaces.
- **Configuration.** npm and pnpm use empty files for `npm_config_userconfig` and `npm_config_globalconfig`. pnpm gets an empty `XDG_CONFIG_HOME` and `pnpm_config_minimum_release_age=0` to disable its 24-hour default. Bun needs an empty `HOME` because it reads `~/.npmrc` and `~/.bunfig.toml` directly.

  If bun does not start with an empty `HOME` (a toolchain shim may need it), `bench.sh` warns and keeps the real one. npm's update check is off (`npm_config_update_notifier=false`), so it never queries the registry during a run, and inherited `npm_config_min_release_age` / `npm_config_before` variables are cleared. All of this lives under `<work-dir>/isolation`.

#### Registry replay

- **Registry (`--registry live|mirror`):** `live`, the default, installs from `registry.npmjs.org`, so `cold` and the -nolock scenarios include whatever the network does during the run. `mirror` replays a local copy of every registry response instead, over an emulated link, after [pnpm's benchmark registry](https://github.com/pnpm/benchmarks):
  1. Lockfiles are still generated from the live registry.
  2. `scripts/bench-registry.mjs` records, once per scratch directory, every response the selected tools fetch: one cold install per tool family (npm, pnpm, bun) with the lockfile, and one without it when a -nolock scenario runs. npm-reflink fetches through npm's pacote, so the npm installs cover its lockfile installs. Without a lockfile, its [Resolution Prefetch](how-it-works.md#resolution-prefetch) may download versions npm doesn't install, so `npm-reflink-install` records its own -nolock and `update` installs, with `NPM_REFLINK_RESOLVE_PREFETCH_DRAIN=1` so that the walk and every download it queued finish before npm goes on.

     For `warm-nolock`, each hooked build then installs again with the populated cache and a fresh worktree. This records speculative requests that only appear with a warm cache. Markers in `<work-dir>/registry/recorded` keep later runs from recording again, so every run replays the same packuments. Delete `<work-dir>/registry` to record afresh.
  3. The timed runs install from the mirror on `127.0.0.1:<--registry-port>` (default 48731). Every new connection waits one round trip before its first request, every response waits one round trip before its first byte (`--rtt-ms`, default 50), and all responses share one bandwidth cap (`--bandwidth-mbit`, default 200), so a tool gains nothing by opening more connections. The mirror speaks plain HTTP, so there is no TLS handshake.
  4. The harness rewrites each worktree's `package-lock.json` so its tarball URLs point at the mirror, as a team that installs through a registry mirror commits them. Otherwise npm would rewrite each URL itself (`replace-registry-host`), which sends npm-reflink's Fast-Path to npm, and bun would fetch from `registry.npmjs.org`. npm gets the mirror as `npm_config_registry`, pnpm as `--registry`, and bun as `BUN_CONFIG_REGISTRY`.
  5. A request the mirror never recorded gets a 404 and a line in `<work-dir>/registry/misses.log`, and `bench.sh` rejects that scenario's timing for that tool: npm skips an optional package it can't fetch and still exits 0, so the run may have installed less than the others. It renames the hyperfine JSON to `*.rejected.json`, leaves the row out of the summary, and exits 1 after the suite. Every request is logged in `access.log`.

     In CI, a `warm-nolock` miss can trigger one retry before the harness rejects the row. Between attempts, the harness downloads only missing tarballs whose URL and SHA-512 match the recorded package metadata. It discards all tools’ timings and caches for that scenario and repeats the comparison against the local mirror. A metadata miss, failed verification or second miss still fails the benchmark. Local runs keep strict offline replay by default.

#### Reading results and cleaning up

The summary reports mean, standard deviation, median, minimum and maximum. Hyperfine 2 and later also reports peak resident memory for the largest process.

`results/run-meta.json` records host and filesystem, initial free space, start and finish times and load, versions, interleaving, registry and link settings. Check `host.ci` for the runner image. On Linux, more than a few percent `cpuStealPercent` suggests other tenants affected timings.

`builds` lists labels, versions, commits and checkout changes. `npmReflinkCommit` identifies the first build. For external binaries, supply `NPM_REFLINK_BENCH_COMMIT` or `--build-commit`. Use `NPM_REFLINK_BENCH_BASELINE_COMMIT` for the `bench-ab.sh` baseline.

- **Read-only store cleanup:** Store Entries can be read-only (everywhere except macOS APFS), so the `cold` reset and `--clean` restore owner write permission before deleting.

**Disk usage.** Compare `du -sk node_modules` with the change in `df -Pk` used blocks. Shared files contribute to the tree size but may allocate few new blocks. For each warm tool the harness creates a fresh worktree and syncs before and after installation. Btrfs also gets `btrfs filesystem sync`.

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

The `Benchmark` workflow runs on demand (**Actions → Benchmark → Run workflow**, or `gh workflow run benchmark.yml`) on GitHub's free hosted runners. It times npm, pnpm, bun and npm-reflink at `main`, at the latest release and, when the `commit` input names one, at that commit too, such as a pull request's head.

The other inputs pick the project, the scenario, the filesystems, the number of sample jobs per filesystem and project (default 3) and the node, npm, pnpm and bun versions. A full run is 48 bench jobs: 4 filesystems × 4 projects × 3 samples. The free plan runs 5 macOS jobs at a time, so it takes about 6 hours.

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
- **Absolute times.** Hosted runners share hosts with other tenants, and the CPU model can change between jobs. For each project and scenario, the report takes every row from the quietest sample job, the one with the lowest geometric mean of medians, because noise only adds time, and takes the whole row from one job so the tools in it stay comparable.

  Hosted runners hand out different CPU models from job to job, so each project's headline times use only the largest group of its jobs on one CPU model and core count. Every job still counts for the verdicts, since each compares builds on one machine. The numbers describe a GitHub-hosted runner, not a developer machine: the free macOS runner has 3 cores, so absolute times are higher than on most Macs.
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
- `benchmark_<YYYY-MM-DD>_<HHMM>.html`: every number in the JSON on one page, to open in a browser. It shows the change against the baseline for each case, every confirmed slowdown, and every tool in every scenario, with the mean, spread and run count on hover. The page comes from the template `scripts/bench-report.html`.

  After you change the template, rewrite a page from its JSON with `node scripts/bench-report.mjs --html benchmarks/<run>.json`. Skip `benchmark_2026-12-08_0525`: it compares two baselines (each entry in `baselines` and `regressions` names its release, and `cleared` lists flags a re-check didn't reproduce), and the template would merge them into one. Change its JSON and the copy of it embedded in its page instead.
- `--readme` rewrites the tables between `<!-- BENCH:START -->` and `<!-- BENCH:END -->` in the README.
- `--commit-note "<text>"` adds text after the commit in the README intro, for example to say which rows another build timed.

Keep old runs. They show how the numbers moved between releases. Runs before 0.3.0 have an `.svg` chart instead of README tables.
