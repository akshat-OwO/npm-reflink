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
| `typescript` | `microsoft/TypeScript` | `050880ce59e30b356b686bd3144efe24f875ebc8` (`v6.0.3`) | 395 | Eligible (root `overrides` `"typescript@*": "$typescript"` verified against the locked tree) |
| `gutenberg` | `WordPress/gutenberg` | `b57a0d1f92ff5e7de75be1d371f0870da903b3a2` | 3,413 | Ineligible (`install-strategy = "linked"` in `.npmrc`) |
| `vscode` | `microsoft/vscode` | `661626d0e72f97806550790a98fb87116c9db825` (`1.148.0`) | 1,471 (generated) | Ineligible (`legacy-peer-deps=true`); npm installs and the Extract Hook serves packages from the store |

VS Code moved to pnpm in `1.146.0` and ships no `package-lock.json`. For `vscode`, the harness removes `pnpm-lock.yaml`, `pnpm-workspace.yaml` and `.pnpmfile.mjs` from each worktree. It generates a `package-lock.json` once per scratch directory with `npm install --package-lock-only` and gives every tool that lockfile, so all six install the same tree of the root `package.json`. That tree is npm's resolution on the day the lockfile was generated, not VS Code's pnpm tree, and pnpm-only settings (overrides, patches, `packageExtensions`) do not apply. The tree has peer conflicts that VS Code's pnpm settings ignore, so each worktree gets an `.npmrc` with `legacy-peer-deps=true`, the setting VS Code's own `.npmrc` carried until `1.145.0`. The Fast-Path Install does not support that setting.

### Methodology

- **Scratch directory:** All shallow clones, temporary `git worktree` checkouts, isolated tool caches/stores, and `hyperfine` JSON outputs live outside the repository under `--work-dir` (default: `/tmp/npm-reflink-bench`, or `NPM_REFLINK_BENCH_DIR`; `/mnt/<fs>/npm-reflink-bench` when run via `--lima`). Relative `--work-dir` paths are resolved against the current directory. `bench.sh` writes a `.npm-reflink-bench` marker into the scratch directory, refuses to use an existing non-empty directory without it, and `--clean` only deletes a directory that has it. Run `scripts/bench.sh --clean` (or `scripts/bench.sh --lima --clean`) to remove the scratch directory.
- **Same-filesystem stores:** Each tool's cache or store (`npm_config_cache`, `pnpm --store-dir`, `BUN_INSTALL_CACHE_DIR`) is placed inside `--work-dir` on the same mount as the worktrees so copy-on-write clones and hardlinks exercise the filesystem under test without polluting the user's home caches.
- **Scenarios:**
  - `cold`: Empty tool cache/store + fresh `git worktree add --detach`, then install.
  - `warm-worktree`: Pre-warmed cache/store + fresh `git worktree add --detach` prepared before each timed run, then install.
  - `repeat`: Pre-installed worktree with existing `node_modules` left in place, then re-run install.
- **Tools:**
  - `npm-ci`: `npm ci --ignore-scripts --no-audit --no-fund`
  - `npm-install`: `npm install --ignore-scripts --no-audit --no-fund`
  - `pnpm`: `pnpm install --frozen-lockfile --ignore-scripts --store-dir <dir>` using a `pnpm-lock.yaml` generated once via `pnpm import` (disposable `pnpm` worktrees strip `packageManager` / `devEngines.packageManager` from `package.json` so `pnpm` does not reject repos pinned to `npm`).
  - `bun`: `bun install --ignore-scripts` starting from `package-lock.json` (`bun` migrates `package-lock.json` on fresh worktrees).
  - `npm-reflink`: `npm ci --ignore-scripts --no-audit --no-fund` with `NODE_OPTIONS=--require <hook>`. The binary is `--npm-reflink-bin`, `$NPM_REFLINK_BENCH_BIN`, or the release build in `${CARGO_TARGET_DIR:-target}/release/npm-reflink` (build it with `cargo build --release -p npm-reflink-cli`; inside the Lima VM, build it there). The harness writes the hook with `npm-reflink hook path` under a scratch `HOME`, and puts the Package Store (`NPM_REFLINK_DIR`) and npm cache in the tool's cache directory, so the real `~/.npm-reflink` is never touched. Before the `warm-worktree` timings it installs one worktree with `NPM_REFLINK_DEBUG=1` and prints whether the hook took the Fast-Path Install or fell back, to `results/<repo>-<scenario>-<tool>-path.log`. After the `repeat` timings it does the same in the timed worktree, so the probe adds no untimed install before the first sample.
  - `npm-reflink-install`: `npm install --ignore-scripts --no-audit --no-fund` with the hook, set up like `npm-reflink`, with its own Package Store and npm cache. It gets the same debug runs as `npm-reflink`. In `repeat` the Fast-Path Install compares `node_modules` against the Hidden Lockfile and exits without changing it when the two match. Its debug line then reads `fast-path status=noop`. Only then does the row measure a no-op: when the repo is ineligible for the Fast-Path Install (today `gutenberg`, with `install-strategy=linked`, and `vscode`, with `legacy-peer-deps=true`), the row measures npm's own `npm install` with the Extract Hook. Check the `repeat` path log before comparing.
- **Why there are two npm-reflink tools:** `npm ci` deletes and rebuilds `node_modules` on every run, so in `repeat` the `npm-reflink` row measures a full rebuild. `pnpm install` and `bun install` exit early when `node_modules` is already current. `npm-reflink-install` is the matching no-op for npm-reflink, so compare `repeat` against that row when its path log shows `fast-path status=noop`. In `cold` and `warm-worktree`, both npm-reflink tools start without `node_modules` and do the same work.
- **Worktree normalization:** Every worktree has `packageManager`, `volta` and `devEngines.packageManager` removed from `package.json`, and `.nvmrc` and `.node-version` deleted, so toolchain shims (corepack, vp, volta) run the Node and npm under test. `bench.sh` exits if `npm --version` differs inside a worktree.
- **Clean environment:** `bench.sh` unsets `NODE_OPTIONS` and the `NPM_REFLINK*` variables at startup, so the npm, pnpm and bun baselines never load a hook from a shell set up by `npm-reflink enable`, and npm-reflink runs load only the scratch hook (its path quoted inside `NODE_OPTIONS`, so a `--work-dir` with spaces works).
- **Read-only store cleanup:** Store Entries can be read-only (everywhere except macOS APFS), so the `cold` reset and `--clean` restore owner write permission before deleting.
- **Disk usage per worktree (`du` vs `df` delta):** For each tool with a warm cache/store on the target mount, the harness creates a fresh worktree, runs `sync` (plus `btrfs filesystem sync` on Btrfs), records `df -Pk` used blocks, installs `node_modules`, syncs again, and compares `du -sk node_modules` (logical tree size) against the actual `df -Pk` allocated block delta. Copy-on-write clones (`clonefile`, `FICLONE`) and hardlinks report the full logical size in `du`, while the `df` delta captures the actual new blocks allocated per worktree.

### Usage

```bash
# Quick host pass (typescript only; cold=1, warm-worktree=2, repeat=2, warmup=0)
scripts/bench.sh --quick

# Full host pass (typescript + gutenberg + vscode; cold=3, warm-worktree=5, repeat=5, warmup=1)
scripts/bench.sh

# Run inside the running npm-reflink-dev Lima VM across /mnt/btrfs, /mnt/xfs, /mnt/ext4
scripts/bench.sh --lima --quick

# Target a single repo or Lima mount
scripts/bench.sh --repo gutenberg --quick
scripts/bench.sh --repo vscode --quick
scripts/bench.sh --lima --mount /mnt/xfs --quick

# Clean up scratch clones, worktrees, and caches
scripts/bench.sh --clean
scripts/bench.sh --lima --clean
```

## Recording a run

Results live in [`benchmarks/`](../benchmarks/), one set of files per run, named after the date and local time the run finished:

- `benchmark_<YYYY-MM-DD>_<HHMM>.md`: machines, versions, notes, and the full tables.
- `benchmark_<YYYY-MM-DD>_<HHMM>.json`: the `warm-worktree` means and `df` deltas for `npm ci`, npm-reflink, `pnpm`, and `bun` on each filesystem, under the keys `npm`, `npm-reflink`, `pnpm`, and `bun`. An optional `npm-reflink-install` key adds the `npm install` row. `scripts/bench-chart.mjs` draws it only when every filesystem has it, and then labels the `npm-reflink` row `npm ci + npm-reflink`.
- `benchmark_<YYYY-MM-DD>_<HHMM>.svg`: the chart, generated from the JSON.

To add a run:

1. Copy the latest `.md` and `.json`, rename them for the new run, and fill in the new numbers.
2. Run `node scripts/bench-chart.mjs benchmarks/benchmark_<YYYY-MM-DD>_<HHMM>.json` to write the `.svg`.
3. Point the image and the link in the README's Benchmarks section at the new files.

Keep old runs. They show how the numbers moved between releases.
