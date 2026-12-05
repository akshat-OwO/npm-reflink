<p align="center"><img src="assets/icon.svg" width="96" height="96" alt=""></p>

# npm-reflink

npm-reflink makes `npm ci` and `npm install` reuse one unpacked copy of each package across all your projects and worktrees.

> [!WARNING]
> npm-reflink is still very early, so expect issues. Bug reports are welcome at https://github.com/akshat-OwO/npm-reflink/issues.

## How it works

- `npm-reflink enable` adds a small hook to `NODE_OPTIONS`, so npm loads it on every install. You keep npm, your lockfile, and your commands.
- The first install of a package unpacks it once into the Package Store, `~/.npm-reflink`.
- Later installs build `node_modules` from the store with copy-on-write clones or hardlinks. A new worktree reuses those files instead of writing new copies.
- If npm-reflink can't handle a project, npm installs it as usual.

See [How it works](docs/how-it-works.md) for the details.

## Install

npm-reflink runs on macOS and Linux, on arm64 and x86_64, with npm 10, 11, or 12.

1. Install the binary:

   ```sh
   npm install --global npm-reflink
   ```

2. Add the hook to your shell profile:

   ```sh
   npm-reflink enable
   ```

3. Open a new shell.
4. Check the setup:

   ```sh
   npm-reflink doctor
   ```

For the install script or a source build, see [Install](docs/install.md).

## Use

Run `npm ci` and `npm install` as usual. Nothing goes in your project, and there is nothing to commit.

| To | Run |
| --- | --- |
| Skip npm-reflink for one command | `NPM_REFLINK=0 npm ci` |
| See why an install fell back to npm | `npm-reflink plan --all-reasons -- ci` |
| Show store size and hook status | `npm-reflink status` |
| Delete packages unused for 30 days | `npm-reflink gc` |
| Remove the hook from your shell profile | `npm-reflink disable` |

See [Usage](docs/usage.md) for every command and environment variable.

## Benchmarks

- **New worktree, warm cache:** 2× to 79× faster than npm, and faster than pnpm in most rows.
- **Cold, no lockfile** (a new project): 1.4× to 3.5× faster than npm, from [Resolution Prefetch](docs/how-it-works.md#resolution-prefetch). On macOS APFS it matches pnpm.
- **Cold, with a lockfile** (CI without a cache): up to 1.3× faster than `npm ci`, and faster than pnpm on `t3` and `vscode` on every filesystem.

<!-- BENCH:START -->
Median seconds over several runs, lower is better, fastest in **bold**; a dash means the run failed or wasn't measured. npm-reflink speeds up `npm install` and `npm ci` alike: these tables use `npm install`, except the cold one, which uses `npm ci` as CI does; the full report has both. npm-reflink at `1a0a1ad`; npm 11.21.3, pnpm 12.26.0, bun 1.4.5, node v26.14.0. Every install fetches from a recorded registry mirror over an emulated 50 ms, 200 Mbit/s link. Full tables, all six scenarios and the machines: [benchmark_2026-12-05_1850.md](benchmarks/benchmark_2026-12-05_1850.md).

**Fresh worktree, warm cache** (a new clone or worktree on a developer machine)

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 0.860 | 0.249 | **0.128** | 0.134 |
| `typescript` | Linux Btrfs | 1.025 | 0.221 | **0.072** | 0.098 |
| `typescript` | Linux XFS (reflink=1) | 1.968 | 0.143 | **0.020** | 0.072 |
| `typescript` | Linux ext4 | 1.463 | 0.129 | **0.023** | 0.069 |
| `t3` | macOS APFS | 2.553 | 0.290 | **0.204** | 0.210 |
| `t3` | Linux Btrfs | 4.028 | 0.155 | **0.101** | 0.114 |
| `t3` | Linux XFS (reflink=1) | 4.531 | 0.128 | **0.062** | 0.117 |
| `t3` | Linux ext4 | 4.092 | 0.113 | **0.091** | 0.138 |
| `vscode` | macOS APFS | 4.994 | 0.799 | 0.486 | **0.460** |
| `vscode` | Linux Btrfs | 6.308 | 0.648 | 0.311 | **0.282** |
| `vscode` | Linux XFS (reflink=1) | 11.318 | 0.378 | **0.077** | 0.144 |
| `vscode` | Linux ext4 | 8.627 | 0.298 | **0.098** | 0.157 |
| `gutenberg` | macOS APFS | 12.855 | 2.877 | **2.003** | 5.333 |
| `gutenberg` | Linux Btrfs | 13.011 | 1.727 | **0.907** | 5.127 |
| `gutenberg` | Linux XFS (reflink=1) | 25.258 | 0.985 | **0.304** | 10.846 |
| `gutenberg` | Linux ext4 | 17.779 | 0.843 | **0.274** | 6.241 |

**New disk per worktree, MiB** (`df` delta for one fresh worktree with a warm cache)

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + npm-reflink |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 158 | 5.1 | **3.4** | **3.4** |
| `typescript` | Linux Btrfs | 178 | 6.0 | **3.9** | 4.0 |
| `typescript` | Linux XFS (reflink=1) | 187 | 2.9 | **1.3** | 1.5 |
| `typescript` | Linux ext4 | 188 | 9.7 | **5.0** | 5.3 |
| `t3` | macOS APFS | 508 | 7.6 | **7.1** | 7.7 |
| `t3` | Linux Btrfs | 498 | 8.5 | **7.3** | 7.5 |
| `t3` | Linux XFS (reflink=1) | 530 | 2.7 | **2.2** | **2.2** |
| `t3` | Linux ext4 | 524 | 8.3 | **5.9** | 13.0 |
| `vscode` | macOS APFS | 1652 | 20.1 | **13.5** | 13.7 |
| `vscode` | Linux Btrfs | – | – | – | – |
| `vscode` | Linux XFS (reflink=1) | 1757 | 10.9 | **4.7** | 5.3 |
| `vscode` | Linux ext4 | 1754 | 215 | **19.4** | 168 |
| `gutenberg` | macOS APFS | 1648 | 63.6 | **27.3** | 45.1 |
| `gutenberg` | Linux Btrfs | 1574 | 86.2 | **54.3** | 66.9 |
| `gutenberg` | Linux XFS (reflink=1) | 1670 | 35.0 | **15.9** | 21.3 |
| `gutenberg` | Linux ext4 | 1702 | 166 | **81.7** | 150 |

<details><summary><b>Cold install with a lockfile</b> (CI without a cache)</summary>

| Project | Filesystem | npm ci 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm ci + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 2.066 | 2.204 | **1.503** | 1.783 |
| `typescript` | Linux Btrfs | 2.424 | 2.094 | **1.880** | 2.123 |
| `typescript` | Linux XFS (reflink=1) | 2.928 | 2.156 | **1.925** | 2.329 |
| `typescript` | Linux ext4 | 2.613 | 2.117 | **1.927** | 2.210 |
| `t3` | macOS APFS | 5.922 | 7.461 | **5.644** | 5.884 |
| `t3` | Linux Btrfs | 6.676 | 6.955 | **5.549** | 5.790 |
| `t3` | Linux XFS (reflink=1) | 6.852 | 6.963 | **5.749** | 6.070 |
| `t3` | Linux ext4 | 6.523 | 6.911 | **5.759** | 6.024 |
| `vscode` | macOS APFS | 23.362 | 25.349 | **22.092** | 22.659 |
| `vscode` | Linux Btrfs | 25.560 | 26.670 | **23.364** | 24.290 |
| `vscode` | Linux XFS (reflink=1) | 26.032 | 27.017 | **23.493** | 24.372 |
| `vscode` | Linux ext4 | 25.257 | 26.785 | **23.455** | 24.148 |
| `gutenberg` | macOS APFS | 20.180 | 18.451 | **15.171** | 20.109 |
| `gutenberg` | Linux Btrfs | 21.071 | 17.887 | **15.718** | 20.679 |
| `gutenberg` | Linux XFS (reflink=1) | 29.790 | – | **15.894** | 28.865 |
| `gutenberg` | Linux ext4 | 23.082 | 17.961 | **15.848** | 22.694 |

</details>

<details><summary><b>Install again, nothing changed</b> (running install again)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 0.211 | 0.043 | **0.025** | 0.040 |
| `typescript` | Linux Btrfs | 0.185 | 0.013 | **0.004** | 0.025 |
| `typescript` | Linux XFS (reflink=1) | 0.443 | 0.031 | **0.007** | 0.043 |
| `typescript` | Linux ext4 | 0.277 | 0.026 | **0.008** | 0.032 |
| `t3` | macOS APFS | 0.164 | 0.031 | **0.019** | 0.036 |
| `t3` | Linux Btrfs | 0.152 | 0.010 | **0.002** | 0.019 |
| `t3` | Linux XFS (reflink=1) | 0.354 | 0.026 | **0.005** | 0.039 |
| `t3` | Linux ext4 | 0.224 | 0.020 | **0.005** | 0.030 |
| `vscode` | macOS APFS | 0.362 | **0.041** | 0.042 | 0.050 |
| `vscode` | Linux Btrfs | 0.366 | 0.023 | **0.009** | 0.027 |
| `vscode` | Linux XFS (reflink=1) | 0.901 | 0.044 | **0.023** | 0.062 |
| `vscode` | Linux ext4 | 0.544 | 0.034 | **0.022** | 0.047 |
| `gutenberg` | macOS APFS | 5.737 | 0.458 | **0.096** | 5.910 |
| `gutenberg` | Linux Btrfs | 7.617 | 0.318 | **0.085** | 6.472 |
| `gutenberg` | Linux XFS (reflink=1) | 15.723 | 0.492 | **0.135** | 15.766 |
| `gutenberg` | Linux ext4 | 8.483 | 0.416 | **0.105** | 8.595 |

</details>

<details><summary><b>Add dependencies to an installed project</b> (new dependencies in `package.json`, then `npm install`)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 1.092 | 0.202 | **0.124** | 0.367 |
| `typescript` | Linux Btrfs | 1.171 | 0.123 | **0.047** | 0.306 |
| `typescript` | Linux XFS (reflink=1) | 1.448 | 0.167 | **0.038** | 0.731 |
| `typescript` | Linux ext4 | 1.147 | 0.142 | **0.055** | 0.466 |
| `t3` | macOS APFS | 0.735 | 0.192 | **0.097** | 0.315 |
| `t3` | Linux Btrfs | 1.128 | 0.124 | **0.039** | 0.278 |
| `t3` | Linux XFS (reflink=1) | 1.333 | 0.176 | **0.035** | 0.603 |
| `t3` | Linux ext4 | 1.137 | 0.157 | **0.052** | 0.418 |
| `vscode` | macOS APFS | 1.053 | 0.350 | **0.259** | 0.531 |
| `vscode` | Linux Btrfs | 1.398 | 0.228 | **0.065** | 0.593 |
| `vscode` | Linux XFS (reflink=1) | 1.939 | 0.473 | **0.062** | 1.204 |
| `vscode` | Linux ext4 | 1.431 | 0.351 | **0.080** | 0.764 |
| `gutenberg` | macOS APFS | 7.957 | 1.664 | **0.200** | 6.710 |
| `gutenberg` | Linux Btrfs | 10.224 | 1.552 | **0.198** | 8.245 |
| `gutenberg` | Linux XFS (reflink=1) | 18.654 | 3.098 | **0.167** | 15.971 |
| `gutenberg` | Linux ext4 | 10.722 | 2.399 | **0.135** | 9.193 |

</details>

<details><summary><b>Cold install without a lockfile</b> (a new project)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 10.416 | 3.972 | **3.120** | 3.910 |
| `typescript` | Linux Btrfs | 14.233 | 3.702 | **3.127** | 4.011 |
| `typescript` | Linux XFS (reflink=1) | 11.878 | 3.712 | **3.056** | 5.717 |
| `typescript` | Linux ext4 | 10.678 | 3.699 | **3.055** | 4.642 |
| `t3` | macOS APFS | 11.160 | 8.473 | **6.987** | 7.978 |
| `t3` | Linux Btrfs | 14.310 | 7.937 | **6.911** | 8.025 |
| `t3` | Linux XFS (reflink=1) | 13.366 | 7.994 | **7.034** | 9.424 |
| `t3` | Linux ext4 | 12.243 | 7.897 | **7.049** | 8.329 |
| `vscode` | macOS APFS | 47.726 | 26.630 | **25.977** | 26.940 |
| `vscode` | Linux Btrfs | 59.601 | 28.139 | **27.219** | 28.529 |
| `vscode` | Linux XFS (reflink=1) | 53.257 | 28.105 | **27.092** | 31.394 |
| `vscode` | Linux ext4 | 49.701 | 28.082 | **27.055** | 29.043 |
| `gutenberg` | macOS APFS | 59.721 | 29.155 | **21.321** | 28.961 |
| `gutenberg` | Linux Btrfs | 80.633 | 24.526 | **20.540** | 28.678 |
| `gutenberg` | Linux XFS (reflink=1) | 76.178 | 24.844 | **20.117** | 43.481 |
| `gutenberg` | Linux ext4 | 63.293 | 23.930 | **20.005** | 32.641 |

</details>
<!-- BENCH:END -->

To time npm-reflink on your own project, run `npm-reflink doctor --benchmark`. [Running the benchmarks](docs/benchmarks.md) explains how these numbers are made.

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
