<p align="center"><img src="assets/icon.svg" width="96" height="96" alt=""></p>

# npm-reflink

npm-reflink makes `npm ci` and `npm install` reuse packages that are already on your disk. It keeps one unpacked copy of every package you've installed, and builds each project's `node_modules` from those copies with copy-on-write clones or hardlinks.

You keep npm, your lockfile, and your commands. npm still fetches from the registry. npm-reflink only changes how packages get onto the disk.

It pays off when you install the same dependencies again and again, as you do with many git worktrees or clones of one repository. On macOS, a fresh worktree of `microsoft/TypeScript` installs in 0.31 s instead of 0.90 s and takes 3.5 MiB of new disk instead of 158 MiB.

## Install

```sh
npm install --global npm-reflink
npm-reflink enable
```

Then open a new shell. Your projects need no changes. There's no config file, nothing in `package.json`, and nothing to commit. `enable` sets `NODE_OPTIONS` in your shell profile, so `npm ci` and `npm install` go through npm-reflink when they run from that shell. npm started by an IDE, a service, or another user without that setting runs as plain npm.

`npm-reflink doctor` checks the setup. `NPM_REFLINK=0 npm ci` skips npm-reflink for one command, and `npm-reflink disable` removes it.

It runs on macOS and Linux (arm64 and x86_64) with npm 10 to 12. For the install script or a source build, see [docs/install.md](docs/install.md).

## Benchmarks

![Install time and new disk per worktree for npm ci, npm with npm-reflink, pnpm, and bun on macOS APFS, Linux Btrfs, XFS, and ext4](benchmarks/benchmark_2026-11-29_1554.svg)

The chart is a fresh worktree of `microsoft/TypeScript` with a warm cache or store and `--ignore-scripts`. There, npm-reflink is 3 to 34 times faster than `npm ci`, and its disk use per worktree is within a few MiB of pnpm and bun everywhere except Btrfs. bun is still faster. On `microsoft/vscode`, where npm-reflink falls back to npm's install with the Extract Hook, it's 2.75 times faster. Cold installs, with empty caches, showed no consistent speedup in this run, which timed each cold case once. npm-reflink was slightly faster than `npm ci` on Btrfs and XFS, slightly slower on APFS, and 2.4 times slower on ext4. The full tables, including `microsoft/vscode`, are in [benchmarks/benchmark_2026-11-29_1554.md](benchmarks/benchmark_2026-11-29_1554.md). Older runs live in [benchmarks/](benchmarks/).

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
