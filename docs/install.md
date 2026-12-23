# Install

Install the binary one of three ways. Then [turn npm-reflink on](#turn-npm-reflink-on).

## npm

```sh
npm install --global npm-reflink
```

- The package needs Node.js 18 or later and ships a binary for every [supported platform](platforms.md#supported-platforms).
- The `npm-reflink` command is a small Node launcher for that binary. The hook calls the binary directly, so installs don't start a second Node.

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

```sh
cargo install --locked --git https://github.com/akshat-OwO/npm-reflink --tag v0.3.0 npm-reflink-cli
```

- Cargo builds with the Rust version in `rust-toolchain.toml`.
- A source build reports version `0.0.0`, because the release pipeline sets the version only at build time.

## Turn npm-reflink on

1. Add the hook to your shell profile:

   ```sh
   npm-reflink enable
   ```

2. Open a new shell.
3. Check the setup:

   ```sh
   npm-reflink doctor
   ```

When `install.sh` upgrades npm-reflink, it also rewrites the hook. Other upgrades (Homebrew, npm, `cargo install`) leave the previous release's hook in place for one more install. That install rewrites the hook, so every later install runs the new release's hook. To switch over at once, run `npm-reflink enable` again. Do that too if you upgraded because your npm major version was [untested](platforms.md#npm-and-nodejs-versions): the previous hook does nothing on that npm, so an install doesn't rewrite it.

[Usage](usage.md) covers the other commands.

## Uninstall

1. Remove the hook from your shell profiles:

   ```sh
   npm-reflink disable
   ```

2. Remove the binary with the tool you installed it with, for example `npm uninstall --global npm-reflink`.
3. Close every shell and app that was open before step 1. They still load the hook from `~/.npm-reflink`.
4. To free the disk the store uses, delete `~/.npm-reflink`, and your `NPM_REFLINK_DIR` if you set one. See [Delete the store](usage.md#delete-the-store).

If you delete `~/.npm-reflink` first, see [Node stops with `Cannot find module`](#node-stops-with-cannot-find-module).

## Node stops with `Cannot find module`

If `~/.npm-reflink` is deleted while `NODE_OPTIONS` still loads the hook, every Node process stops with this error, including `npm` and an `npm-reflink` installed through npm:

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
