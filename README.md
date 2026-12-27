<p align="center"><img src="assets/icon.svg" width="96" height="96" alt=""></p>

# npm-reflink

Run `npm ci` in a new worktree and reuse the packages you already installed elsewhere. npm-reflink shares unpacked files across projects. You keep your npm commands and lockfile.

> [!WARNING]
> This is an early release. Please [report bugs](https://github.com/akshat-OwO/npm-reflink/issues).

## Install

Use macOS or Linux (arm64 or x86_64) and Node.js 18 or later with npm 10 (10.8.0 or later), 11, or 12.

```sh
npm install --global npm-reflink
npm-reflink enable
```

Open a new shell and run `npm-reflink doctor`. You can also [install the binary directly or build from source](docs/install.md).

## Use

Run `npm ci` or `npm install` in your project. There's no setup file to commit. For [IDEs and CI](docs/usage.md#ides-and-ci), set `NODE_OPTIONS` where npm runs.

| To | Run |
| --- | --- |
| Skip npm-reflink for one command | `NPM_REFLINK=0 npm ci` |
| Check that your project installs the same as with npm | `npm-reflink doctor --parity` |
| See why an install fell back to npm | `npm-reflink plan --all-reasons -- ci` |
| Show store size and hook status | `npm-reflink status` |
| Check the store for damaged packages | `npm-reflink verify` |
| Delete packages unused for 30 days | `npm-reflink gc` |
| Remove the hook from your shell profile | `npm-reflink disable` |

## How it works

`enable` adds a hook to your shell profile through `NODE_OPTIONS`. On the first install, npm-reflink unpacks each package into `~/.npm-reflink`. Later installs build `node_modules` from that store. If npm-reflink can't handle the project, npm takes over.

Before you start, check how your project handles writes and audits.

- Hardlinked files are read-only. If a tool edits dependencies, use `NPM_REFLINK_HARDLINKS=0 npm ci`.
- Direct installs skip the automatic audit. Run `npm audit` separately or use `npm ci --audit`.

See [platforms and limitations](docs/platforms.md) for filesystem support and other differences.

## Benchmarks

- **New worktree, warm cache:** 4.6× to 52× faster than npm, and faster than pnpm in 15 of 16 rows.
- **Cold, no lockfile** (a new project): 1.7× to 3.7× faster than npm, from [Resolution Prefetch](docs/how-it-works.md#resolution-prefetch).
- **Cold, with a lockfile** (CI without a cache): 1.1× to 2.0× faster than `npm ci`, and faster than pnpm on `vscode` on every filesystem.

<details>
<summary>See timings and disk use by project and filesystem</summary>

<!-- BENCH:START -->
Median seconds over several runs, lower is better, fastest in **bold**; a dash means the run failed or wasn't measured. npm-reflink speeds up `npm install` and `npm ci` alike: these tables use `npm install`, except the cold one, which uses `npm ci` as CI does; the full report has both. npm-reflink at `003311a`; npm 12.2.3, pnpm 12.30.1, bun 1.4.5, node v26.15.1. Every install fetches from a recorded registry mirror over an emulated 50 ms, 200 Mbit/s link. Full tables, all six scenarios and the machines: [benchmark_2026-12-20_1746.md](benchmarks/benchmark_2026-12-20_1746.md).

**Fresh worktree, warm cache** (a new clone or worktree on a developer machine)

| Project | Filesystem | npm install 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 2.417 | 0.712 | 0.648 | **0.528** |
| `typescript` | Linux Btrfs | 1.456 | 1.136 | **0.101** | 0.132 |
| `typescript` | Linux ext4 | 1.498 | 0.120 | **0.038** | 0.143 |
| `typescript` | Linux XFS (reflink=1) | 2.236 | 0.250 | **0.096** | 0.154 |
| `t3` | macOS APFS | 5.802 | 0.570 | **0.343** | 0.348 |
| `t3` | Linux Btrfs | 4.372 | 0.652 | **0.260** | 0.306 |
| `t3` | Linux ext4 | 6.995 | 0.278 | **0.183** | 0.276 |
| `t3` | Linux XFS (reflink=1) | 4.291 | 0.248 | **0.132** | 0.216 |
| `vscode` | macOS APFS | 21.139 | 5.668 | **1.667** | 2.335 |
| `vscode` | Linux Btrfs | 9.392 | 2.085 | **0.545** | 0.550 |
| `vscode` | Linux ext4 | 10.500 | 0.938 | **0.373** | 0.382 |
| `vscode` | Linux XFS (reflink=1) | 10.284 | 0.492 | **0.136** | 0.196 |
| `gutenberg` | macOS APFS | 48.070 | 16.452 | **6.358** | 6.681 |
| `gutenberg` | Linux Btrfs | 19.269 | 3.061 | 1.709 | **1.705** |
| `gutenberg` | Linux ext4 | 21.043 | 1.492 | **0.537** | 0.864 |
| `gutenberg` | Linux XFS (reflink=1) | 35.193 | 2.511 | **0.863** | 1.568 |

**New disk per worktree, MiB** (`df` delta for one fresh worktree with a warm cache)

| Project | Filesystem | npm install 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm install + npm-reflink |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 157 | 4.2 | 2.8 | **2.7** |
| `typescript` | Linux Btrfs | 181 | 6.1 | **3.8** | 3.9 |
| `typescript` | Linux ext4 | 188 | 9.7 | **5.0** | 5.1 |
| `typescript` | Linux XFS (reflink=1) | 187 | 2.9 | **1.5** | **1.5** |
| `t3` | macOS APFS | 537 | 7.1 | **5.6** | 5.7 |
| `t3` | Linux Btrfs | 516 | 8.4 | 7.5 | **7.4** |
| `t3` | Linux ext4 | 525 | 8.3 | **5.9** | 12.4 |
| `t3` | Linux XFS (reflink=1) | 528 | 2.6 | **2.2** | **2.2** |
| `vscode` | macOS APFS | 1723 | 17.1 | 11.5 | **11.4** |
| `vscode` | Linux Btrfs | 1729 | 26.8 | **15.8** | 16.4 |
| `vscode` | Linux ext4 | 1755 | 215 | **19.5** | **19.5** |
| `vscode` | Linux XFS (reflink=1) | 1755 | 9.0 | **4.4** | 4.6 |
| `gutenberg` | macOS APFS | 1671 | 53.9 | 36.5 | **34.5** |
| `gutenberg` | Linux Btrfs | 1581 | 87.6 | 55.1 | **54.4** |
| `gutenberg` | Linux ext4 | 1702 | 166 | **81.7** | 91.9 |
| `gutenberg` | Linux XFS (reflink=1) | 1662 | 27.6 | **12.5** | 14.4 |

<details><summary><b>Cold install with a lockfile</b> (CI without a cache)</summary>

| Project | Filesystem | npm ci 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm ci + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 4.107 | 3.513 | **2.813** | 3.558 |
| `typescript` | Linux Btrfs | 2.696 | **1.582** | 1.929 | 2.137 |
| `typescript` | Linux ext4 | 2.742 | **1.614** | 2.009 | 2.144 |
| `typescript` | Linux XFS (reflink=1) | 3.119 | **1.767** | 1.943 | 2.225 |
| `t3` | macOS APFS | 7.740 | 8.548 | **6.159** | 6.742 |
| `t3` | Linux Btrfs | 6.761 | 6.072 | **5.856** | 6.270 |
| `t3` | Linux ext4 | 7.988 | 5.997 | **5.871** | 6.337 |
| `t3` | Linux XFS (reflink=1) | 6.832 | 6.073 | **5.810** | 6.142 |
| `vscode` | macOS APFS | 30.381 | 32.373 | **26.425** | 27.519 |
| `vscode` | Linux Btrfs | 25.674 | 25.579 | **23.541** | 23.917 |
| `vscode` | Linux ext4 | 25.891 | 25.621 | **23.458** | 23.891 |
| `vscode` | Linux XFS (reflink=1) | 25.742 | 25.522 | **23.441** | 23.807 |
| `gutenberg` | macOS APFS | 49.130 | 39.313 | **27.439** | 34.412 |
| `gutenberg` | Linux Btrfs | 23.645 | 16.370 | **15.862** | 17.897 |
| `gutenberg` | Linux ext4 | 24.876 | 16.747 | **16.008** | 18.060 |
| `gutenberg` | Linux XFS (reflink=1) | 37.179 | 16.987 | **15.943** | 18.530 |

</details>

<details><summary><b>Install again, nothing changed</b> (running install again)</summary>

| Project | Filesystem | npm install 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 0.498 | 0.067 | **0.035** | 0.089 |
| `typescript` | Linux Btrfs | 0.304 | 0.033 | **0.007** | 0.036 |
| `typescript` | Linux ext4 | 0.307 | 0.035 | **0.007** | 0.037 |
| `typescript` | Linux XFS (reflink=1) | 0.402 | 0.041 | **0.012** | 0.049 |
| `t3` | macOS APFS | 0.382 | 0.044 | **0.022** | 0.066 |
| `t3` | Linux Btrfs | 0.238 | 0.029 | **0.006** | 0.037 |
| `t3` | Linux ext4 | 0.388 | 0.046 | **0.009** | 0.056 |
| `t3` | Linux XFS (reflink=1) | 0.238 | 0.030 | **0.007** | 0.038 |
| `vscode` | macOS APFS | 1.274 | **0.348** | 0.768 | 0.452 |
| `vscode` | Linux Btrfs | 0.663 | 0.075 | **0.029** | 0.065 |
| `vscode` | Linux ext4 | 0.647 | 0.080 | **0.021** | 0.058 |
| `vscode` | Linux XFS (reflink=1) | 0.641 | 0.066 | **0.022** | 0.052 |
| `gutenberg` | macOS APFS | 22.407 | 2.654 | **1.117** | 2.267 |
| `gutenberg` | Linux Btrfs | 9.308 | 0.520 | **0.120** | 0.278 |
| `gutenberg` | Linux ext4 | 11.518 | 0.583 | **0.129** | 0.253 |
| `gutenberg` | Linux XFS (reflink=1) | 15.662 | 0.871 | **0.174** | 0.383 |

</details>

<details><summary><b>Add dependencies to an installed project</b> (new dependencies in `package.json`, then `npm install`)</summary>

| Project | Filesystem | npm install 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 3.298 | 0.795 | **0.400** | 1.443 |
| `typescript` | Linux Btrfs | 1.170 | 0.378 | **0.078** | 0.456 |
| `typescript` | Linux ext4 | 1.168 | 0.380 | **0.052** | 0.428 |
| `typescript` | Linux XFS (reflink=1) | 1.968 | 0.501 | **0.101** | 0.644 |
| `t3` | macOS APFS | 1.638 | 0.702 | **0.137** | 0.463 |
| `t3` | Linux Btrfs | 1.201 | 0.491 | **0.110** | 0.432 |
| `t3` | Linux ext4 | 2.028 | 0.570 | **0.104** | 0.666 |
| `t3` | Linux XFS (reflink=1) | 1.237 | 0.466 | **0.072** | 0.427 |
| `vscode` | macOS APFS | 4.246 | 1.123 | **0.910** | 1.204 |
| `vscode` | Linux Btrfs | 2.018 | 0.609 | **0.167** | 0.700 |
| `vscode` | Linux ext4 | 1.659 | 0.695 | **0.075** | 0.682 |
| `vscode` | Linux XFS (reflink=1) | 1.636 | 0.668 | **0.061** | 0.668 |
| `gutenberg` | macOS APFS | 25.797 | 8.371 | **0.485** | 3.301 |
| `gutenberg` | Linux Btrfs | 11.076 | 3.342 | **0.270** | 1.875 |
| `gutenberg` | Linux ext4 | 13.612 | 4.791 | **0.178** | 2.038 |
| `gutenberg` | Linux XFS (reflink=1) | 20.808 | 4.879 | **0.283** | 3.235 |

</details>

<details><summary><b>Cold install without a lockfile</b> (a new project)</summary>

| Project | Filesystem | npm install 12.2.3 | pnpm 12.30.1 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 21.051 | 5.330 | **4.077** | 6.127 |
| `typescript` | Linux Btrfs | 14.081 | 3.185 | **3.180** | 3.948 |
| `typescript` | Linux ext4 | 14.422 | 3.298 | **3.099** | 3.928 |
| `typescript` | Linux XFS (reflink=1) | 15.000 | 3.407 | **3.185** | 4.541 |
| `t3` | macOS APFS | 21.180 | 10.195 | **7.820** | 10.696 |
| `t3` | Linux Btrfs | 14.081 | 7.992 | **7.255** | 8.351 |
| `t3` | Linux ext4 | 16.843 | 7.549 | **7.188** | 8.622 |
| `t3` | Linux XFS (reflink=1) | 14.514 | 7.438 | **7.129** | 8.387 |
| `vscode` | macOS APFS | 76.909 | **31.177** | 31.913 | 35.837 |
| `vscode` | Linux Btrfs | 58.908 | 27.794 | **27.579** | 28.273 |
| `vscode` | Linux ext4 | 59.452 | 27.439 | **27.111** | 28.320 |
| `vscode` | Linux XFS (reflink=1) | 59.761 | 27.291 | **27.092** | 28.181 |
| `gutenberg` | macOS APFS | 141.331 | 56.647 | **36.386** | 48.157 |
| `gutenberg` | Linux Btrfs | 82.321 | 23.700 | **20.939** | 25.519 |
| `gutenberg` | Linux ext4 | 83.844 | 22.597 | **20.127** | 25.880 |
| `gutenberg` | Linux XFS (reflink=1) | 100.908 | 23.970 | **20.690** | 28.574 |

</details>
<!-- BENCH:END -->

</details>

Run `npm-reflink doctor --benchmark` to [time your own project](docs/usage.md#benchmark-your-project).

## Documentation

- [How it works](docs/how-it-works.md): the hook, the Fast-Path Install, the Extract Hook, and the Package Store
- [Platforms and limitations](docs/platforms.md): what works where, and when npm-reflink falls back to npm
- [Usage](docs/usage.md): commands and environment variables
- [Install](docs/install.md): npm, the install script, and Cargo
- [Running the benchmarks](docs/benchmarks.md)
- [Glossary](GLOSSARY.md) and [design decisions](docs/adr/)
- [Releasing](docs/releasing.md), for maintainers

## License

[MIT](LICENSE)
