<p align="center"><img src="assets/icon.svg" width="96" height="96" alt=""></p>

# npm-reflink

npm-reflink makes `npm ci` and `npm install` reuse packages that are already on your disk. It keeps one unpacked copy of every package you've installed, and builds each project's `node_modules` from those copies with copy-on-write clones or hardlinks.

You keep npm, your lockfile, and your commands. npm still fetches from the registry. npm-reflink only changes how packages get onto the disk.

It pays off when you install the same dependencies again and again, as you do with many git worktrees or clones of one repository. On macOS, a fresh worktree of `microsoft/TypeScript` installs in 0.13 s instead of 0.84 s and takes 3.4 MiB of new disk instead of 159 MiB.

## Install

```sh
npm install --global npm-reflink
npm-reflink enable
```

Then open a new shell. Your projects need no changes. There's no config file, nothing in `package.json`, and nothing to commit. `enable` sets `NODE_OPTIONS` in your shell profile, so `npm ci` and `npm install` go through npm-reflink when they run from that shell. npm started by an IDE, a service, or another user without that setting runs as plain npm.

`npm-reflink doctor` checks the setup. `NPM_REFLINK=0 npm ci` skips npm-reflink for one command, and `npm-reflink disable` removes it.

It runs on macOS and Linux (arm64 and x86_64) with npm 10 to 12. For the install script or a source build, see [docs/install.md](docs/install.md).

## Benchmarks

![Install time and new disk per worktree for npm ci, npm with npm-reflink, pnpm, and bun on macOS APFS, Linux Btrfs, XFS, and ext4](benchmarks/benchmark_2026-12-03_0833.svg)

The chart is a fresh worktree of `microsoft/TypeScript` with a warm cache or store and `--ignore-scripts`. There, npm-reflink is 7 to 33 times faster than `npm ci`, beats `pnpm` on all four filesystems, and takes 1.6 to 5.3 MiB of new disk per worktree (within 0.4 MiB of `bun` across both npm commands, and within 0.3 MiB for `npm ci`). It beats `bun` on macOS APFS and lands within 5 to 13 ms of `bun` on Linux. On `microsoft/vscode` (macOS APFS), where npm-reflink also takes the Fast-Path Install, it installs a fresh worktree in 0.39 s instead of 5.20 s (13 times faster than `npm ci`, faster than both `pnpm` and `bun`) using 13.8 MiB instead of 1,636 MiB. Cold installs, with empty caches, were timed once per case, so a consistent speedup remains unestablished; in these single runs, `npm ci + npm-reflink` measured slightly faster than `npm ci` on `microsoft/TypeScript` across all four filesystems and 47.3 s against 47.0 s on `microsoft/vscode`. The full tables, including `microsoft/vscode` and repeat no-op timings, are in [benchmarks/benchmark_2026-12-03_0833.md](benchmarks/benchmark_2026-12-03_0833.md). Older runs live in [benchmarks/](benchmarks/).

## Documentation

- [How it works](docs/how-it-works.md): the hook, the Fast-Path Install, the Extract Hook, and the Package Store
- [Usage](docs/usage.md): commands and environment variables
- [Installing](docs/install.md): npm, the install script, and Cargo
- [Platforms and limitations](docs/platforms.md)
- [Running the benchmarks](docs/benchmarks.md): the Lima sandbox and `scripts/bench.sh`
- [Glossary](GLOSSARY.md) and [design decisions](docs/adr/)
- [Releasing](docs/releasing.md)

## License

[MIT](LICENSE)
