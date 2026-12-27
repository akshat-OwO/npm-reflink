# Usage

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

- By default, `enable` edits your login shell's profile and every other shell profile that already exists.
- `--shell zsh|bash|fish` picks the shells. Repeat it for more than one.
- The block `enable` adds loads the hook only if `~/.npm-reflink/hook.cjs` exists. After an upgrade from 0.6.0 or earlier, run `enable` again to add this check to your profiles.
- `--print` prints the block and writes nothing, not even the hook file. To set up [an IDE or CI](#ides-and-ci), use `npm-reflink hook path`.
- `enable` records the binary's path in the hook. Run it again after you move or reinstall the binary.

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
| `npm-reflink status` | Shows Package Store usage, the last [repair](#damaged-packages-in-the-store), and whether the hook is active in this shell. |
| `npm-reflink verify [--repair] [--json]` | Checks every Store Entry against its Entry Record, reports damaged, unverified, and unrecorded entries, and optionally repairs damage from npm's cache. See [Verify the Package Store](#verify-the-package-store). |
| `npm-reflink doctor` | Checks the binary and hook versions, `NODE_OPTIONS`, the store, clone support, and npm. Prints a fix for each problem. |
| `npm-reflink doctor --json` | Prints the same report as JSON. |
| `npm-reflink doctor --benchmark [--runs N]` | Times `npm ci` on this project with and without npm-reflink. See [Benchmark your project](#benchmark-your-project). |
| `npm-reflink doctor --parity` | Runs `npm ci` on this project with and without npm-reflink and compares the results. See [Compare npm-reflink with npm on your project](#compare-npm-reflink-with-npm-on-your-project). |
| `npm-reflink gc [--older-than 30d] [--dry-run]` | Deletes Store Entries no install used within `--older-than`. See [How `gc` measures last use](#how-gc-measures-last-use). |
| `npm-reflink plan --all-reasons -- <npm command>` | Lists every reason a project falls back to npm. See [Find out why an install falls back](#find-out-why-an-install-falls-back). |
| `npm-reflink hook path` | Updates `~/.npm-reflink/hook.cjs` and the hook module it loads, and prints the path of `hook.cjs`. |
| `npm-reflink --version` | Prints the version. |

### Compare npm-reflink with npm on your project

Run `npm-reflink doctor --parity` in a project with a `package.json` and a `package-lock.json` (version 2 or later).

- It copies what npm reads into `.npm-reflink-parity-<pid>` inside the project: those files, `.npmrc`, and the workspace and `file:` packages in the lockfile, with what their symlinks point to inside the project. Your own files and `node_modules` stay as they are.
- It runs `npm ci --ignore-scripts --no-audit --no-fund` there with plain npm, then on a fresh copy with npm-reflink. Both use this machine's npm cache and Package Store, as any install does.
- It compares every path, file contents, modes, symlinks, `.bin` links, both lockfiles (`package-lock.json` and `node_modules/.package-lock.json`) and the exit code. It doesn't compare npm's output.
- If something differs, it runs plain npm again and ignores the differences npm also has with itself.
- It says whether the Fast-Path Install ran. If npm-reflink fell back to npm, the result says less about npm-reflink.
- It deletes the scratch folder at the end, on failure and on Ctrl-C. Only a forced kill (`kill -9`) leaves it behind.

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

Run `npm-reflink doctor --benchmark` in a project with a `package.json` and a `package-lock.json` (version 2 or later).

- It copies those files and `.npmrc` into `.npm-reflink-benchmark-<pid>` inside the project.
- It installs once with and once without npm-reflink to warm npm's cache and the Package Store.
- It then runs `npm ci --ignore-scripts --no-audit --no-fund` `--runs` times each way, in alternating order. The default is 3, the maximum 50.
- It reports the median of each, and whether npm-reflink took the Fast-Path Install.
- It deletes the scratch folder at the end, on failure and on Ctrl-C. Your own `node_modules` stays as it is.

It refuses projects with workspaces or `file:` and `link:` dependencies, because the copy would install a different tree.

### How `gc` measures last use

- An install marks a Store Entry as used by setting its mtime. It skips that write if the mtime is less than 10 minutes old.
- So `gc --older-than D` keeps 10 extra minutes of grace. It deletes an entry only when its last recorded use is more than `D` plus 10 minutes ago.
- `--older-than` takes a number and a unit: `s`, `m`, `h`, `d`, or `w`. `--older-than 0s` skips the grace period.
- If an install is using the store, `gc` deletes nothing and reports that the store is busy.

### Delete the store

On Linux the packages in the store are read-only folders, so make them writable first:

```sh
chmod -R u+w ~/.npm-reflink && rm -rf ~/.npm-reflink
```

After an install, npm-reflink [checks the store](#damaged-packages-in-the-store) in the background. The check stops when it sees that the store is being deleted. If it writes a file at the moment `rm` empties that folder, `rm` ends with `Directory not empty`. Run the command again: the check has stopped by then. In a script that deletes the store right after an install, retry the deletion.

## Damaged packages in the store

npm-reflink checks the packages an install took from the Package Store in the background, once no install has used the store for 5 seconds. If a file is missing, extra, truncated or edited, it throws that copy away and builds the package again from npm's cache, or the next install downloads it. The next install says so, as npm does for a corrupted tarball in its own cache:

```text
npm warn npm-reflink discarded a damaged Package Store copy of left-pad@1.3.0: `index.js` changed size. The last install in /home/me/app used it, so run `npm ci` there
```

- Run `npm ci` in the project the warning names. Its `node_modules` has the damaged file.
- Instead of more than three warnings you get one. It names up to three packages, how many more there were, and every project to run `npm ci` in.
- Where packages are hardlinked, every `node_modules` installed from that copy shares the damaged file. If one package misbehaves in several projects, run `npm ci` in each.
- `npm-reflink status` shows how many packages were repaired, and the last one. `~/.npm-reflink/v2/repairs` lists them all, one JSON object per line.
- Run `npm-reflink verify` to check every Store Entry on demand.

Until the check has run, installs can use a damaged copy:

- Several installs in a row can all get the damaged file, because the check waits until they are done.
- A container or CI job that ends within 5 seconds of its install isn't checked. If it keeps the store, a later install's check makes up for it.

If you copy the store, keep the modification times (`cp -a`, not `cp -r` or `zip -X`) or copy npm's cache too. Otherwise npm-reflink can't tell whether the packages are intact. It downloads them again, and the warning says that a file has a new modification time. Saved builds aren't in npm's cache. A build that no check has seen yet is dropped after such a copy, together with the other saved builds, and the packages' install scripts run again.

[Checking Store Entries](how-it-works.md#checking-store-entries) says what the check doesn't cover.

### Verify the Package Store

`npm-reflink verify` checks every Store Entry against its Entry Record. It pauses while an install uses the store, and an install that starts meanwhile doesn't wait for it. It never accesses the network.

- For entries whose record has content hashes, it hashes every file and checks paths, types, sizes, and symlink targets without trusting modification times.
- For unpacked entries without content hashes, it unpacks the tarball from npm's cache and compares contents. If npm's cache doesn't have the tarball and metadata still matches, the entry is reported as `unverified` rather than `verified` or `damaged`. Once the background check has written the store to the disk, about a minute after an install, `verify` also saves the content hashes, so later runs don't unpack again.
- An entry with no Entry Record, or with an `Adopted` one, is compared with the tarball in npm's cache too. Without the tarball, an entry with no record is reported as `no-record`.
- `Adopted` records were created as found without a tarball to compare against, so they prove less than `Ingested` or `Built` records. `verify` counts and labels those it can't compare with a tarball separately.
- A changed file mode alone is not damage. `verify --repair` restores the mode while keeping any added execute bit.
- Add `--repair` to set damaged entries aside, rebuild them from npm's cache when the tarball is available, log repairs to `v2/repairs`, and drop every saved build because a build made from damaged files has a sound record of its own.
- A repair locks the store for one package at a time. `verify` waits as long as an install uses the store, and says so after two seconds.
- Add `--json` for machine-readable output. The text output lists at most 10 entries without damage.
- A repair needs every saved build to be moved away, because one could be made from the damaged entry. If a build can't be moved, for example because it belongs to root after a `sudo npm ci`, the damage stays reported and `verify` names the folder.
- `verify` exits non-zero if damage is left or a file can't be read. After a complete repair it exits with 0.
- Existing `node_modules` directories holding hardlinks to a damaged entry still contain the damaged files after repair and need a reinstall, for example `npm ci`.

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
- `plan` doesn't check the Package Store, npm's cache, or an existing `node_modules`. An install can still fall back for those, with `cache-miss` or `existing-tree`.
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
