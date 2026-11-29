# Sandboxes and Benchmarks

This document describes the Lima Linux testing sandbox (`sandbox/lima/npm-reflink.yaml`, `scripts/sandbox.sh`), the `hyperfine` benchmark harness (`scripts/bench.sh`), and the latest results across macOS APFS and Linux Btrfs, XFS (`reflink=1`), and ext4.

## Lima Linux Sandbox

`sandbox/lima/npm-reflink.yaml` defines an Ubuntu 24.04 (`aarch64`, `vmType: vz`) Lima VM for testing `npm-reflink` on Linux filesystems from an Apple Silicon Mac.

### Layout and Disk Lifecycle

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

## Benchmark Harness (`scripts/bench.sh`)

`scripts/bench.sh` runs `hyperfine` benchmarks on real repositories. `typescript` and `gutenberg` are pinned to the same commits as the vendored lockfile fixtures in `crates/npm-reflink-core/tests/fixtures/README.md`:

| Repo key | Upstream repository | Pinned commit | Lockfile packages | Fast-Path status |
| --- | --- | --- | ---: | --- |
| `typescript` | `microsoft/TypeScript` | `050880ce59e30b356b686bd3144efe24f875ebc8` (`v6.0.3`) | 395 | Eligible (root `overrides` `"typescript@*": "$typescript"` verified against the locked tree) |
| `gutenberg` | `WordPress/gutenberg` | `b57a0d1f92ff5e7de75be1d371f0870da903b3a2` | 3,413 | Ineligible (`install-strategy = "linked"` in `.npmrc`) |
| `vscode` | `microsoft/vscode` | `661626d0e72f97806550790a98fb87116c9db825` (`1.148.0`) | 1,471 (generated) | Ineligible (`legacy-peer-deps=true`); npm installs and the Extract Hook serves packages from the store |

VS Code moved to pnpm in `1.146.0` and ships no `package-lock.json`. For `vscode`, the harness removes `pnpm-lock.yaml`, `pnpm-workspace.yaml` and `.pnpmfile.mjs` from each worktree. It generates a `package-lock.json` once per scratch directory with `npm install --package-lock-only` and gives every tool that lockfile, so all five install the same tree of the root `package.json`. That tree is npm's resolution on the day the lockfile was generated, not VS Code's pnpm tree, and pnpm-only settings (overrides, patches, `packageExtensions`) do not apply. The tree has peer conflicts that VS Code's pnpm settings ignore, so each worktree gets an `.npmrc` with `legacy-peer-deps=true`, the setting VS Code's own `.npmrc` carried until `1.145.0`. The Fast-Path Install does not support that setting.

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
  - `npm-reflink`: `npm ci --ignore-scripts --no-audit --no-fund` with `NODE_OPTIONS=--require <hook>`. The binary is `--npm-reflink-bin`, `$NPM_REFLINK_BENCH_BIN`, or the release build in `${CARGO_TARGET_DIR:-target}/release/npm-reflink` (build it with `cargo build --release -p npm-reflink-cli`; inside the Lima VM, build it there). The harness writes the hook with `npm-reflink hook path` under a scratch `HOME`, and puts the Package Store (`NPM_REFLINK_DIR`) and npm cache in the tool's cache directory, so the real `~/.npm-reflink` is never touched. Before the `warm-worktree` timings it installs one worktree with `NPM_REFLINK_DEBUG=1` and prints whether the hook took the Fast-Path Install or fell back, to `results/<repo>-npm-reflink-path.log`.
- **Worktree normalization:** Every worktree has `packageManager`, `volta` and `devEngines.packageManager` removed from `package.json`, and `.nvmrc` and `.node-version` deleted, so toolchain shims (corepack, vp, volta) run the Node and npm under test. `bench.sh` exits if `npm --version` differs inside a worktree.
- **Clean environment:** `bench.sh` unsets `NODE_OPTIONS` and the `NPM_REFLINK*` variables at startup, so the npm, pnpm and bun baselines never load a hook from a shell set up by `npm-reflink enable`, and npm-reflink runs load only the scratch hook (its path quoted inside `NODE_OPTIONS`, so a `--work-dir` with spaces works).
- **Read-only store cleanup:** Store Entries are read-only, so the `cold` reset and `--clean` restore owner write permission before deleting.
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

## Results

Measured on **2026-11-29** with `scripts/bench.sh --quick` (cold: 1 run, warm-worktree: 2 runs, repeat: 2 runs, warmup: 0), `--ignore-scripts`. `npm-reflink` is a release build of this repository at `issue-14-release` (`887f58e` plus the harness changes), reporting version `0.0.0`.

- **macOS host (`APFS`):** Apple M5 (10 cores, 24 GiB RAM), macOS 27.0.1, `node` v26.13.1, `npm` 11.20.0, `pnpm` 12.23.0, `bun` 1.4.5, `hyperfine` 2.0.0. Runtime: 4m 58s for `typescript`, 10m 14s for `vscode`.
- **Lima VM (`btrfs`, `xfs`, `ext4`):** Ubuntu 24.04.5 LTS (`aarch64`, Linux 6.8.0-147-generic), 4 vCPU, 6 GiB RAM, `vz`, 3 × 8 GiB sparse raw disks, `node` v24.22.3, `npm` 11.19.1, `pnpm` 12.23.0, `bun` 1.4.5, `hyperfine` 1.18.0. Runtime: 5m 26s for `typescript` across all three mounts. `vscode` was not run in the VM: the host scratch directory reached 9.6 GiB with both repos, most of it `vscode`, which does not fit one 8 GiB sandbox disk.

> **Notes:**
> - `npm-reflink` took the Fast-Path Install for `typescript` on every filesystem. For `vscode` it fell back to npm (`legacy-peer-deps=true`), and the Extract Hook served all 1,372 extracted packages from the Package Store (`hits=1372 misses=0`).
> - `cold` is one run that includes network fetches, so treat differences there as noise. In `cold`, `npm-reflink` also ingests every package into the store.
> - In `repeat`, `npm ci` deletes and rebuilds `node_modules`, and so does the Fast-Path Install, which is why `npm-reflink` sits between `npm ci` and `npm install` there.
> - With `FICLONE` per file, a worktree allocated 19.1 MiB on Btrfs and 4.0 MiB on XFS.
> - On ext4, the warm-worktree install finished in 31 ms: the hook completes the install before npm loads Arborist. A manual check in the VM installed 8,763 files, the `.bin` links and the Hidden Lockfile in 60 ms wall time; `node -e 0` took 10 ms there.
> - `WordPress/gutenberg` was not included in this pass; run `scripts/bench.sh --repo gutenberg --quick` to measure it.
> - `bun` repeat installs on Linux finished in `< 5 ms`, where `hyperfine` warns that shell startup overhead limits sub-5ms precision.

### Wall-Clock Install Time (`microsoft/TypeScript` @ `050880ce59e3`)

All values are `hyperfine` means in seconds (`± σ` shown for multi-run scenarios; cold is 1 run).

| Filesystem | Scenario | `npm ci` | `npm install` | `pnpm --frozen-lockfile` | `bun install` | `npm-reflink` |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| macOS APFS | `cold` | 2.998 s | 2.702 s | 3.790 s | 5.932 s | **3.177 s** |
| macOS APFS | `warm-worktree` | 0.901 ± 0.069 s | 0.819 ± 0.008 s | 0.331 ± 0.019 s | 0.236 ± 0.014 s | **0.306 ± 0.003 s** |
| macOS APFS | `repeat` | 1.195 ± 0.038 s | 0.209 ± 0.024 s | 0.137 ± 0.004 s | 0.121 ± 0.028 s | **0.733 ± 0.035 s** |
| Linux Btrfs (Lima) | `cold` | 4.167 s | 3.897 s | 5.710 s | 3.637 s | **3.890 s** |
| Linux Btrfs (Lima) | `warm-worktree` | 0.988 ± 0.012 s | 0.961 ± 0.018 s | 0.204 ± 0.006 s | 0.073 ± 0.012 s | **0.131 ± 0.002 s** |
| Linux Btrfs (Lima) | `repeat` | 1.184 ± 0.121 s | 0.164 ± 0.000 s | 0.012 ± 0.000 s | 0.003 ± 0.000 s | **0.186 ± 0.001 s** |
| Linux XFS `reflink=1` (Lima) | `cold` | 4.206 s | 3.763 s | 3.290 s | 3.945 s | **3.927 s** |
| Linux XFS `reflink=1` (Lima) | `warm-worktree` | 1.079 ± 0.023 s | 1.049 ± 0.010 s | 0.079 ± 0.008 s | 0.032 ± 0.023 s | **0.101 ± 0.021 s** |
| Linux XFS `reflink=1` (Lima) | `repeat` | 1.156 ± 0.014 s | 0.167 ± 0.010 s | 0.018 ± 0.003 s | 0.004 ± 0.001 s | **0.155 ± 0.008 s** |
| Linux ext4 (Lima) | `cold` | 5.046 s | 5.290 s | 8.891 s | 14.709 s | **12.138 s** |
| Linux ext4 (Lima) | `warm-worktree` | 1.062 ± 0.008 s | 1.048 ± 0.003 s | 0.080 ± 0.001 s | 0.018 ± 0.001 s | **0.031 ± 0.000 s** |
| Linux ext4 (Lima) | `repeat` | 1.117 ± 0.019 s | 0.162 ± 0.000 s | 0.012 ± 0.000 s | 0.004 ± 0.001 s | **0.065 ± 0.001 s** |

### Wall-Clock Install Time (`microsoft/vscode` @ `661626d0e72f`, macOS APFS)

| Filesystem | Scenario | `npm ci` | `npm install` | `pnpm --frozen-lockfile` | `bun install` | `npm-reflink` |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| macOS APFS | `cold` | 53.543 s | 46.455 s | 51.455 s | 45.297 s | **55.811 s** |
| macOS APFS | `warm-worktree` | 5.208 ± 0.026 s | 5.068 ± 0.135 s | 0.882 ± 0.109 s | 0.523 ± 0.001 s | **1.894 ± 0.043 s** |
| macOS APFS | `repeat` | 6.717 ± 0.060 s | 0.416 ± 0.004 s | 0.086 ± 0.001 s | 0.143 ± 0.080 s | **3.150 ± 0.017 s** |

### Disk Usage per Worktree

Measured on a fresh worktree install with a pre-warmed cache or store on the same filesystem.

`microsoft/TypeScript` @ `050880ce59e3`:

| Filesystem | Tool | `node_modules` `du` (MiB) | Actual `df` delta (MiB) |
| --- | --- | ---: | ---: |
| macOS APFS | `npm ci` | 152.7 | 157.8 |
| macOS APFS | `npm install` | 152.7 | 157.8 |
| macOS APFS | `pnpm` | 152.6 | 5.1 |
| macOS APFS | `bun` | 152.0 | 3.3 |
| macOS APFS | **`npm-reflink`** | 152.7 | **3.5** |
| Linux Btrfs (Lima) | `npm ci` | 179.7 | 179.2 |
| Linux Btrfs (Lima) | `npm install` | 179.7 | 178.8 |
| Linux Btrfs (Lima) | `pnpm` | 153.8 | 6.3 |
| Linux Btrfs (Lima) | `bun` | 178.6 | 3.8 |
| Linux Btrfs (Lima) | **`npm-reflink`** | 179.7 | **19.1** |
| Linux XFS `reflink=1` (Lima) | `npm ci` | 180.1 | 183.7 |
| Linux XFS `reflink=1` (Lima) | `npm install` | 180.1 | 183.7 |
| Linux XFS `reflink=1` (Lima) | `pnpm` | 151.4 | 2.4 |
| Linux XFS `reflink=1` (Lima) | `bun` | 179.0 | 1.0 |
| Linux XFS `reflink=1` (Lima) | **`npm-reflink`** | 180.1 | **4.0** |
| Linux ext4 (Lima) | `npm ci` | 184.6 | 184.6 |
| Linux ext4 (Lima) | `npm install` | 184.6 | 184.6 |
| Linux ext4 (Lima) | `pnpm` | 159.6 | 9.7 |
| Linux ext4 (Lima) | `bun` | 183.4 | 5.0 |
| Linux ext4 (Lima) | **`npm-reflink`** | 183.6 | **5.3** |

`microsoft/vscode` @ `661626d0e72f`:

| Filesystem | Tool | `node_modules` `du` (MiB) | Actual `df` delta (MiB) |
| --- | --- | ---: | ---: |
| macOS APFS | `npm ci` | 1627.0 | 1646.9 |
| macOS APFS | `npm install` | 1627.3 | 1648.0 |
| macOS APFS | `pnpm` | 1679.7 | 19.8 |
| macOS APFS | `bun` | 1652.8 | 13.3 |
| macOS APFS | **`npm-reflink`** | 1610.0 | **14.3** |
