# Usage

## Enable and disable

```sh
npm-reflink enable     # write the hook and add it to your shell profiles
npm-reflink disable    # remove what enable added
```

Open a new shell after `enable`. It edits `~/.zshrc` (or `$ZDOTDIR/.zshrc`), `~/.bashrc`, or `~/.config/fish/conf.d/npm-reflink.fish`. It always edits your login shell's profile, plus the profile of any other shell that already has one.

- `--shell zsh|bash|fish` picks the shells.
- `--print` prints the snippet and writes nothing.

`enable` records the path of the binary in the hook. Run it again after you move or reinstall the binary.

## Other commands

| Command | What it does |
| --- | --- |
| `npm-reflink status` | Shows Package Store usage and whether the hook is active in this shell. |
| `npm-reflink doctor` | Checks the binary and hook versions, `NODE_OPTIONS`, the store, clone support between the store and the current directory, and npm. Prints a fix for each problem it finds. |
| `npm-reflink gc [--older-than 30d] [--dry-run]` | Deletes Store Entries that weren't used recently. If an install is using the store, `gc` deletes nothing and reports that the store is busy. See [How `gc` measures last use](#how-gc-measures-last-use). |

### How `gc` measures last use

An install records that it used a Store Entry by setting the entry directory's mtime to now. It skips that write when the mtime is less than 10 minutes old, so repeated installs don't rewrite hundreds of timestamps. As a result, the last use that `gc` sees can be up to 10 minutes earlier than the real one.

To make up for that, `gc --older-than D` adds 10 minutes to `D`. It deletes an entry only when its recorded last use is more than `D` plus 10 minutes ago:

- Every entry used within `D` is kept.
- An unused entry can stay up to 10 minutes past `D`. With the default `30d`, the difference doesn't matter.
- `--older-than 0s` skips the 10-minute grace period. It deletes every entry whose recorded last use is in the past, which is every entry unless its mtime was set in the future.

## Environment variables

| Variable | Effect |
| --- | --- |
| `NPM_REFLINK=0` | Turns the hook off for that process. npm runs unchanged. |
| `NPM_REFLINK_DIR` | Package Store location. The default is `~/.npm-reflink`. |
| `NPM_REFLINK_DEBUG=1` | Prints the hook's decisions and timings to stderr, for example `fast-path status=fallback reason="cache-miss"`. |
