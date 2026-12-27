# Platforms and limitations

## Supported platforms

| OS | Architectures | Release binary |
| --- | --- | --- |
| macOS | arm64, x86_64 | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Linux, glibc 2.17 or later | arm64, x86_64 | `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu` |
| Linux, musl | arm64, x86_64 | `aarch64-unknown-linux-musl`, `x86_64-unknown-linux-musl` (static) |

Windows and other operating systems are not supported. The npm package and the install script refuse to install there.

## npm and Node.js versions

| Tool | Versions |
| --- | --- |
| npm | 10 (10.8.0 or later), 11, and 12. CI runs the end-to-end tests on npm 10, npm 11, and the latest npm. On any other version, older or newer, npm-reflink leaves npm unchanged. |
| Node.js | 18 or later for the `npm-reflink` npm package. The hook runs on the Node that runs npm. |

A new npm major can change the tree, the lockfile or which scripts run, so npm-reflink waits until it is tested with that major. New minor and patch versions of a supported major work as before. npm 10 releases before 10.8.0 lack files npm-reflink needs to run install scripts, so npm runs unchanged there too.

- `npm-reflink doctor` warns when your npm is untested or too old. `NPM_REFLINK_DEBUG=1` prints the reason on each install.
- If your npm is too old, update it, for example with `npm install -g npm@10`.
- If your npm is newer than the supported ones, a newer npm-reflink may support it. Update npm-reflink, then run `npm-reflink enable`: the old hook leaves npm unchanged, so an install can't replace it with the new one.
- To try npm-reflink on an unsupported npm anyway, such as a prerelease of a new major, set `NPM_REFLINK_UNTESTED_NPM=1`. The install may then differ from npm's.

## Materialization by filesystem

The store and the project must be on the same filesystem for clones and hardlinks. Otherwise npm-reflink copies every file.

| OS and filesystem | Regular packages | Packages that need private files |
| --- | --- | --- |
| macOS, APFS | Clone of the whole directory (`clonefile`) | Clone |
| macOS, other filesystems | Hardlink | Copy |
| Linux, Btrfs or XFS with `reflink=1` | Hardlink | Clone of each file (`FICLONE`) |
| Linux, ext4, tmpfs, and others without `FICLONE` | Hardlink | Copy |
| Store and project on different filesystems | Copy | Copy |

A package needs private files when any of these is true:

- Its install scripts run in this install. With `--ignore-scripts`, or when the Script Policy skips them, the package is hardlinked like any other.
- The install runs root or workspace lifecycle scripts, such as `patch-package`. When npm 10 does the install, it runs the `prepare` script of a workspace or a linked `file:` folder even with `--ignore-scripts`, and that counts too.
- On Linux, your umask hides files from group or others.
- `NPM_REFLINK_HARDLINKS=0` is set.

The first `npm install` after you set `NPM_REFLINK_HARDLINKS=0` gives every file of an existing `node_modules` its own copy, also in packages the install doesn't change. That includes files hardlinked to somewhere other than the Package Store, such as pnpm's store. Their contents stay as they are, and your edits too. It prints this warning first, unless `--silent` or `--loglevel=error` hides npm's warnings:

```text
npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: this node_modules shares files with other folders, such as the npm-reflink store. Giving every file its own copy; this happens once.
```

That install can take longer than plain npm, and on a filesystem without clones the copies need as much disk space as the files. If a file can't be copied, for example because the disk is full, a second warning says why and that files may still be shared. npm then installs as usual, and the next install tries again.

Before the project's own or a workspace's lifecycle scripts run, every file of an existing `node_modules` that is still shared gets its own copy too, without a message. `npm run` doesn't do this, so a script you start by hand can still meet read-only hardlinked files.

Before npm runs a dependency's lifecycle scripts later, during `npm install`, `npm ci` or `npm rebuild`, the hook gives that package private files if it still holds hardlinks into the Package Store.

`npm-reflink doctor` reports whether the current directory and the store support clones.

## Limitations

### When the Fast-Path falls back to npm

These send an install to npm's normal path, with the Extract Hook, before `node_modules` changes. The install still works and still reuses the Package Store, but npm does the work.

`npm-reflink plan --all-reasons -- ci` lists every reason for your project ([Find out why an install falls back](usage.md#find-out-why-an-install-falls-back)).

| Area | Falls back when |
| --- | --- |
| Command | The command is `npm update`. Package names are on the command line, as in `npm install lodash`. |
| Flags | A flag is outside the supported set. Supported: `--ignore-scripts`, `--foreground-scripts`, `--legacy-peer-deps`, `--production`, `--offline`, `--prefer-offline`, `--fund`, and `--rebuild-bundle`, each with its `--no-` form. `--no-audit`, `--no-progress`, and `--no-save` are supported, but `--audit`, `--progress`, and `--save` fall back. Also supported: `--omit`, `--include`, `--loglevel`, `--install-strategy`, `-s`, `--silent`, `-q`, `--quiet`, and the Script Policy flags, such as `--allow-scripts`. |
| npm config, from `.npmrc`, `npm_config_*`, or a flag | `install-strategy` is `nested` or `shallow`, or `linked` on an npm without the modern isolated layout (npm 10 and older npm 11) or combined with `legacy-peer-deps=true`, root `bundleDependencies`, `bundleDependencies: true` in a package, or patched packages. It also falls back when a package outside a bundle depends on a bundled package. `global`, `dry-run`, `package-lock-only`, `force`, `install-links`, `engine-strict`, or `json` is `true`. `audit=true` is set in an `.npmrc` file or as `npm_config_audit`. npm's default doesn't count, and npm's order decides: `--no-audit`, or `audit=false` in the project over `audit=true` for the user, stays on the Fast-Path. A `workspace` filter (`-w`), `workspaces=false`, or `bin-links=false` is set. `package-lock=false` is set for `npm install`. `legacy-peer-deps` would change the locked tree. An npm `umask` clears execute bits. |
| Lockfile | There is no `package-lock.json`, or it is version 1. It is out of sync with `package.json` or the workspaces. The [In-Process Resolver](how-it-works.md#in-process-resolver) handles some of these projects itself. It leaves the rest to npm. It marks an entry `extraneous` that npm would keep, other than a bundled package, or doesn't mark one that npm would prune. It has extraneous entries, npm's version is unknown, and the command is `npm ci`. `npm install` would convert it from version 3 to 2, or it is version 2 without its legacy `dependencies`: npm then saves the corrected file, and later installs take the Fast-Path. Until you commit that file, every fresh checkout goes to npm, including a CI job that runs `npm install`. With `lockfile-version=1`, `npm install` always goes to npm. `npm ci` and `--no-save` stay on the Fast-Path in these three cases. An `.npmrc` or the environment sets `lockfile-version` to a value npm doesn't accept, such as `4`, even if another value overrides it: npm then stops with an error or prints a warning, so `npm install`, `npm ci` and `--no-save` all go to npm. `npm install` would save it without extraneous entries, but npm would also refresh the root or a workspace entry from its `package.json`, or can't write it. A dependency of the root project, a workspace or a linked folder is missing or outside its range. A dependency on a tag, a Git repository or a URL gets a bundled package, and npm-reflink has no saved answer from npm for it or the answer changed. In these two cases npm resolves the tree first, and the Fast-Path still installs it when npm accepts it. |
| Dependency types | A `file:` dependency, a remote tarball URL, or a link to a folder that isn't a workspace. On npm before 11.6.2, a link inside a package's bundled dependencies to a package that npm skips, for example because it is for another platform. npm adds such a link when the bundle has a version that one of its own packages can't use. A Git dependency not pinned to a full commit, or one `allow-git` blocks. A dependency with its own `npm-shrinkwrap.json`. An entry with no SHA-512 that npm-reflink can't find on this machine. A package's tarball ships a copy of another package without the bundled dependencies that copy lists, and npm downloads the copy again. |
| `package.json` | Root `overrides` npm-reflink can't verify, such as a dist-tag or a Git value. npm 12 manifest extensions (`packageExtensions`, `.npm-extension`). A workspace glob it doesn't parse. Workspace `bundleDependencies`. |
| Scripts | On npm 12, the root project has a `preinstall` script. On npm 11.16 and later, `strict-allow-scripts` is set and a dependency's scripts aren't in `allowScripts`, or a workspace sets `allowScripts`. |
| Existing install | `npm install` runs over a `node_modules` that needs changes. On npm before 11.6.2, npm resolves the tree over a `node_modules` that has a bundle with a version one of its own packages rejects, and npm doesn't count that package as bundled: npm then downloads or moves packages of the bundle. `npm ci` replaces the tree and doesn't fall back. |
| Missing packages | A package npm-reflink can't fetch exactly as npm would, or a fetch fails. |
| Environment variables | `NPM_REFLINK_FAST_PATH=0`. `NPM_REFLINK_PREFETCH=0` with missing packages. `NPM_REFLINK_GIT_CACHE=0` with Git dependencies. |

### Other limitations

| Limitation | What to do |
| --- | --- |
| npm runs as plain npm when it starts outside a shell that has the hook, such as from an IDE, a service, or CI. | Set `NODE_OPTIONS` there. See [IDEs and CI](usage.md#ides-and-ci). |
| Hardlinked files keep the Store Entry's read-only modes, not npm's `0644` and `0755`. A tool that edits files in `node_modules` in place can fail. So can a package's install script run outside npm after an install that skipped it, such as `node node_modules/esbuild/install.js`. If you or a script make such a file writable, it can become read-only again after a later install, in this or another project. An execute bit you or a tool adds stays, and later projects get it too: once `electron-builder` has made `7za` from `7zip-bin` executable in one project, it is `0555` or `0755` in the next, where npm gives `0644`. | Set `NPM_REFLINK_HARDLINKS=0`, or run the script with `npm rebuild <package>`. |
| The first `npm install` with `NPM_REFLINK_HARDLINKS=0` over a `node_modules` that shares files prints a warning npm doesn't print, and copies those files. | Nothing: it happens once. Or run `npm ci`, which builds a new tree without the warning. |
| An install straight from `package-lock.json`, or one the [In-Process Resolver](how-it-works.md#in-process-resolver) resolves, doesn't run npm's audit, so npm's "audited N packages" and "found N vulnerabilities" lines are missing. A Fast-Path Install after npm resolves the tree still audits. | Run `npm audit`, or `npm ci --audit`, which hands the install to npm. Set `audit=true` in `.npmrc` to do that on every install. |
| npm updates a `yarn.lock` next to `package-lock.json` on every install. npm-reflink leaves the file as it is and prints a warning, so its versions can fall behind `package-lock.json`. Without a `package-lock.json`, npm still takes the versions from `yarn.lock`. An install that goes to npm updates it as usual. | Delete `yarn.lock` if you don't use Yarn, or run plain npm without the hook to update it. |
| With `--prefer-online`, npm-reflink reuses local tarballs even if the registry would now reject the request. | Run plain npm without the hook to check registry access. |
| With `--timing`, the timing file and stderr cover only the steps npm runs. | Run plain npm without the hook to measure phases the Fast-Path replaces. |
| A cold install with a lockfile and empty caches still downloads every tarball, so it gains less than a warm one: typically 1.1× to 2× faster than npm on larger projects. | None. The large gains come from the second install on. |
| When downloading tarballs directly, npm-reflink uses Mozilla's root certificates. If they reject a certificate that Node accepts, npm's pacote downloads instead, after one failed TLS handshake. The next installs from that registry use pacote at once, for 30 days. If Node rejects it too, as with a corporate root CA trusted only by the OS, npm reports the error. With `NODE_EXTRA_CA_CERTS`, `ca`, `cafile`, or `--use-system-ca`, npm-reflink always downloads with pacote. | Set `NPM_REFLINK_NATIVE_FETCH=0` to always download through npm's pacote. |
| An install that resolves the dependency graph (no lockfile, `npm install <pkg>`, `npm update`) still runs npm's resolver, unless the [In-Process Resolver](how-it-works.md#in-process-resolver) handles the project. Resolution Prefetch makes it 1.2× to 4× faster than npm, and a cold one comes close to pnpm. With a warm cache, pnpm and bun stay faster. | Commit `package-lock.json` and use `npm ci` where you can. |
| When a package depends on another one by a tag such as `latest`, a Git repository or a URL, and only a bundled package satisfies that, an install is slower than in npm-reflink 0.7.0 and before, by 0.1 to 0.2 s when it is repeated and up to 0.5 s the first time. With `NPM_REFLINK_HARDLINKS=0`, a repeated `npm install` takes as long as the first one. It isn't slower than npm, except on macOS when npm has to resolve the tree again, because the tag moved or npm rejects the lockfile: such an install can take about 4 to 6 ms longer than with plain npm. npm checks such a dependency in every install, and earlier versions of npm-reflink skipped that check. For a dependency pinned to a Git commit, a repeated install takes as long as the first one, unless this machine has a prepared copy of that commit, for example because your project installs it too. | None. The check needs the registry or the Git server, as in npm. |
| After you switch from npm 11.6.2 or later to an older npm, the first `npm install` can be about 50 ms slower than npm in a small project. It happens when npm skips an optional package that needs a package with bundled dependencies, and the newer npm left those out of `package-lock.json`. The older npm adds them again, so npm-reflink lets it resolve the tree. When the published bundle lacks one of its own dependencies, npm corrects the lockfile twice, and the second install is slower too. | None. The installs after that are fast again. Use one npm version for the project to avoid it. |
| On Linux, the first `npm install` without a lockfile and `node_modules` can take about 25 to 45 ms longer than npm, if all installs before it took the Fast-Path. Those installs don't load npm's installer, so this one fills npm's [compile cache](https://nodejs.org/api/module.html#module-compile-cache). It happens once, and again after that cache is emptied, for example when a restart clears the temp directory. | None. The installs after it are faster than npm again. |
| The first `npm install <package>` or install without a lockfile takes about 1 to 4 ms longer than the hook's earlier versions did. It happens once after you install or update npm-reflink or Node.js, because the hook then compiles the half that installs with a lockfile don't use. | None. The installs after it are faster than before. |
| The first install that runs the project's own scripts over a `node_modules` that shares files, such as after you add a `postinstall` or install with `--ignore-scripts`, can take longer than npm. It copies every shared file first, so that a script can't change files other projects use. For 385 packages with 8,000 files on Linux, that added up to about 0.6 s. In a small project it is still faster than npm, and on APFS nothing is shared. | None. It happens once per `node_modules`. A CI job that runs `npm ci --ignore-scripts` and then `npm rebuild` copies each time, but the two together stay faster than npm. |
| If that install is killed while it copies files, and you delete `package-lock.json` before another install finishes, the new `package-lock.json` can lack `resolved` and `integrity`. | Run `npm install` once before you delete `package-lock.json`, or `npm ci`. |
| On macOS, adding or removing a package can take longer than npm in a project with its own `preinstall`, `install`, `postinstall` or `prepare` script. npm does this install itself, and npm-reflink's checks around it take a few milliseconds. On an Apple M5 with npm 11, removing one took 9 ms longer in a project with 5 packages, and adding or removing one 9 to 21 ms longer in one with 386. | None. |
| The first install after a restart, a power loss or a crash can be slower, if packages were added to the store shortly before it. npm-reflink can't tell whether they reached the disk, so it unpacks the ones this install needs again from npm's cache, and downloads those the cache no longer has. The store is synced once no install has used it for 60 seconds, by a background process that nothing waits for. A machine that always stops sooner, such as a short job in a virtual machine with a persistent disk, pays this each time. | None. Otherwise the installs after it are fast again. |
| A restored built dependency skips what its scripts wrote outside the package, such as the browser Cypress or Puppeteer downloads into `~/.cache`. | Run the package's own install command, or set `NPM_REFLINK_BUILD_CACHE=0`. |
| The first install that uses a damaged Store Entry installs the damage, where npm would recover. npm-reflink checks the entries once no install has used the store for 5 seconds, so installs before that can get the damage too, and a container that ends sooner isn't checked. Later installs get a sound copy. | Run `npm ci` again in the project the [warning](usage.md#damaged-packages-in-the-store) names. |
| A store on another filesystem than your projects means copies, not clones or hardlinks. | Set `NPM_REFLINK_DIR` to a folder on the same filesystem as your projects. |
| `npm-reflink doctor --benchmark` doesn't run on projects with workspaces or `file:` and `link:` dependencies. | None. |

### Small differences from npm

In these cases a detail of the install differs from npm's. They are rare and none has a known harmful effect, so npm-reflink leaves them as they are.

| npm | Difference |
| --- | --- |
| Before 11.18.0 | When `--omit` leaves out a `file:` package whose folder has a `node_modules` of its own, each `npm install` installs the packages in it again and counts them in "added N packages". When they are already there, npm-reflink leaves them as they are and says `up to date`. |
| Before 11.6.2 | npm-reflink links a command that npm leaves out. When two packages provide the same command and one is skipped because it is for another platform or left out by `--omit`, older npm can create no link. npm-reflink links the installed package's command, as npm does since 11.6.2. |
| Before 11.6.2 | When a bundled package needs another version of a package in its bundle, npm can warn "invalid or damaged lockfile detected" about the lockfile it is writing. npm-reflink installs the same packages without that warning. |
| Before 11.6.2 | When your project has a skipped optional package with `bundleDependencies` and a package is replaced, `npm install` can count another package that has a command of the same name in "changed N packages". npm-reflink counts only the packages it changed. |
| Before 11.6.2 | npm deletes the optional packages it skips, such as one for another platform, only after the install scripts of your dependencies ran. Such a script can still see their empty folders, and the dependencies npm removes along with them. With npm-reflink neither is ever there. |
| Before 11.3.0 | `npm install --omit=…` over an existing `node_modules` can delete a package that an installed package bundles, when only an optional package that npm skips, such as one for another platform, needs the installed one. It happens in a project with workspaces, with a package in both `dependencies` and `devDependencies`, or with `legacy-peer-deps=true` and `peerDependencies`. npm-reflink keeps the bundled package. |
| Before 11.6.0 | npm-reflink replaces `${VAR?}` in `.npmrc` with an empty string when `VAR` isn't set, as npm does since 11.6.0. Older npm doesn't know this form and keeps the text, so it can read such a setting differently. |
| 10 | npm warns that a package is deprecated even when only a skipped optional package needs it, so it isn't installed. npm-reflink doesn't warn about it. |
| 10 | When your project has a skipped optional package with `bundleDependencies`, `npm install` can leave an empty `node_modules` folder in a package whose dependency moved, if another package had a command of the same name. npm-reflink leaves no such folder. |
| 11.3.0 to 11.6.1 | npm lists the optional packages it skipped in `node_modules/.package-lock.json`, most of them marked `ideallyInert`, and counts them in "added N packages". npm-reflink does neither when it installs. When npm made `node_modules` and nothing changes, it keeps npm's entries. |
| 11.3.0 to 11.6.1 | When npm made `node_modules`, the next `npm install` can add a package that only a skipped optional package needs, such as one for another platform. It does that when the added package has a command and the skipped one has none. npm-reflink leaves the package out, as `npm ci` does, and npm since 11.6.2. |
| 11.3.0 to 11.13.0 | When a root `overrides` entry only has rules for the dependencies of a package, such as `{ "a": { "b": "1.0.0" } }`, and a workspace needs another version of `a` than the one at the top of `node_modules`, `npm ci` and `npm install` leave out the workspace's own copy. `package-lock.json` still lists it, but the workspace gets the other version. npm-reflink installs the copy. |
| 11.5.0 to 11.6.2 | In some projects, a fresh `npm install` with npm drops optional packages for other platforms from `package-lock.json`. npm-reflink keeps them. |
| 11.6.1 | When `npm install --omit=…` over an existing `node_modules` replaces a package, npm can create an empty folder in it for a dependency that `--omit` leaves out. npm-reflink doesn't. |
| 11.6.1, 11.6.2 | `npm ci --omit=peer` can leave out a dependency of your project, when another package has it as a peer dependency. npm-reflink installs it. |
| 11.6.2 and later | When npm skips an optional package that contains a link to another package, it takes that other package, and the packages in its folder, out of its own tree too. They are installed, but npm doesn't count them in "added N packages" or list them in `node_modules/.package-lock.json`. npm-reflink does both. |
| 11 and later | npm warns `gitignore-fallback` when it packs a Git dependency that has a `.gitignore` and no `.npmignore`. When npm-reflink 0.6.0 stored the dependency, a newer version reuses it without that warning until the dependency is prepared again, such as for a new commit or npm version. |
| 11 and later | With `install-strategy=linked`, npm can count a package it didn't add in "added N packages", when your project has a skipped optional package. npm-reflink counts only what it added. |
| 11 and later | With `install-strategy=linked`, `node_modules/.package-lock.json` can differ in two ways. npm can add the `integrity` of a package when nothing has to be installed, and leave it out again in the next install. It can also keep listing a package with `bundleDependencies` that it has removed. npm-reflink does neither. |
| 11 and later | `npm ci` can reject a `package-lock.json` that npm wrote itself with "Missing: … from lock file", such as with an `overrides` rule for a package that another one needs as a peer dependency. npm-reflink installs what the lockfile lists. |
| All | When a Git dependency is pinned to a commit and this machine has a prepared copy of it, npm-reflink installs the copy without asking the server. npm fails when the commit was removed or the server is down. GitHub, GitLab and Bitbucket are the exception: npm-reflink still makes the request to them that npm makes. The same goes for a dependency on a commit that only a bundled package satisfies. Without a copy, npm-reflink fails as npm does. |
| All | During `npm ci`, and `npm install` without a `node_modules` folder, install scripts of your dependencies can already see the finished `node_modules/.package-lock.json`. npm writes it only after they ran. |
| All | `npm ci` deletes a workspace's `node_modules` folder when nothing belongs in it. npm leaves the empty folder. |
| All | When `node_modules` contains a non-empty read-only folder (such as mode `0555`), `npm ci` still replaces `node_modules` and makes read-only folders you own writable to remove the old tree. npm fails with `EACCES` and leaves the folder behind. |
| All | When two packages that another one bundles have a command of the same name, npm makes both files executable. npm-reflink does that only for the one that `.bin` links to. |
| All | When a dependency's `preinstall` script replaces its command's file with a hardlink to a file of another package, npm makes that shared file executable. If npm-reflink hardlinked the file from the Package Store, only the command becomes executable, as a file of its own. |
| All | Files in `node_modules` that a script hardlinked to each other become separate files with the same contents, when npm-reflink gives a `node_modules` its own files, before your project's own scripts or with `NPM_REFLINK_HARDLINKS=0`. |
| All | During `npm ci`, and `npm install` without a `node_modules` folder, `preinstall` scripts of your dependencies can already see the links in `.bin`, and the files behind them are executable. npm creates the links only after the `preinstall` scripts. A script that copies such a file copies the execute bit too. |
| All | When install scripts of several required dependencies fail, npm reports only the first failure it notices. npm-reflink prints the same error for the first one it notices, then lists the others with their exit codes and output. When they fail within a few milliseconds of each other, the first one can be another than npm's, which can vary from run to run too. The exit code is that of the first one. The install fails and is undone either way. |
| All | npm can warn that a bundled package is deprecated when it resolves the dependencies again. npm-reflink doesn't repeat that warning. |
| All | When the registry's `deprecated` value is an empty object or list, npm warns, but leaves the value out of `package-lock.json`. When npm resolves the dependencies first, npm-reflink prints no warning for it. |
