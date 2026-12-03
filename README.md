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

![Install time and new disk per worktree for npm ci, npm with npm-reflink, pnpm, and bun on macOS APFS, Linux Btrfs, XFS, and ext4](benchmarks/benchmark_2026-12-03_1745.svg)

The chart is a fresh worktree of `microsoft/TypeScript` with a warm cache or store and `--ignore-scripts`, installed from a recorded copy of the npm registry over an emulated 50 ms, 200 Mbit/s link. There, npm-reflink is 5 to 30 times faster than `npm ci`, beats `pnpm` on all four filesystems, and takes 1.4 to 5.3 MiB of new disk per worktree instead of 158 to 185 MiB (within 0.3 MiB of `bun`). `bun` is 24 to 41 ms faster on APFS, XFS and ext4 and ties it on Btrfs. On `microsoft/vscode` (macOS APFS), npm-reflink installs a fresh worktree in 0.45 s instead of 5.71 s (faster than both `pnpm` and `bun`) using 14.0 MiB instead of 1,638 MiB. With an empty cache and a lockfile, npm-reflink is 13 to 15% faster than `npm ci` on `microsoft/TypeScript`, within 1% on `microsoft/vscode`, and slower on two projects, which [#76](https://github.com/akshat-OwO/npm-reflink/issues/76) and [#77](https://github.com/akshat-OwO/npm-reflink/issues/77) track. The full tables, with six scenarios on four projects, are in [benchmarks/benchmark_2026-12-03_1745.md](benchmarks/benchmark_2026-12-03_1745.md). Older runs live in [benchmarks/](benchmarks/). To time npm-reflink on your own project, run `npm-reflink doctor --benchmark`.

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
