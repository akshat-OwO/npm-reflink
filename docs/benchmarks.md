# Sandboxes and Benchmarks

This document describes the Lima Linux testing sandbox (`sandbox/lima/npm-reflink.yaml`, `scripts/sandbox.sh`), the `hyperfine` benchmark harness (`scripts/bench.sh`), and the initial baseline results across macOS APFS and Linux Btrfs, XFS (`reflink=1`), and ext4.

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

`scripts/bench.sh` runs `hyperfine` benchmarks on real repositories pinned to the same commits as the vendored lockfile fixtures in `crates/npm-reflink-core/tests/fixtures/README.md`:

| Repo key | Upstream repository | Pinned commit | Lockfile packages | Fast-Path status |
| --- | --- | --- | ---: | --- |
| `typescript` | `microsoft/TypeScript` | `050880ce59e30b356b686bd3144efe24f875ebc8` (`v6.0.3`) | 395 | Eligible (root `overrides` `"typescript@*": "$typescript"` verified against the locked tree) |
| `gutenberg` | `WordPress/gutenberg` | `b57a0d1f92ff5e7de75be1d371f0870da903b3a2` | 3,413 | Ineligible (`install-strategy = "linked"` in `.npmrc`) |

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
  - `npm-reflink`: Skipped with a printed note until the Extract Hook / CLI hook is implemented in issue #9.
- **Disk usage per worktree (`du` vs `df` delta):** For each tool with a warm cache/store on the target mount, the harness creates a fresh worktree, runs `sync` (plus `btrfs filesystem sync` on Btrfs), records `df -Pk` used blocks, installs `node_modules`, syncs again, and compares `du -sk node_modules` (logical tree size) against the actual `df -Pk` allocated block delta. Copy-on-write clones (`clonefile`, `FICLONE`) and hardlinks report the full logical size in `du`, while the `df` delta captures the actual new blocks allocated per worktree.

### Usage

```bash
# Quick host pass (typescript only; cold=1, warm-worktree=2, repeat=2, warmup=0)
scripts/bench.sh --quick

# Full host pass (typescript + gutenberg; cold=3, warm-worktree=5, repeat=5, warmup=1)
scripts/bench.sh

# Run inside the running npm-reflink-dev Lima VM across /mnt/btrfs, /mnt/xfs, /mnt/ext4
scripts/bench.sh --lima --quick

# Target a single repo or Lima mount
scripts/bench.sh --repo gutenberg --quick
scripts/bench.sh --lima --mount /mnt/xfs --quick

# Clean up scratch clones, worktrees, and caches
scripts/bench.sh --clean
scripts/bench.sh --lima --clean
```

## Baseline Results

Measured on **2026-11-28** using `scripts/bench.sh --quick` (`microsoft/TypeScript` @ `050880ce59e3`, `--ignore-scripts`, cold: 1 run, warm-worktree: 2 runs, repeat: 2 runs, warmup: 0).

- **macOS host (`APFS`):** Apple M5 (10 cores, 24 GiB RAM), macOS 27.0.1 (Build 26A434), `limactl` 2.3.0, `node` v26.13.1, `npm` 11.20.0, `pnpm` 12.23.0, `bun` 1.4.5, `hyperfine` 2.0.0. Runtime: 3m 58s.
- **Lima VM (`btrfs`, `xfs`, `ext4`):** Ubuntu 24.04.5 LTS (`aarch64`, Linux 6.8.0-147-generic), 4 vCPU, 6 GiB RAM, `vz`, 3 × 8 GiB sparse raw disks, `node` v24.22.3, `npm` 11.19.1, `pnpm` 12.23.0, `bun` 1.4.5, `hyperfine` 1.18.0. Runtime: 4m 01s across all three mounts combined.

> **Notes:**
> - Every benchmark worktree has `packageManager`, `volta` and `devEngines.packageManager` removed, so toolchain shims (corepack, vp, volta) run the npm under test; `bench.sh` exits if `npm --version` differs inside a worktree.
> - `npm-reflink` is skipped in this baseline run because the Extract Hook / CLI hook does not exist yet (issue #9).
> - When this baseline was measured, root `overrides` made the vendored `microsoft/TypeScript` lockfile ineligible for the Fast-Path Install (issue #20).
> - `WordPress/gutenberg` was not included in the `--quick` baseline pass; run `scripts/bench.sh --repo gutenberg --quick` to measure it.
> - On `btrfs` and `ext4`, `bun` repeat installs finished in `< 5 ms`, where `hyperfine` warns that shell startup overhead limits sub-5ms precision.

### Wall-Clock Install Time (`microsoft/TypeScript` @ `050880ce59e3`)

All values are `hyperfine` means in seconds (`± σ` shown for multi-run scenarios; cold is 1 run).

| Filesystem | Scenario | `npm ci` | `npm install` | `pnpm --frozen-lockfile` | `bun install` | `npm-reflink` |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| macOS APFS | `cold` | 3.132 s | 2.678 s | 4.854 s | 2.751 s | skipped (#9) |
| macOS APFS | `warm-worktree` | 0.840 ± 0.015 s | 0.833 ± 0.004 s | 0.298 ± 0.019 s | 0.170 ± 0.001 s | skipped (#9) |
| macOS APFS | `repeat` | 1.092 ± 0.019 s | 0.195 ± 0.011 s | 0.093 ± 0.013 s | 0.081 ± 0.023 s | skipped (#9) |
| Linux Btrfs (Lima) | `cold` | 5.098 s | 4.169 s | 3.786 s | 5.138 s | skipped (#9) |
| Linux Btrfs (Lima) | `warm-worktree` | 1.011 ± 0.062 s | 0.976 ± 0.005 s | 0.238 ± 0.070 s | 0.065 ± 0.001 s | skipped (#9) |
| Linux Btrfs (Lima) | `repeat` | 1.121 ± 0.013 s | 0.162 ± 0.001 s | 0.013 ± 0.001 s | 0.003 ± 0.000 s | skipped (#9) |
| Linux XFS `reflink=1` (Lima) | `cold` | 3.748 s | 3.655 s | 3.061 s | 3.525 s | skipped (#9) |
| Linux XFS `reflink=1` (Lima) | `warm-worktree` | 1.170 ± 0.100 s | 1.075 ± 0.034 s | 0.054 ± 0.001 s | 0.013 ± 0.001 s | skipped (#9) |
| Linux XFS `reflink=1` (Lima) | `repeat` | 1.140 ± 0.003 s | 0.163 ± 0.005 s | 0.012 ± 0.001 s | 0.006 ± 0.001 s | skipped (#9) |
| Linux ext4 (Lima) | `cold` | 4.360 s | 4.338 s | 2.464 s | 3.477 s | skipped (#9) |
| Linux ext4 (Lima) | `warm-worktree` | 1.133 ± 0.079 s | 1.084 ± 0.015 s | 0.082 ± 0.002 s | 0.019 ± 0.002 s | skipped (#9) |
| Linux ext4 (Lima) | `repeat` | 1.097 ± 0.004 s | 0.166 ± 0.002 s | 0.013 ± 0.000 s | 0.004 ± 0.000 s | skipped (#9) |

### Disk Usage per Worktree (`microsoft/TypeScript` @ `050880ce59e3`)

Measured on a fresh worktree install with a pre-warmed cache/store on the same filesystem.

| Filesystem | Tool | `node_modules` `du` (MiB) | Actual `df` delta (MiB) |
| --- | --- | ---: | ---: |
| macOS APFS | `npm ci` | 152.7 | 157.9 |
| macOS APFS | `npm install` | 152.7 | 157.6 |
| macOS APFS | `pnpm` | 152.6 | 5.1 |
| macOS APFS | `bun` | 152.1 | 3.2 |
| Linux Btrfs (Lima) | `npm ci` | 179.7 | 178.9 |
| Linux Btrfs (Lima) | `npm install` | 179.7 | 178.9 |
| Linux Btrfs (Lima) | `pnpm` | 153.8 | 6.1 |
| Linux Btrfs (Lima) | `bun` | 178.6 | 4.0 |
| Linux XFS `reflink=1` (Lima) | `npm ci` | 180.1 | 184.1 |
| Linux XFS `reflink=1` (Lima) | `npm install` | 180.1 | 184.2 |
| Linux XFS `reflink=1` (Lima) | `pnpm` | 151.4 | 2.4 |
| Linux XFS `reflink=1` (Lima) | `bun` | 179.0 | 1.0 |
| Linux ext4 (Lima) | `npm ci` | 184.6 | 184.7 |
| Linux ext4 (Lima) | `npm install` | 184.6 | 184.7 |
| Linux ext4 (Lima) | `pnpm` | 159.6 | 9.7 |
| Linux ext4 (Lima) | `bun` | 183.4 | 5.0 |

*(All `npm-reflink` disk usage rows are skipped until issue #9.)*
