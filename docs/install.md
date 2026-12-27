# Install

Choose [npm](#npm), the [install script](#install-script) or [Cargo](#cargo). All three need the same [shell setup](#turn-npm-reflink-on).

## npm

```sh
npm install --global npm-reflink
```

- Use Node.js 18 or later. The package includes a binary for each [supported platform](platforms.md#supported-platforms).
- Node launches the CLI. During installs the hook calls the binary directly.

## Install script

```sh
curl -fsSL https://raw.githubusercontent.com/akshat-OwO/npm-reflink/main/install.sh | sh
```

The script downloads the binary for your platform from the latest GitHub Release, checks its SHA-256 checksum, and puts it in `~/.local/bin`.

| Variable | Effect |
| --- | --- |
| `NPM_REFLINK_VERSION` | The release to install, for example `0.3.0`. The default is the latest release. |
| `NPM_REFLINK_INSTALL_DIR` | The folder for the binary. The default is `~/.local/bin`. |
| `NPM_REFLINK_DOWNLOAD_URL` | The base URL of the release files. The default is the GitHub Release. |

If the folder isn't on your `PATH`, the script says so. Add it to your shell profile.

## Cargo

Replace `v0.3.0` with the release tag you want.

```sh
cargo install --locked --git https://github.com/akshat-OwO/npm-reflink --tag v0.3.0 npm-reflink-cli
```

- Cargo builds with the Rust version in `rust-toolchain.toml`.
- A source build reports version `0.0.0`, because the release pipeline sets the version only at build time.

## Turn npm-reflink on

Run `npm-reflink enable` to update your shell profile. Open a new shell and run `npm-reflink doctor`. For shells that skip your profile, follow the [IDE and CI instructions](usage.md#ides-and-ci).

## Upgrade

Run `npm-reflink enable` after updating the binary to switch hooks immediately.

- `install.sh` updates the hook for you.
- With npm, Homebrew or Cargo, the next install normally runs the old hook once and replaces it.
- If the old hook skips your [npm version](platforms.md#npm-and-nodejs-versions), it can't update itself. Run `npm-reflink enable` manually.

## Uninstall

1. Run `npm-reflink disable` while the hook still exists.
2. Remove the binary using the original installer. For npm, run `npm uninstall --global npm-reflink`.
3. Close shells and apps that still load the hook. Remove any manual `NODE_OPTIONS` settings in your IDE.
4. Optionally [delete the store](usage.md#delete-the-store). Check both `~/.npm-reflink` and any custom `NPM_REFLINK_DIR`.

## Node stops with `Cannot find module`

If you delete the hook first, Node still tries to load it. This also breaks npm and the npm-installed CLI.

```text
Error: Cannot find module '/home/you/.npm-reflink/hook.cjs'
```

1. Clear the variable in the broken shell:

   ```sh
   unset NODE_OPTIONS        # zsh, bash
   set --erase NODE_OPTIONS  # fish
   ```

2. Run `npm-reflink enable` to write the hook again, or `npm-reflink disable` to remove it from your shell profiles.
3. Open a new shell.

The profile block loads the hook only if its file exists, so a new shell works even without step 2. Two cases still break:

- A block from npm-reflink 0.6.0 or earlier has no such check. Run `npm-reflink enable` once to update it.
- A shell started from a broken one, such as a new tmux pane, inherits its `NODE_OPTIONS`. Clear the variable there too, or restart the app that opens the shell.
