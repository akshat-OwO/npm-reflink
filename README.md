<img src="assets/icon.svg" width="64" height="64" alt="">

# npm-reflink

npm-reflink keeps one machine-wide Package Store of unpacked npm packages and builds each
project's `node_modules` from it with copy-on-write clones or hardlinks. You keep running
`npm ci` and `npm install`. npm-reflink does not replace npm, change its commands, or fetch from
the registry itself.

Use it if you install the same dependencies in many git worktrees or repositories. A repeat
install then shares files that are already on disk instead of unpacking every tarball again.

## How it works

`npm-reflink enable` writes a small preload script, `~/.npm-reflink/hook.cjs`, and adds
`--require <hook>` to `NODE_OPTIONS` in your shell profile. Node loads the hook in every process,
and the hook returns at once unless the process is npm running `ci`, `clean-install`,
`install`, `i`, or `add` (or `update`, which uses the Extract Hook only). See
[ADR 0001](docs/adr/0001-node-options-interception.md) for why the hook uses `NODE_OPTIONS`.

**Fast-Path Install.** Before npm's Arborist loads, the hook asks the `npm-reflink` binary to
check whether `package-lock.json` (lockfile version 2 or 3) is in sync with `package.json` and
whether every package in it is a registry package with a SHA-512 integrity. If the check passes
and every package is in the Package Store, the binary writes the whole `node_modules` tree,
`.bin` links, and npm's Hidden Lockfile (`node_modules/.package-lock.json`), then swaps the new
tree into place in one step. The hook then runs the lifecycle scripts that npm would run, with
npm's own lifecycle code, and prints npm's usual summary line. Anything the check does not cover
makes the install fall back to npm's normal install, with the Extract Hook, before
`node_modules` changes. Examples are unsupported flags or config, positional
package arguments, `install-strategy=linked`, bundled dependencies, and npm 12 manifest
extensions. Run with `NPM_REFLINK_DEBUG=1` to see the reason.

**Extract Hook.** When npm runs its normal install, the hook replaces npm's `pacote.extract` for
that process. Each package npm would unpack is materialized from the Package Store if it is
there. Otherwise npm extracts it as usual and npm-reflink adds it to the store afterwards
(Ingestion). The hook talks to one long-running `npm-reflink worker` process over stdio for the
whole install ([ADR 0003](docs/adr/0003-single-binary-stdio-worker-bridge.md)).

**Package Store.** Store Entries are read-only, unpacked package directories, keyed by the
package's SHA-512 integrity. They live in `~/.npm-reflink` (or `$NPM_REFLINK_DIR`). On a store
miss, npm-reflink first unpacks the tarball from npm's own cache (`_cacache`) if it is there.
True network misses go to npm ([ADR 0002](docs/adr/0002-delegate-network-fetches-to-npm.md)).

Materialization uses the fastest method the filesystem supports:

| Filesystem | Method |
| --- | --- |
| macOS APFS | `clonefile` of each package directory |
| Linux Btrfs, XFS with `reflink=1` | `FICLONE` per file |
| Other filesystems (ext4, tmpfs) | hardlinks to the read-only Store Entry. Packages with install scripts get a real copy, so a script never writes to the store. |
| Store and project on different devices | real copy |

For the clone and hardlink methods to work, the store and the project must be on the same
filesystem. Point `NPM_REFLINK_DIR` at a directory on that filesystem if your projects live on
another volume.

If the hook or the binary fails, the install falls back to plain npm.

## Install

Pick one of these methods.

**npm**

```sh
npm install --global npm-reflink
```

The package has prebuilt binaries for every supported platform. The `npm-reflink` command on
your `PATH` is a small Node launcher that runs the native binary. The hook never uses the
launcher: `enable` records the path of the native binary itself, so installs do not pay for an
extra Node startup.

**Install script**

```sh
curl -fsSL https://raw.githubusercontent.com/akshat-OwO/npm-reflink/main/install.sh | sh
```

The script downloads the binary for your platform from the latest GitHub Release, verifies its
SHA-256 checksum, and installs it to `~/.local/bin`. To change this, set these variables:

- `NPM_REFLINK_VERSION`: the release to install, for example `0.1.0`.
- `NPM_REFLINK_INSTALL_DIR`: the directory for the binary.

**Cargo**

```sh
cargo install --locked --git https://github.com/akshat-OwO/npm-reflink --tag v0.1.0 npm-reflink-cli
```

Builds from source. The Rust version is pinned in `rust-toolchain.toml`. Release versions are
stamped at build time and are not committed, so a source build reports version `0.0.0`.

## Enable and disable

```sh
npm-reflink enable     # write the hook, add it to your shell profiles
npm-reflink disable    # remove the blocks that enable added
```

After `enable`, open a new shell. `enable` edits `~/.zshrc` (or `$ZDOTDIR/.zshrc`), `~/.bashrc`,
or `~/.config/fish/conf.d/npm-reflink.fish`. It edits your login shell's profile and the profile
of each shell that already has one. Use `--shell zsh|bash|fish` to choose the shells, or
`--print` to print the snippet without writing files. Run `enable` again after you move or
reinstall the binary, so the hook records the new path.

Other commands:

- `npm-reflink status` shows Package Store usage and whether the hook is active in this shell.
- `npm-reflink doctor` checks the binary and hook versions, `NODE_OPTIONS`, the store, clone
  support between the store and the current directory, and npm. It explains how to fix each
  problem.
- `npm-reflink gc [--older-than 30d] [--dry-run]` deletes Store Entries that were not used
  recently. If an install is using the store, `gc` deletes nothing and reports that the store
  is busy.

## Environment variables

| Variable | Effect |
| --- | --- |
| `NPM_REFLINK=0` | Turns the hook off for that process. npm runs unchanged. |
| `NPM_REFLINK_DIR` | Package Store location. The default is `~/.npm-reflink`. |
| `NPM_REFLINK_DEBUG=1` | Prints the hook's decisions and timings to stderr, for example `fast-path status=fallback reason="cache-miss"`. |

## Supported platforms

| OS | Architectures | Notes |
| --- | --- | --- |
| macOS | arm64, x86_64 | |
| Linux | arm64, x86_64 | glibc 2.17 or later, or musl (static binary) |

npm 10, 11, and 12 are tested in CI. The npm package needs Node.js 18 or later.

## Benchmarks

[`docs/benchmarks.md`](docs/benchmarks.md) has the harness (`scripts/bench.sh`), the method,
and every scenario. These numbers come from its quick pass on 2026-11-29. Times are `hyperfine`
means. "Fresh worktree" is a new `git worktree` with a warm cache or store, which is the case
npm-reflink is built for. "New disk" is the `df` block delta for that worktree.

`microsoft/TypeScript` (395 packages, about 153 to 185 MiB of `node_modules`). npm-reflink takes
the Fast-Path Install on every filesystem:

| Filesystem | `npm ci` | `pnpm` | `bun` | npm-reflink | New disk: `npm ci` | New disk: npm-reflink |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| macOS APFS | 0.901 s | 0.331 s | 0.236 s | **0.306 s** | 157.8 MiB | **3.5 MiB** |
| Linux Btrfs (Lima) | 0.988 s | 0.204 s | 0.073 s | **0.131 s** | 179.2 MiB | **19.1 MiB** |
| Linux XFS `reflink=1` (Lima) | 1.079 s | 0.079 s | 0.032 s | **0.101 s** | 183.7 MiB | **4.0 MiB** |
| Linux ext4 (Lima) | 1.062 s | 0.080 s | 0.018 s | **0.031 s** | 184.6 MiB | **5.3 MiB** |

`microsoft/vscode` 1.148.0 on macOS APFS (root `package.json`, 1,471 packages, 1.6 GiB of
`node_modules`). VS Code now uses pnpm, so the harness generates a `package-lock.json` for it,
and npm needs `legacy-peer-deps=true` for that tree. The Fast-Path Install does not support
that setting, so npm installs and the Extract Hook serves every package from the Package Store:

| | `npm ci` | `pnpm` | `bun` | npm-reflink |
| --- | ---: | ---: | ---: | ---: |
| Fresh worktree | 5.208 s | 0.882 s | 0.523 s | **1.894 s** |
| New disk | 1,646.9 MiB | 19.8 MiB | 13.3 MiB | **14.3 MiB** |

npm-reflink keeps `npm ci` and its lockfile, and its disk use per worktree is close to pnpm's and
bun's. It does not beat them on time. A cold install, with empty caches, is not faster than
`npm ci`: npm still fetches every tarball, and npm-reflink also adds each package to the store. In
this pass a cold install took 0.93 to 1.06 times as long as `npm ci`, except on ext4, where it took
2.4 times as long (one run each).

## Limitations

- Windows is not supported yet. Support is planned for v2.
- Projects with `install-strategy=linked` (in `.npmrc` or as a flag) never use the Fast-Path
  Install. npm builds the tree, and the Extract Hook serves packages from the Package Store.
- The Fast-Path Install accepts only registry packages with a SHA-512 integrity. A lockfile with
  git, file, or remote tarball dependencies falls back to npm, and the Extract Hook still
  serves the registry packages.
- On filesystems without copy-on-write clones, hardlinked files keep the Store Entry's read-only
  modes, not the `0644` and `0755` modes that npm writes.

## Contributing

- [`GLOSSARY.md`](GLOSSARY.md) defines the domain terms used here.
- [`docs/adr/`](docs/adr/) records the design decisions.
- [`docs/releasing.md`](docs/releasing.md) describes how releases are made.

## License

[MIT](LICENSE)
