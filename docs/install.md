# Installing

Install the binary one of three ways, then run `npm-reflink enable` ([usage](usage.md)).

## npm

```sh
npm install --global npm-reflink
```

The package ships prebuilt binaries for every [supported platform](platforms.md) and needs Node.js 18 or later. The `npm-reflink` command on your `PATH` is a small Node launcher that starts the native binary. The hook skips the launcher. `enable` records the native binary's own path, so an install doesn't pay for a second Node startup.

## Install script

```sh
curl -fsSL https://raw.githubusercontent.com/akshat-OwO/npm-reflink/main/install.sh | sh
```

The script downloads the binary for your platform from the latest GitHub Release, checks its SHA-256 checksum, and puts it in `~/.local/bin`. Two variables change that:

- `NPM_REFLINK_VERSION` picks the release, for example `0.1.0`.
- `NPM_REFLINK_INSTALL_DIR` picks the directory.

## Cargo

```sh
cargo install --locked --git https://github.com/akshat-OwO/npm-reflink --tag v0.1.0 npm-reflink-cli
```

This builds from source with the Rust version pinned in `rust-toolchain.toml`. The release pipeline stamps version numbers at build time and doesn't commit them, so a source build reports version `0.0.0`.
