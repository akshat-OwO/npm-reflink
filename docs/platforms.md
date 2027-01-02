# Platforms and limitations

Run `npm-reflink doctor` to check this machine. For a specific project, [check why npm takes over](#when-the-fast-path-falls-back-to-npm). If your tools edit dependencies, read about [private files](#materialization-by-filesystem) first.

## Supported platforms

| OS | Architectures | Release binary |
| --- | --- | --- |
| macOS | arm64, x86_64 | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Linux, glibc 2.17 or later | arm64, x86_64 | `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu` |
| Linux, musl | arm64, x86_64 | `aarch64-unknown-linux-musl`, `x86_64-unknown-linux-musl` (static) |

Windows and other operating systems are not supported. The npm package and the install script refuse to install there.

## npm and Node.js versions

| Tool | Supported versions |
| --- | --- |
| npm | 10 (10.8.0 or later), 11, and 12. |
| Node.js | 18 or later for the npm package. The hook uses npm's Node runtime. |

CI tests npm 10, 11 and the latest release. Older npm 10 releases lack lifecycle code the hook needs. New major versions can change the tree, lockfiles or scripts. The hook leaves unsupported versions alone until tested.

- Run `npm-reflink doctor` or set `NPM_REFLINK_DEBUG=1` to see the reason.
- For old npm, upgrade with `npm install -g npm@10`. For a newer major, update npm-reflink and run `npm-reflink enable` to replace the inactive hook.
- To test a prerelease, set `NPM_REFLINK_UNTESTED_NPM=1`. Results may differ from npm.

## Materialization by filesystem

The store and the project must be on the same filesystem for clones and hardlinks. Otherwise npm-reflink copies every file.

| OS and filesystem | Regular packages | Packages that need private files |
| --- | --- | --- |
| macOS, APFS | Clone of the whole directory (`clonefile`) | Clone |
| macOS, other filesystems | Hardlink | Copy |
| Linux, Btrfs or XFS with `reflink=1` | Hardlink | Clone of each file (`FICLONE`) |
| Linux, ext4, tmpfs, and others without `FICLONE` | Hardlink | Copy |
| Store and project on different filesystems | Copy | Copy |

### When packages need private files

- A dependency and its direct dependencies get private files when its install scripts actually run (after Build Cache hits), including during `npm rebuild`. Blocked, skipped or Build Cache-restored scripts leave them eligible for hardlinks.
- When running with `CAP_DAC_OVERRIDE` (such as `root` on Linux), any uncached dependency script isolates the whole tree so writes cannot modify shared Store Entries.
- Lifecycle scripts of the root project, workspaces or linked `file:` folders can edit any dependency, so the whole tree needs private files (including a `file:` folder's own `node_modules`). This includes workspace and `file:` folder scripts that `npm uninstall` runs after an install with `--ignore-scripts`. If the worker fails to start or stops before confirming the files are private, npm-reflink aborts before running those scripts. npm 10 also runs linked folders' `prepare` with `--ignore-scripts`.
- On Linux, a restrictive umask can require private files.
- Set `NPM_REFLINK_HARDLINKS=0` to request private files throughout.

### Switching off hardlinks

The first `npm install` copies shared files even in unchanged packages. This includes links to other stores such as pnpm's. Local edits survive. Unless `--silent` or `--loglevel=error` hides warnings, you'll see this message:

```text
npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: this node_modules shares files with other folders, such as the npm-reflink store. Giving every file its own copy; this happens once.
```

Allow extra time and, without clone support, enough space for full copies. If copying fails, a second warning explains why some files may still be shared. The next install retries. A clean `npm ci` avoids the conversion.

Before lifecycle scripts, the hook makes shared files private silently. For uncached dependency scripts during `npm install`, `npm ci` or `npm rebuild`, ordinary users isolate each script's package and its direct dependencies, while `root` (`CAP_DAC_OVERRIDE`) isolates the whole tree. Transitive dependencies and undeclared siblings stay hardlinked for ordinary users unless `NPM_REFLINK_HARDLINKS=0` is set. **Manual `npm run` commands skip this step.**

## Limitations

### When the Fast-Path falls back to npm

Run `npm-reflink plan --all-reasons -- ci` to [diagnose your project](usage.md#find-out-why-an-install-falls-back). npm can still reuse stored packages through the Extract Hook. Sometimes npm only needs to resolve versions before the Fast-Path can finish.

#### Commands and flags

`npm update` and named requests such as `npm install lodash` use npm. For `ci` and `install`, flags outside the following groups also send the command to npm.

| Supported forms | Flags |
| --- | --- |
| Both positive and `--no-` forms | `--ignore-scripts`, `--foreground-scripts`, `--legacy-peer-deps`, `--production`, `--offline`, `--prefer-offline`, `--fund`, `--rebuild-bundle` |
| Negative form only | `--no-audit`, `--no-progress`, `--no-save` |
| Other options | `--omit`, `--include`, `--loglevel`, `--install-strategy`, `-s`, `--silent`, `-q`, `--quiet` and Script Policy flags such as `--allow-scripts` |

#### Configuration

Check flags, `.npmrc` and `npm_config_*`. npm takes over when:

- The layout is `nested`, which `legacy-bundling=true` also selects. Linked installs need npm's modern isolated layout. They exclude legacy peer handling, root bundles, `bundleDependencies: true`, patched packages, workspaces without a name and dependencies from outside a bundle into it.
- `global-style` or `legacy-bundling` is set, even to `false`. npm loads its config and prints its deprecation warning first. The Fast-Path can then still install the packages, unless the layout is `nested`.
- Any of `global`, `dry-run`, `package-lock-only`, `force`, `install-links`, `engine-strict` or `json` is true.
- You explicitly enable audit. npm's default doesn't count. Normal precedence applies, so `--no-audit` or a project override can cancel a user setting.
- `before` or `min-release-age` is set and npm [may refuse a locked version](how-it-works.md#release-age) whose entry has no `resolved`.
- You select a workspace, disable workspaces or bin links, or disable the package lock for `npm install`.
- npm's umask clears execute bits.

#### Lockfiles

A missing, v1 or stale lockfile can require resolution. `npm ci` can use the Fast-Path with a lockfile that npm still accepts, and leaves `package-lock.json` unchanged. The [install details](install-details.md#npm-ci-with-an-older-lockfile) list the differences it allows. The [In-Process Resolver](how-it-works.md#in-process-resolver) handles some projects. Missing or incompatible dependencies, [overrides npm-reflink can't check](install-details.md#overrides) and changed or unknown [bundled sources](install-details.md#checking-the-source-of-a-bundled-dependency) can require Arborist first.

- **Format changes.** npm handles v3 to v2 conversion and v2 files missing legacy `dependencies`. Commit the corrected file to avoid repeating the work in fresh checkouts. `lockfile-version=1` always sends saving installs to npm. These rewrites don't affect `npm ci` or `--no-save`.
- **Invalid settings.** A value such as `lockfile-version=4` sends every command to npm for its warning or error, even if another setting overrides it.
- **Extraneous entries.** npm handles entries marked `extraneous` that a package still depends on, except retained bundles. It also handles unneeded entries on unknown npm versions, or when one is a link, a folder outside `node_modules` or needed by a retained bundle. Pruning that requires manifest refreshes or can't save the file goes to npm too.

#### Packages and scripts

| Area | Falls back when |
| --- | --- |
| Local or remote sources | [Some local tarballs](how-it-works.md#tarballs-in-the-project), [some tarballs from a URL](how-it-works.md#tarballs-from-a-url), [some packages locked on another registry](how-it-works.md#tarballs-on-another-registry), [some links to local folders](install-details.md#links-to-local-folders), blocked Git sources or Git refs without a full commit, and [some Git URLs](how-it-works.md#git-dependencies). |
| Package metadata | On npm 10 and 11, [some packages with their own `npm-shrinkwrap.json`](install-details.md#packages-with-their-own-shrinkwrap). An entry without a SHA-512 that npm-reflink [can't look up or fetch](how-it-works.md#lockfile-entries-without-a-sha-512). |
| Bundles | npm must download a bundled copy again because it lacks declared contents. A bundled copy replaces a package the lockfile lists separately, and another package needs one of its dependencies or doesn't accept the copy's version. A bundled `directories.bin` folder in which npm versions find different commands. Before 11.6.2, a bundled link can also point to a skipped package after a version conflict. |
| `package.json` | Root `overrides` that conflict with a direct dependency, or a Git or folder override npm-reflink can't match to the locked package. On npm 11.3.0 to 11.13.0, after npm resolves the tree, a workspace copy that root `overrides` detached from npm's tree while keeping it in `package-lock.json`. npm 12 manifest extensions (`packageExtensions`, `.npm-extension`). A workspace glob it doesn't parse. Workspace `bundleDependencies`. A `devEngines` entry that npm rejects, or one that checks the OS version. With `onFail` set to `warn`, npm-reflink prints npm's warning and installs. |
| Scripts | On npm 12, the root project has a `preinstall` script. On npm 11.16 and later, `strict-allow-scripts` is set and a dependency's scripts aren't in `allowScripts`, a workspace sets `allowScripts`, or an `allowScripts` key names a Git repository, folder or tarball. Keys like `github:owner/repo` or `github:owner/repo#<commit>` don't fall back. |
| Existing install | An [in-place update](install-details.md#updating-an-existing-tree) needs npm. The text after `existing-tree:` says why. Scripts will run over a `node_modules` without packages, such as one an earlier failed script left, that holds [files or old links](install-details.md#updating-an-existing-tree) npm keeps when a script fails. On npm before 11.6.2, npm resolves the tree over a `node_modules` that has a bundle with a version one of its own packages rejects, and npm doesn't count that package as bundled: npm then downloads or moves packages of the bundle. `npm ci` replaces the tree and doesn't fall back. |
| Missing packages | A package npm-reflink can't fetch exactly as npm would, or a fetch fails. After npm resolves, packages still to download in a fresh install of workspaces or linked folders with active install scripts. |
| Environment variables | `NPM_REFLINK_FAST_PATH=0`. `NPM_REFLINK_PREFETCH=0` with missing packages. `NPM_REFLINK_GIT_CACHE=0` with Git dependencies. |

### Other limitations

#### Permissions and data

Hardlinks share the store's read-only modes. Direct edits can fail, including commands such as `node node_modules/esbuild/install.js`. Use `npm rebuild <package>` or set `NPM_REFLINK_HARDLINKS=0`. A later check can restore read-only permissions across projects.

Added execute bits persist. For example, after `electron-builder` makes `7za` executable, another project can see `0555` or `0755` where npm would use `0644`.

| Limitation | What to do |
| --- | --- |
| npm runs as plain npm when it starts outside a shell that has the hook, such as from an IDE, a service, or CI. | Set `NODE_OPTIONS` there. See [IDEs and CI](usage.md#ides-and-ci). |
| Starting `node` in a folder whose `package.json` isn't valid JSON fails with `Invalid package config` (including inside an install script that overwrites its own `package.json`), because Node reads that file before loading any `--require` from `NODE_OPTIONS`. | Unset `NODE_OPTIONS` for that command, or run plain npm without the hook. |
| A restored built dependency skips what its scripts wrote outside the package, such as the browser Cypress or Puppeteer downloads into `~/.cache`. | Run the package's own install command, or set `NPM_REFLINK_BUILD_CACHE=0`. |
| The first install that uses a damaged Store Entry installs the damage, where npm would recover. npm-reflink checks the entries once no install has used the store for 5 seconds, so installs before that can get the damage too, and a container that ends sooner isn't checked. Later installs get a sound copy. | Run `npm ci` again in the project the [warning](usage.md#damaged-packages-in-the-store) names. |
| A store on another filesystem than your projects means copies, not clones or hardlinks. | Set `NPM_REFLINK_DIR` to a folder on the same filesystem as your projects. |
| `npm-reflink doctor --benchmark` doesn't run on projects with workspaces or `file:` and `link:` dependencies. | None. |

#### Audit, lockfiles and network

| Limitation | What to do |
| --- | --- |
| An install straight from `package-lock.json`, or one the [In-Process Resolver](how-it-works.md#in-process-resolver) resolves, doesn't run npm's audit, so npm's "audited N packages" and "found N vulnerabilities" lines are missing. A Fast-Path Install after npm resolves the tree still audits. | Run `npm audit`, or `npm ci --audit`, which hands the install to npm. Set `audit=true` in `.npmrc` to do that on every install. |
| npm updates a `yarn.lock` next to `package-lock.json` on every install. npm-reflink leaves the file as it is and prints a warning, so its versions can fall behind `package-lock.json`. Without a `package-lock.json`, npm still takes the versions from `yarn.lock`. An install that goes to npm updates it as usual. | Delete `yarn.lock` if you don't use Yarn, or run plain npm without the hook to update it. |
| With `--prefer-online`, npm-reflink reuses local tarballs even if the registry would now reject the request. | Run plain npm without the hook to check registry access. |
| With `--timing`, the timing file and stderr cover only the steps npm runs. | Run plain npm without the hook to measure phases the Fast-Path replaces. |

Direct downloads use Mozilla's root certificates. If validation fails, pacote retries with Node's trust settings. For 30 days that registry goes directly to pacote. If Node also rejects the certificate, npm reports the error.

`NODE_EXTRA_CA_CERTS`, `ca`, `cafile`, `--use-system-ca` and `NPM_REFLINK_NATIVE_FETCH=0` select pacote immediately.

If an install stops while making shared files private, run `npm install` before deleting the lockfile, or run `npm ci`. Otherwise the regenerated lockfile can lack `resolved` and `integrity`.

#### When an install can take longer

- **Empty cache.** Every tarball needs downloading. The [benchmark report](../README.md#benchmarks) separates cold installs from repeat installs. Commit lockfiles and use `npm ci` to avoid unnecessary resolution.
- **New hook or Node version.** The first named or unlocked install compiles the rest of the hook (1–4 ms). On Linux the first fresh unlocked install can also spend 25–45 ms filling npm's [compile cache](https://nodejs.org/api/module.html#module-compile-cache) after Fast-Path-only runs or cache deletion.
- **After a restart.** A store needs 60 idle seconds to sync. Short-lived machines with persistent disks may repeatedly [rebuild unconfirmed entries](how-it-works.md#store-entries-after-a-power-loss).
- **Downgrading from npm 11.6.2 or later.** Older npm restores omitted bundles to the lockfile. That can add 50 ms in a small project. A missing dependency in a published bundle may require a second correction.
- **Project scripts.** Copying shared files before scripts of the project, a workspace or a `file:` folder took about 0.6 s for 8,000 files in 385 packages on Linux. This happens once per shared tree, including each fresh `npm ci --ignore-scripts` followed by `npm rebuild`.
- **`prepare` with `--ignore-scripts` on npm 10.** When npm does the install and the tree still shares files, npm-reflink [copies them while npm loads](adr/0023-copy-shared-files-before-npm-needs-them.md). With 10,291 files on a 4-core Linux machine, the first `npm install` took about 0.2–0.6 s longer than plain npm on ext4, up to 0.3 s longer on Btrfs and up to 0.6 s longer on XFS. The first `npm rebuild` took about 0.2–0.5 s longer on ext4, 0.5–0.6 s on Btrfs and 0.8 s on XFS. Later installs have nothing to copy.
- **Changing packages on macOS.** When workspace scripts or root `dependencies` scripts require npm, checks added 9 ms for five packages and 9–21 ms for 386 on an Apple M5 with npm 11. A root `preinstall` script on npm 12 also uses npm.

#### Bundled dependencies with an uncertain source

Checking a tag, Git repository or URL that only a bundled copy satisfies needs network access. Compared with 0.7.0 and earlier, which skipped the check, allow up to 0.5 s initially and 0.1–0.2 s on repeats.

With hardlinks disabled, repeat installs can cost as much as the first. The same applies to a pinned Git commit without a prepared copy. On macOS a changed tag or rejected lockfile can add 4–6 ms over plain npm.

### Small differences from npm

Use your npm version to find known differences in package counts, warnings, links and lockfiles.

| npm | Difference |
| --- | --- |
| Before 11.18.0 | When `--omit` leaves out a `file:` package whose folder has a `node_modules` of its own, each `npm install` installs the packages in it again and counts them in "added N packages". When they are already there, npm-reflink leaves them as they are and says `up to date`. |
| Before 11.6.2 | npm-reflink links a command that npm leaves out. When two packages provide the same command and one is skipped because it is for another platform or left out by `--omit`, older npm can create no link. npm-reflink links the installed package's command, as npm does since 11.6.2. |
| Before 11.6.2 | When a bundled package needs another version of a package in its bundle, npm can warn "invalid or damaged lockfile detected" about the lockfile it is writing. npm-reflink installs the same packages without that warning. |
| Before 11.6.2 | When your project has a skipped optional package with `bundleDependencies` and a package is replaced, `npm install` can count another package that has a command of the same name in "changed N packages". npm-reflink counts only the packages it changed. |
| Before 11.6.2 | npm deletes the optional packages it skips, such as one for another platform, only after the install scripts of your dependencies ran. Such a script can still see their empty folders, and the dependencies npm removes along with them. With npm-reflink neither is ever there. |
| Before 11.3.0 | `npm install --omit=…` over an existing `node_modules` can delete a package that an installed package bundles, when only an optional package that npm skips, such as one for another platform, needs the installed one. It happens in a project with workspaces, with a package in both `dependencies` and `devDependencies`, or with `legacy-peer-deps=true` and `peerDependencies`. npm-reflink keeps the bundled package. |
| Before 11.6.0 | npm-reflink replaces `${VAR?}` in `.npmrc` with an empty string when `VAR` isn't set, as npm does since 11.6.0. Older npm doesn't know this form and keeps the text, so it can read such a setting differently. |
| Before 10.8.1 | `npm ci` doesn't empty the `node_modules` of a workspace first. When a script fails, npm leaves the packages that were already in it, and npm-reflink removes them. |
| 10.8.0 | `npm ci` keeps workspaces' existing `node_modules` folders instead of deleting them first, so it can leave packages behind or count fewer packages in "added N packages". npm-reflink replaces workspace `node_modules` during `npm ci`, as npm does since 10.8.1. |
| 10 | npm warns that a package is deprecated even when only a skipped optional package needs it, so it isn't installed. npm-reflink doesn't warn about it. |
| 10 | When your project has a skipped optional package with `bundleDependencies`, `npm install` can leave an empty `node_modules` folder in a package whose dependency moved, if another package had a command of the same name. npm-reflink leaves no such folder. |
| 10 | When `npm install` replaces an installed package with a skipped optional package that has `bundleDependencies`, npm can fail with `ENOENT` while loading the skipped bundle. npm-reflink completes the install. |
| 10 | When your project has a skipped optional package, and a dependency inside its folder has `bundleDependencies`, npm can leave that dependency behind in `node_modules`, without the skipped package. npm-reflink leaves nothing there. |
| 11.3.0 to 11.6.1 | npm lists the optional packages it skipped in `node_modules/.package-lock.json`, most of them marked `ideallyInert`, and counts them in "added N packages". That includes an optional package that npm removed because its install script failed, and before 11.6.1 also an optional `file:` folder that `--omit` leaves out and whose script failed. After npm resolves a non-linked install, npm-reflink lists and counts skipped packages when every skip is an unsupported platform package outside a bundle and none is omitted. Other fresh installs can omit these entries and counts. When npm made `node_modules` and nothing changes, it keeps npm's entries. |
| 11.3.0 to 11.6.1 | When npm made `node_modules`, the next `npm install` can add a package that only a skipped optional package needs, such as one for another platform. It does that when the added package has a command and the skipped one has none. npm-reflink leaves the package out, as `npm ci` does, and npm since 11.6.2. |
| 11.3.0 to 11.13.0 | When a root `overrides` entry only has rules for the dependencies of a package, such as `{ "a": { "b": "1.0.0" } }`, and a workspace needs another version of `a` than the one at the top of `node_modules`, `npm ci` and `npm install` leave out the workspace's own copy. `package-lock.json` still lists it, but the workspace gets the other version. When installing straight from `package-lock.json`, npm-reflink installs the copy; when npm resolves the tree first, npm takes over. |
| 11.5.0 to 11.6.2 | In some projects, a fresh `npm install` with npm drops optional packages for other platforms from `package-lock.json`. npm-reflink keeps them. |
| 11.6.1 | When `npm install --omit=…` over an existing `node_modules` replaces a package, npm can create an empty folder in it for a dependency that `--omit` leaves out. npm-reflink doesn't. |
| 11.6.1, 11.6.2 | When several packages at the same depth have `bundleDependencies` and need the same package, but only some have it as a peer dependency, the bundle npm finishes reading last decides that package's `peer` flag in the lockfiles. npm-reflink uses the order in which npm starts them, so its flag can differ from npm's. In most projects npm writes the same flag in every install, so the difference stays. When two bundles need about the same number of reads, npm can finish them in either order. The installed files are the same. |
| 11.6.1, 11.6.2 | `npm ci --omit=peer` can leave out a dependency of your project, when another package has it as a peer dependency. npm-reflink installs it. |
| 11.6.2 and later | When npm skips an optional package that contains a link to another package, it takes that other package, and the packages in its folder, out of its own tree too. They are installed, but npm doesn't count them in "added N packages" or list them in `node_modules/.package-lock.json`. npm-reflink does both. |
| 11 and later | npm warns `gitignore-fallback` when it packs a Git dependency that has a `.gitignore` and no `.npmignore`. When npm-reflink 0.6.0 stored the dependency, a newer version reuses it without that warning until the dependency is prepared again, such as for a new commit or npm version. |
| 11 and later | With `install-strategy=linked`, npm can count a package it didn't add in "added N packages", when your project has a skipped optional package. npm-reflink counts only what it added. |
| 11 and later | With `install-strategy=linked`, `node_modules/.package-lock.json` can differ in two ways. npm can add the `integrity` of a package when nothing has to be installed, and leave it out again in the next install. It can also keep listing a package with `bundleDependencies` that it has removed. npm-reflink does neither. |
| 12 and later | With `install-strategy=linked`, removing a package with `bundleDependencies` can make npm delete the top-level link of a package your project still depends on, with the link of its command, leave an empty scope folder behind, and keep an absent bundled entry in `node_modules/.package-lock.json`. npm-reflink keeps the links and leaves neither. |
| 11.18.0 and later | With `install-strategy=linked`, npm ignores an `allowScripts` rule for a package whose `package-lock.json` entry has no `resolved`, because it can't tell the package's name. npm 11 runs a script that the rule denies, and npm 12 doesn't run one that it allows. npm-reflink finds the rule by the package's name and follows it, except when npm takes over the install. |
| 11 and later | With `install-strategy=linked`, npm can unpack a nested dependency beneath a top-level store link while replacing that link, which can fail on a warm cache (exiting with `ENOENT` for a required dependency) or delete workspace folders. When npm takes over, npm-reflink waits for the store link before unpacking beneath it, keeping workspaces intact, completing the install and leaving the unpacked package in `.store`. |
| All | When an unchanged package with `bundleDependencies` also has a non-bundled package inside its `node_modules`, an in-place `npm install` can lose the installed copy of that child in its tree diff and count it in "added N packages". npm-reflink leaves the child untouched and doesn't count it. |
| All | During an in-place `npm install`, npm can crash with `ERR_INVALID_ARG_TYPE` while moving retired folders back. When the Fast-Path handles the install, it finishes cleanly; when npm takes over and both sides hit the crash, `.bin` links can differ. |
| All | When a Git dependency is pinned to a commit and this machine has a prepared copy of it, npm-reflink installs the copy without asking the server. npm fails when the commit was removed or the server is down. GitHub, GitLab and Bitbucket are the exception: npm-reflink still makes the request to them that npm makes. The same goes for a dependency on a commit that only a bundled package satisfies. Without a copy, npm-reflink fails as npm does. |
| All | During `npm ci`, and `npm install` without a `node_modules` folder, install scripts of your dependencies can already see the finished `node_modules/.package-lock.json`. npm writes it only after they ran. |
| All | `npm ci` deletes a workspace's `node_modules` folder when nothing belongs in it. npm leaves the empty folder. |
| All | When `node_modules` contains a non-empty read-only folder (such as mode `0555`), `npm ci` still replaces `node_modules` and makes read-only folders you own writable to remove the old tree. npm fails with `EACCES` and leaves the folder behind. |
| All | When two packages that another one bundles have a command of the same name, npm makes both files executable. npm-reflink does that only for the one that `.bin` links to. |
| All | When a dependency's `preinstall` script replaces its command's file with a hardlink to a file of another package, npm makes that shared file executable. If npm-reflink hardlinked the file from the Package Store, only the command becomes executable, as a file of its own. |
| All | Files in `node_modules` that a script hardlinked to each other become separate files with the same contents, when npm-reflink gives a `node_modules` its own files, before your project's own scripts or with `NPM_REFLINK_HARDLINKS=0`. |
| All | During `npm ci`, and `npm install` without a `node_modules` folder, `preinstall` scripts of your dependencies can already see the links in `.bin`, and the files behind them are executable. npm creates the links only after the `preinstall` scripts. A script that copies such a file copies the execute bit too. |
| All | When a script makes exactly the `.bin` link that npm would make later, with the same name and target, and then an install script fails, npm keeps that link. npm-reflink can't tell it from its own and removes it. |
| All | When install scripts of several required dependencies fail, npm reports only the first failure it notices. npm-reflink prints the same error for the first one it notices, then lists the others with their exit codes and output. When they fail within a few milliseconds of each other, the first one can be another than npm's, which can vary from run to run too. The exit code is that of the first one. The install fails and is undone either way. |
| All | npm can warn that a bundled package is deprecated when it resolves the dependencies again. npm-reflink doesn't repeat that warning. |
| All | When the registry's `deprecated` value is an empty object or list, npm warns, but leaves the value out of `package-lock.json`. When npm resolves the dependencies first, npm-reflink prints no warning for it. |
