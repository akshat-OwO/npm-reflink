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
| `npm-reflink doctor [--benchmark [--runs 3]] [--json]` | Checks the binary and hook versions, `NODE_OPTIONS`, the store, clone support between the store and the current directory, and npm. Prints a fix for each problem it finds. `--benchmark` also times `npm ci` on the current project with and without npm-reflink. See [Benchmarking your project](#benchmarking-your-project). `--json` prints the results as JSON. |
| `npm-reflink gc [--older-than 30d] [--dry-run]` | Deletes Store Entries that weren't used recently. If an install is using the store, `gc` deletes nothing and reports that the store is busy. See [How `gc` measures last use](#how-gc-measures-last-use). |

### Benchmarking your project

`npm-reflink doctor --benchmark` measures what npm-reflink saves on your machine, like `pnpm doctor --benchmark`. Run it in a project directory with a `package.json` and a `package-lock.json` (lockfile version 2 or later). It copies those files and `.npmrc` into a scratch directory inside the project (`.npm-reflink-benchmark-<pid>`), then runs `npm ci --ignore-scripts --no-audit --no-fund` there with npm-reflink off and on, alternating the order. Before the timed runs, it installs once each way to warm the npm cache and the Package Store, so it times warm installs of a fresh checkout. It reports the median of `--runs` installs each way (default 3, at most 50) and whether npm-reflink took the Fast-Path Install. It deletes the scratch directory when it finishes, and your project's `node_modules` isn't touched.

It skips projects that use workspaces or `file:` and `link:` dependencies, because their copy would not install the same tree.

### How `gc` measures last use

An install records that it used a Store Entry by setting the entry directory's mtime to now. It skips that write when the mtime is less than 10 minutes old, so repeated installs don't rewrite hundreds of timestamps. As a result, the last use that `gc` sees can be up to 10 minutes earlier than the real one.

To make up for that, `gc --older-than D` adds 10 minutes to `D`. It deletes an entry only when its recorded last use is more than `D` plus 10 minutes ago:

- Every entry used within `D` is kept.
- An unused entry can stay up to 10 minutes past `D`. With the default `30d`, the difference doesn't matter.
- `--older-than 0s` skips the 10-minute grace period. It deletes every entry whose recorded last use is in the past, which is every entry unless its mtime was set in the future.

## Find out why an install falls back

When the Fast-Path Install can't handle a project, the hook falls back to npm's normal install. A real install stops checking at the first reason, so fixing that reason can reveal the next one. To list every reason at once, run `plan --all-reasons` in the project directory, with the npm command you use after `--`:

```sh
npm-reflink plan --all-reasons -- ci
```

```text
Not eligible for the Fast-Path Install (18 reasons):
  - unsupported config `engine-strict=true`: `engine-strict` requires semver engine enforcement against active Node/npm
  - override `1.1.0` for `left-pad@^1.3.0` conflicts with a direct dependency (npm `EOVERRIDE`)
  - missing integrity: no integrity memo, and no cached packument: 7 lockfile entries: node_modules/no-meta-a, node_modules/no-meta-b, node_modules/no-meta-c, node_modules/no-meta-d, node_modules/no-meta-e, and 2 more
  ...
```

- Reasons come in the order the checks run: command and flags, npm config, the lockfile and `package.json`, root `overrides`, each lockfile entry in path order, and then the Script Policy.
- An unsupported flag before the npm command, such as `--cache=/tmp/x ci`, is reported, and the project checks still run against the command npm would run. `plan` reads the arguments the way npm's own parser does, with the config keys and shorthands of the npm that runs the install: `--reg <url> ci` and `--cache install ci` give the flag its value and run `ci`, `-gC /x ci` is `--global --prefix /x`, a boolean flag takes only `true` or `false`, and after `--` the first argument is the command and the rest stay positional. Without a command, the flag ends the list. npm 12 refuses abbreviated, unknown, and multi-letter single-dash flags before it runs anything; `plan` still reads on past them.
- On npm 11 and later, `--strict-allow-scripts` is also checked for lockfile entries that another reason, such as a missing `integrity`, keeps out of the install.
- When several lockfile entries share a reason, such as a missing `integrity` or a `file:` dependency, the output prints one line with the number of entries and the first five paths.
- Add `--json` to get every reason with every lockfile path, as `{"status": ..., "reasons": [...]}`. The output is the same on every run.
- Without `--all-reasons`, `plan` prints only the first eligibility reason, as JSON. It doesn't run the Script Policy checks.

`plan` doesn't check whether packages are in the Package Store or npm's cache, or look at an existing `node_modules`. It does read the integrity memo and npm's cached packuments to find a SHA-512 for lockfile entries that lack one (see [Lockfile entries without a SHA-512](how-it-works.md#lockfile-entries-without-a-sha-512)). An install can still fall back for those reasons, for example `existing-tree`, or `cache-miss` when a missing package can't be fetched as npm would (see [Packages missing from the Package Store and npm's cache](how-it-works.md#packages-missing-from-the-package-store-and-npms-cache)). A few checks also stop the list early, because the checks after them would have nothing to read: an unknown npm, or a missing or unreadable `package-lock.json` or `package.json`. The `package.json` sync, root `overrides`, and npm 12 manifest extension checks each report only their first mismatch.

`plan` is hidden from `npm-reflink --help`.

## Environment variables

| Variable | Effect |
| --- | --- |
| `NPM_REFLINK=0` | Turns the hook off for that process. npm runs unchanged. |
| `NPM_REFLINK_DIR` | Package Store location. The default is `~/.npm-reflink`. |
| `NPM_REFLINK_GIT_CACHE=0` | Turns off the reuse of prepared Git dependencies. A project with Git dependencies takes npm's normal path, and npm clones and prepares every Git dependency on every install, as it does without npm-reflink. See [Git dependencies](how-it-works.md#git-dependencies). |
| `NPM_REFLINK_BUILD_CACHE=0` | Turns off the reuse of dependencies built by their install scripts. Every install, on the Fast-Path or on npm's normal path, runs every dependency's `preinstall`, `install`, and `postinstall` scripts, as npm does. See [Built dependencies](how-it-works.md#built-dependencies). |
| `NPM_REFLINK_FAST_PATH=0` | Sends the install to npm's normal path, with the Extract Hook, without trying the Fast-Path Install first. See [Extract Hook](how-it-works.md#extract-hook). |
| `NPM_REFLINK_PREFETCH=0` | Turns off both kinds of prefetching. When some registry packages are in neither the Package Store nor npm's cache, or a Git dependency has no prepared build in the Package Store, sends the install to npm's normal path instead of fetching or preparing only those and finishing on the Fast-Path. See [Packages missing from the Package Store and npm's cache](how-it-works.md#packages-missing-from-the-package-store-and-npms-cache). |
| `NPM_REFLINK_RESOLVE_PREFETCH=0` | Turns off only Resolution Prefetch: on npm's normal path, npm then fetches packuments itself, and each tarball only when it extracts it. See [Resolution Prefetch](how-it-works.md#resolution-prefetch). |
| `NPM_REFLINK_SYNC_DELETE=1` | Deletes a replaced `node_modules` synchronously before `npm` exits instead of moving it to `<store>/v2/trash/` for a detached process to remove. |
| `NPM_REFLINK_HARDLINKS=0` | Disables hardlinks in both the Fast-Path Install and the Extract Hook, giving every package private writable inodes (`FICLONE` on Linux Btrfs/XFS, real copies on non-CoW filesystems). Useful when tools edit files inside `node_modules` in place after install. |
| `NPM_REFLINK_DEBUG=1` | Prints the hook's decisions and timings to stderr, for example `fast-path status=fallback reason="cache-miss"`. When the project itself is the reason for a fallback and it has more than one reason, it also lists every reason, grouped like `plan --all-reasons`, and prints the `plan` command for that install, with the Node and npm it ran under, for example `npm-reflink plan --all-reasons --json --node /usr/local/bin/node --npm-dir /usr/local/lib/node_modules/npm -- ci --no-audit`. Naming them lets the command work even when `npm` on `PATH` is a version-manager shim. Collecting them repeats the eligibility check without stopping early, which adds about 25 ms on a lockfile the size of `WordPress/gutenberg`'s. Only debug mode pays that cost. |
