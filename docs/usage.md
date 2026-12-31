# Usage

After [setup](install.md), keep using `npm ci` and `npm install`. To skip the hook once, run `NPM_REFLINK=0 npm ci`.

- [Set up an IDE or CI job](#ides-and-ci)
- [Compare install results](#compare-npm-reflink-with-npm-on-your-project) or [measure install time](#benchmark-your-project)
- [Diagnose a fallback](#find-out-why-an-install-falls-back)
- [Fix a damaged package](#damaged-packages-in-the-store) or [free disk space](#how-gc-measures-last-use)
- Look up [commands](#commands) and [environment variables](#environment-variables)

## Turn npm-reflink on and off

```sh
npm-reflink enable     # write the hook and add it to your shell profiles
npm-reflink disable    # remove what enable added
```

Open a new shell after either command.

| Shell | Profile `enable` edits |
| --- | --- |
| zsh | `$ZDOTDIR/.zshrc`, or `~/.zshrc` |
| bash | `~/.bashrc`. On macOS, also `~/.bash_profile` if it exists and doesn't source `~/.bashrc`. |
| fish | `~/.config/fish/conf.d/npm-reflink.fish` |

`enable` updates your login shell and any other existing profiles. Repeat `--shell` to select specific shells, for example `npm-reflink enable --shell zsh --shell bash`. Add `--print` to preview the block without writing files.

The block loads `~/.npm-reflink/hook.cjs` only if it exists. Rerun `enable` after moving or reinstalling the binary, or to add this check to profiles from 0.6.0 and earlier.

If Node stops with `Cannot find module '…/.npm-reflink/hook.cjs'`, run `unset NODE_OPTIONS` in that shell. [Install](install.md#node-stops-with-cannot-find-module) has the full fix, and the steps to [uninstall](install.md#uninstall).

### IDEs and CI

An IDE or CI job that doesn't read your shell profile needs `NODE_OPTIONS` set separately. `npm-reflink hook path` writes the hook and prints its path.

In CI, set the variable on the npm command, in the same step:

```sh
hook="$(npm-reflink hook path)"
NODE_OPTIONS="--require \"$hook\"" npm ci
```

GitHub Actions doesn't let a step set `NODE_OPTIONS` through `GITHUB_ENV`, so repeat these lines in each step that installs.

In an IDE, set `NODE_OPTIONS` to `--require "<path>"` in its environment settings. This fixed value can't check that the file exists. If the hook is missing, every Node process the IDE starts stops with `Cannot find module`, so remove the variable before you delete `~/.npm-reflink`.

## Commands

| Command | What it does |
| --- | --- |
| `npm-reflink status` | Show disk use, hook status and the most recent repair. |
| `npm-reflink verify [--repair] [--json]` | Check all stored packages offline and optionally repair damage. |
| `npm-reflink doctor [--json]` | Check versions, hook settings, store, clone support and npm. Suggest fixes. |
| `npm-reflink doctor --benchmark [--runs N]` | Time installs with and without the hook. |
| `npm-reflink doctor --parity` | Compare install results with plain npm. |
| `npm-reflink gc [--older-than 30d] [--dry-run]` | Remove unused entries or preview the selection. |
| `npm-reflink plan --all-reasons -- <npm command>` | List reasons npm might take over. |
| `npm-reflink hook path` | Write the loader and hook module and print the loader path. |
| `npm-reflink --version` | Show the installed version. |

### Compare npm-reflink with npm on your project

Run `npm-reflink doctor --parity` from a project with `package.json` and a version 2 or newer `package-lock.json`. Check whether the report says the Fast-Path ran. A fallback may mean both runs used npm.

1. The command creates `.npm-reflink-parity-<pid>` in your project. It copies both files, `.npmrc`, workspace and `file:` packages from the lockfile, and their in-project symlink targets.
2. It runs `npm ci --ignore-scripts --no-audit --no-fund` with plain npm, then with the hook on a fresh copy. It uses your usual caches and store.
3. It compares exit codes, paths, contents, modes, symlinks, `.bin` links and both lockfiles. It ignores console output. If results differ, a second plain npm run filters out differences npm produces on its own.
4. It removes the copy even on failure or Ctrl-C. A forced kill can leave it behind. Your files and `node_modules` stay in place.

Install scripts don't run, so what they write isn't compared. npm 10 still runs the `prepare` script of a Git dependency, as `npm ci --ignore-scripts` always does there.

| Result | Exit code |
| --- | --- |
| `identical`. Files that are read-only because they are [hardlinks](platforms.md#other-limitations) are counted separately. | 0, unless another `doctor` check fails |
| Differences: the first 10, the total, and what to put in a bug report. | 1 |
| `could not compare`, with the reason. | 1 |

With `--json`, the `parity` object has `status` (`identical`, `different` or `not-compared`), `differenceCount`, the first 100 `differences`, `hookPath` and `fallbackReason`.

It can't compare a project when:

- the lockfile uses a local package outside the project or behind a symlink
- the registry or the network fails, or plain npm ends differently when it runs again
- npm-reflink doesn't support this npm version and [leaves it unchanged](platforms.md), so it would compare npm with itself
- a `workspaces` pattern matches hidden folders, so npm would install into your project instead of the copy

A report can contain private package names, paths and registry URLs. Read it before you post it.

### Benchmark your project

Run `npm-reflink doctor --benchmark` in a project with `package.json` and a version 2 or newer lockfile. Workspaces and `file:` or `link:` dependencies would produce a different tree in the copy, so the command refuses them.

The benchmark copies both files and `.npmrc` to `.npm-reflink-benchmark-<pid>`. It warms the caches with one install each way, then alternates plain npm and npm-reflink. Both run `npm ci --ignore-scripts --no-audit --no-fund`.

The report shows median times and whether the Fast-Path ran. Use `--runs N` to change the number of timed runs per method (default 3, maximum 50). Cleanup also runs on failure and Ctrl-C. Your `node_modules` stays in place.

### How `gc` measures last use

Preview the default 30-day cleanup with `npm-reflink gc --dry-run`. If an install is active, `gc` reports a busy store and deletes nothing.

Use `--older-than` with a number and unit (`s`, `m`, `h`, `d` or `w`). Installs update an entry's modification time at most once every ten minutes. To allow for that gap, `gc` adds ten minutes to the cutoff. Only `--older-than 0s` skips this grace period.

### Delete the store

[Disable the hook and close old shells](install.md#uninstall) first. For the default location, make the read-only directories writable and remove the store:

```sh
chmod -R u+w ~/.npm-reflink && rm -rf ~/.npm-reflink
```

If `rm` reports `Directory not empty`, retry. A background check can write one last file before it detects the deletion. Allow for a retry in scripts too.

## Damaged packages in the store

**Run `npm ci` in each project named in the warning.** Repairing the store leaves existing installs untouched. Hardlinks can spread the same damage across projects.

```text
npm warn npm-reflink discarded a damaged Package Store copy of left-pad@1.3.0: `index.js` changed size. The last install in /home/me/app used it, so run `npm ci` there
```

For more than three warnings, npm-reflink lists three packages, the remaining count and every affected project it recorded. Run `npm-reflink status` for the repair count and latest repair. The full log is `~/.npm-reflink/v2/repairs`, one JSON object per line.

### When damage can reach a project

The [background check](how-it-works.md#checking-store-entries) starts after five seconds without an install. It checks the packages just used, discards damaged copies and rebuilds from npm's cache. If the tarball is missing, the next install downloads it.

Several installs can use a damaged copy before the check starts. Short CI jobs can exit before it runs. If the store persists, a later check picks up the work.

When copying the store, preserve modification times with `cp -a` or copy npm's cache too. Without either, npm-reflink warns about changed timestamps and downloads packages again. npm's cache has no saved builds. Losing timestamps before a build's first check can discard all saved builds and force scripts to run again.

### Verify the Package Store

Run `npm-reflink verify` to read every entry offline. It yields to installs and reports waits longer than two seconds. Use `--json` for the full machine-readable report. Text output shows at most ten undamaged entries.

| Evidence | What `verify` checks |
| --- | --- |
| Content hashes | Hash every file regardless of timestamps. Compare paths, types, sizes and symlink targets. |
| Record without hashes | Compare against npm's cached tarball. If it's missing and metadata matches, report `unverified`. |
| No record | Compare against the tarball or report `no-record`. |
| `Adopted` record | Compare against the tarball if available. Count unconfirmed entries separately because the original record only describes what was on disk. |

After the background sync (about a minute after installation), `verify` can save hashes to avoid unpacking the same tarball next time.

### Repair the store

Run `npm-reflink verify --repair`. It locks one package at a time, sets damaged entries aside, rebuilds from available cached tarballs and logs repairs. A mode change alone doesn't count as damage. Repair restores permissions and preserves added execute bits.

Repair also removes **all saved builds**. A build can pass its own checks even if it used a damaged dependency. If permissions prevent removal, the report names the directory and keeps the damage open.

The command exits with zero after a complete repair. Unreadable files or unresolved damage give a nonzero exit. Reinstall affected projects afterwards.

## Find out why an install falls back

A real install stops at the first reason it finds. `plan --all-reasons` lists every reason at once. Run it in the project, with the npm command after `--`:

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

- `--json` prints every reason with every lockfile path.
- `--cwd <dir>` checks another project.
- Without `--all-reasons`, `plan` prints only the first reason, as JSON.
- `plan` doesn't check the Package Store, npm's cache, or an existing `node_modules`. An install can still fall back for those, with `cache-miss` or `existing-tree: <what npm has to change>`.
- `plan` makes no requests. It lists `missing integrity` for entries whose SHA-512 isn't on this machine, even where an install would [fetch it](how-it-works.md#lockfile-entries-without-a-sha-512).
- `plan` is hidden from `npm-reflink --help`.

`NPM_REFLINK_DEBUG=1` on a real install prints the fallback reason. When the project has more than one reason, it also prints the exact `plan` command for that install.

[Platforms and limitations](platforms.md#when-the-fast-path-falls-back-to-npm) groups the common reasons.

## Environment variables

Set these for one command, as in `NPM_REFLINK=0 npm ci`, or in your shell profile.

| Variable | Effect |
| --- | --- |
| `NPM_REFLINK=0` | Turns the hook off. npm runs unchanged. |
| `NPM_REFLINK_UNTESTED_NPM=1` | Turns npm-reflink on for an npm version it [doesn't support](platforms.md#npm-and-nodejs-versions), for testing npm prereleases. Without it, npm runs unchanged there. |
| `NPM_REFLINK_DIR` | Package Store location. The default is `~/.npm-reflink`. |
| `NPM_REFLINK_DEBUG=1` | Prints the hook's decisions and timings to stderr, for example `fast-path status=fallback reason="cache-miss"`. |
| `NPM_REFLINK_FAST_PATH=0` | Skips the Fast-Path Install. npm installs with the [Extract Hook](how-it-works.md#extract-hook). |
| `NPM_REFLINK_PREFETCH=0` | Turns off [Fast-Path Prefetch](how-it-works.md#fast-path-prefetch) and [Resolution Prefetch](how-it-works.md#resolution-prefetch). An install with missing packages goes to npm. |
| `NPM_REFLINK_NATIVE_FETCH=0` | Downloads missing packages with npm's own pacote, as npm-reflink 0.7.0 and before do, instead of [in the npm-reflink binary](how-it-works.md#fast-path-prefetch). |
| `NPM_REFLINK_RESOLVE_PREFETCH=0` | Turns off only [Resolution Prefetch](how-it-works.md#resolution-prefetch). |
| `NPM_REFLINK_POST_RESOLVE=0` | Sends `npm install` with a missing or out-of-date lockfile to npm, instead of installing the tree npm resolved with the [Fast-Path Install](how-it-works.md#fast-path-install). |
| `NPM_REFLINK_RESOLVER=0` | Turns off the [In-Process Resolver](how-it-works.md#in-process-resolver). npm resolves every missing or out-of-date lockfile. |
| `NPM_REFLINK_BUILD_CACHE=0` | Turns off [built dependencies](how-it-works.md#built-dependencies). Every dependency's install scripts run, as with npm. |
| `NPM_REFLINK_NATIVE_SCRIPTS=0` | Runs lifecycle scripts through npm's own code after a Fast-Path Install, instead of [npm-reflink's](how-it-works.md#fast-path-install). Slower, with the same result. |
| `NPM_REFLINK_GIT_CACHE=0` | Turns off reuse of prepared [Git dependencies](how-it-works.md#git-dependencies). Projects with Git dependencies go to npm. |
| `NPM_REFLINK_HARDLINKS=0` | Gives every package private, writable files: clones on APFS, Btrfs, and XFS, copies elsewhere. Use it when a tool edits files in `node_modules` in place. The first install over an existing tree gives all its files their own copy, after [a warning](platforms.md#materialization-by-filesystem). |
| `NPM_REFLINK_SYNC_DELETE=1` | Deletes a replaced `node_modules` before npm exits, instead of in a background process. |

[Install](install.md#install-script) lists the variables the install script reads.
