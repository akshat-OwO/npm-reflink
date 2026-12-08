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

- **New worktree, warm cache:** 6× to 31× faster than npm, and faster than pnpm in every row.
- **Cold, no lockfile** (a new project): 1.5× to 3.5× faster than npm, from [Resolution Prefetch](docs/how-it-works.md#resolution-prefetch). On macOS APFS it is faster than pnpm on every project.
- **Cold, with a lockfile** (CI without a cache): up to 1.3× faster than `npm ci`, and faster than pnpm on `typescript` and `t3` on every filesystem.

<!-- BENCH:START -->
Median seconds over several runs, lower is better, fastest in **bold**; a dash means the run failed or wasn't measured. npm-reflink speeds up `npm install` and `npm ci` alike: these tables use `npm install`, except the cold one, which uses `npm ci` as CI does; the full report has both. npm-reflink at `608aeec` (0.4.0 also ships #127 and #128, which cut warm-path time further; the report's notes have those timings); npm 11.21.3, pnpm 12.26.0, bun 1.4.5, node v26.14.0. Every install fetches from a recorded registry mirror over an emulated 50 ms, 200 Mbit/s link. Full tables, all six scenarios and the machines: [benchmark_2026-12-08_0525.md](benchmarks/benchmark_2026-12-08_0525.md).

**Fresh worktree, warm cache** (a new clone or worktree on a developer machine)

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 0.839 | 0.237 | **0.131** | 0.140 |
| `typescript` | Linux Btrfs | 1.586 | 0.808 | **0.096** | 0.146 |
| `typescript` | Linux XFS (reflink=1) | 1.878 | 0.233 | **0.044** | 0.119 |
| `typescript` | Linux ext4 | 1.386 | 0.234 | **0.079** | 0.117 |
| `t3` | macOS APFS | 2.311 | 0.290 | **0.195** | 0.213 |
| `t3` | Linux Btrfs | 3.992 | 0.263 | **0.148** | 0.206 |
| `t3` | Linux XFS (reflink=1) | 3.073 | 0.162 | **0.050** | 0.116 |
| `t3` | Linux ext4 | 3.902 | 0.232 | **0.120** | 0.168 |
| `vscode` | macOS APFS | 4.919 | 0.820 | 0.493 | **0.457** |
| `vscode` | Linux Btrfs | 11.725 | 1.429 | **0.418** | 0.485 |
| `vscode` | Linux XFS (reflink=1) | 12.243 | 0.547 | **0.109** | 0.398 |
| `vscode` | Linux ext4 | 10.207 | 0.872 | **0.434** | 0.657 |
| `gutenberg` | macOS APFS | 11.857 | 3.007 | 2.037 | **1.709** |
| `gutenberg` | Linux Btrfs | 21.106 | 2.747 | **1.256** | 1.502 |
| `gutenberg` | Linux XFS (reflink=1) | 18.418 | 1.800 | **0.451** | 1.405 |
| `gutenberg` | Linux ext4 | 21.477 | 2.573 | **1.501** | 2.172 |

**New disk per worktree, MiB** (`df` delta for one fresh worktree with a warm cache)

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + npm-reflink |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 158 | 4.9 | **3.3** | 3.4 |
| `typescript` | Linux Btrfs | 181 | 6.1 | **3.9** | 4.0 |
| `typescript` | Linux XFS (reflink=1) | 188 | 3.0 | **1.4** | 1.5 |
| `typescript` | Linux ext4 | 185 | 11.6 | **6.1** | 6.7 |
| `t3` | macOS APFS | 510 | 7.6 | 6.8 | **6.7** |
| `t3` | Linux Btrfs | 515 | 8.4 | **7.5** | 7.6 |
| `t3` | Linux XFS (reflink=1) | 530 | 2.7 | **2.2** | **2.2** |
| `t3` | Linux ext4 | 554 | 16.3 | **13.3** | 15.9 |
| `vscode` | macOS APFS | 1650 | 20.1 | **13.7** | 13.8 |
| `vscode` | Linux Btrfs | 1736 | 26.9 | **16.0** | 18.5 |
| `vscode` | Linux XFS (reflink=1) | 1757 | 11.0 | **4.9** | 5.9 |
| `vscode` | Linux ext4 | 1994 | 223 | **24.0** | 174 |
| `gutenberg` | macOS APFS | 1648 | 62.8 | 45.0 | **41.7** |
| `gutenberg` | Linux Btrfs | 1594 | 86.7 | **55.0** | 66.3 |
| `gutenberg` | Linux XFS (reflink=1) | 1671 | 35.2 | **15.7** | 20.4 |
| `gutenberg` | Linux ext4 | 1903 | 190 | **91.5** | 147 |

<details><summary><b>Cold install with a lockfile</b> (CI without a cache)</summary>

| Project | Filesystem | npm ci 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm ci + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 2.074 | 2.829 | **1.502** | 1.766 |
| `typescript` | Linux Btrfs | 3.084 | 3.547 | **1.940** | 2.328 |
| `typescript` | Linux XFS (reflink=1) | 2.712 | 2.921 | **1.928** | 2.246 |
| `typescript` | Linux ext4 | 2.668 | 2.962 | **1.942** | 2.319 |
| `t3` | macOS APFS | 5.909 | 7.485 | **5.644** | 5.866 |
| `t3` | Linux Btrfs | 6.684 | 7.669 | **5.807** | 6.464 |
| `t3` | Linux XFS (reflink=1) | 6.348 | 7.384 | **5.761** | 6.080 |
| `t3` | Linux ext4 | 6.670 | 7.079 | **5.809** | 6.229 |
| `vscode` | macOS APFS | 23.364 | 25.269 | **22.097** | 22.670 |
| `vscode` | Linux Btrfs | 26.114 | 27.506 | **23.660** | 28.942 |
| `vscode` | Linux XFS (reflink=1) | 26.214 | 28.829 | **23.514** | 24.379 |
| `vscode` | Linux ext4 | 26.152 | 27.764 | **23.950** | 25.029 |
| `gutenberg` | macOS APFS | 20.166 | 19.326 | **15.187** | 20.053 |
| `gutenberg` | Linux Btrfs | 25.017 | 23.101 | **17.194** | 25.994 |
| `gutenberg` | Linux XFS (reflink=1) | 24.670 | – | **15.896** | 22.376 |
| `gutenberg` | Linux ext4 | 24.554 | 19.766 | **16.125** | 24.922 |

</details>

<details><summary><b>Install again, nothing changed</b> (running install again)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 0.184 | 0.040 | **0.022** | 0.040 |
| `typescript` | Linux Btrfs | 0.279 | 0.030 | **0.008** | 0.032 |
| `typescript` | Linux XFS (reflink=1) | 0.304 | 0.081 | **0.011** | 0.055 |
| `typescript` | Linux ext4 | 0.294 | 0.025 | **0.006** | 0.031 |
| `t3` | macOS APFS | 0.160 | 0.028 | **0.018** | 0.033 |
| `t3` | Linux Btrfs | 0.199 | 0.035 | **0.004** | 0.028 |
| `t3` | Linux XFS (reflink=1) | 0.159 | 0.022 | **0.004** | 0.026 |
| `t3` | Linux ext4 | 0.200 | 0.022 | **0.004** | 0.029 |
| `vscode` | macOS APFS | 0.358 | **0.040** | 0.041 | 0.050 |
| `vscode` | Linux Btrfs | 0.661 | 0.120 | **0.026** | 0.049 |
| `vscode` | Linux XFS (reflink=1) | 0.515 | 0.073 | **0.021** | 0.055 |
| `vscode` | Linux ext4 | 0.529 | 0.044 | **0.025** | 0.054 |
| `gutenberg` | macOS APFS | 5.731 | 0.455 | **0.096** | 0.209 |
| `gutenberg` | Linux Btrfs | 8.460 | 0.526 | **0.104** | 0.233 |
| `gutenberg` | Linux XFS (reflink=1) | 9.365 | 0.419 | **0.089** | 0.237 |
| `gutenberg` | Linux ext4 | 9.587 | 0.548 | **0.111** | 0.271 |

</details>

<details><summary><b>Add dependencies to an installed project</b> (new dependencies in `package.json`, then `npm install`)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 1.069 | 0.226 | **0.122** | 0.310 |
| `typescript` | Linux Btrfs | 1.071 | 0.424 | **0.060** | 0.493 |
| `typescript` | Linux XFS (reflink=1) | 2.053 | 1.810 | **0.247** | 1.460 |
| `typescript` | Linux ext4 | 1.363 | 0.249 | **0.094** | 0.486 |
| `t3` | macOS APFS | 0.707 | 0.185 | **0.098** | 0.283 |
| `t3` | Linux Btrfs | 1.541 | 0.292 | **0.075** | 0.390 |
| `t3` | Linux XFS (reflink=1) | 0.865 | 0.291 | **0.057** | 0.469 |
| `t3` | Linux ext4 | 1.288 | 0.200 | **0.067** | 0.384 |
| `vscode` | macOS APFS | 0.953 | 0.339 | **0.265** | 0.513 |
| `vscode` | Linux Btrfs | 1.862 | 0.831 | **0.129** | 0.921 |
| `vscode` | Linux XFS (reflink=1) | 2.332 | 1.325 | **0.164** | 1.152 |
| `vscode` | Linux ext4 | 1.707 | 0.659 | **0.145** | 0.906 |
| `gutenberg` | macOS APFS | 8.006 | 1.723 | **0.202** | 6.600 |
| `gutenberg` | Linux Btrfs | 12.298 | 3.195 | **0.196** | 9.568 |
| `gutenberg` | Linux XFS (reflink=1) | 15.047 | 3.243 | **0.115** | 8.406 |
| `gutenberg` | Linux ext4 | 12.794 | 3.123 | **0.190** | 9.517 |

</details>

<details><summary><b>Cold install without a lockfile</b> (a new project)</summary>

| Project | Filesystem | npm install 11.21.3 | pnpm 12.26.0 | bun 1.4.5 | npm install + **npm-reflink** |
| --- | --- | ---: | ---: | ---: | ---: |
| `typescript` | macOS APFS | 10.662 | 4.746 | **3.128** | 3.719 |
| `typescript` | Linux Btrfs | 14.221 | 4.911 | **3.150** | 4.455 |
| `typescript` | Linux XFS (reflink=1) | 14.864 | 5.054 | **3.254** | 4.264 |
| `typescript` | Linux ext4 | 14.178 | 4.636 | **3.143** | 4.127 |
| `t3` | macOS APFS | 11.360 | 8.503 | **6.984** | 7.832 |
| `t3` | Linux Btrfs | 14.042 | 8.107 | **7.155** | 8.170 |
| `t3` | Linux XFS (reflink=1) | 14.020 | 8.634 | **7.021** | 8.012 |
| `t3` | Linux ext4 | 15.331 | 8.227 | **7.125** | 8.353 |
| `vscode` | macOS APFS | 48.174 | 26.571 | **25.981** | 26.418 |
| `vscode` | Linux Btrfs | 62.511 | 29.517 | **29.347** | 29.748 |
| `vscode` | Linux XFS (reflink=1) | 61.414 | 29.416 | **27.436** | 31.313 |
| `vscode` | Linux ext4 | 61.497 | 28.478 | **28.131** | 28.997 |
| `gutenberg` | macOS APFS | 60.288 | 30.704 | **21.380** | 27.539 |
| `gutenberg` | Linux Btrfs | 109.386 | 29.981 | **21.571** | 35.320 |
| `gutenberg` | Linux XFS (reflink=1) | 86.880 | 28.127 | **21.336** | 33.107 |
| `gutenberg` | Linux ext4 | 85.010 | 27.589 | **21.791** | 35.333 |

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
