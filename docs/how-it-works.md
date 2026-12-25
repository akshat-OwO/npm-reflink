# How it works

npm-reflink runs inside npm. It builds `node_modules` from a machine-wide Package Store and leaves the network to npm.

[GLOSSARY.md](../GLOSSARY.md) defines the capitalized terms. [Platforms and limitations](platforms.md) lists what each platform supports and when npm-reflink falls back to npm.

## The hook

- `npm-reflink enable` writes `~/.npm-reflink/hook.cjs` and adds a block to your shell profile. The block adds `--require <hook>` to `NODE_OPTIONS` if the hook file exists. It uses only shell builtins, so it starts no process.
- `hook.cjs` is a small loader. The hook itself is `hook-main-<digest>.cjs` next to it, named after a hash of its contents. `build.rs` hashes the bundle, so a command knows the name without filling in the hook. The loader compiles it from a V8 code cache, `hook-main-<digest>.cjs.<node version>-<platform>-<arch>-<tag>.v8cache`, which the first install the hook sees on that Node and set of V8 flags writes at exit. The tag is a hash of Node's path when this hook is all that `NODE_OPTIONS` and the command line give Node. Otherwise it is V8's own tag for its version and flags, which takes longer to get. V8 rejects a cache of another version or other flags, whatever its name. Compiling the hook without the cache adds about 2 ms to every npm start. The loader checks `NPM_REFLINK=0` and npm's entry point first, so other Node processes read nothing more. `npm-reflink` holds `hook.lock` while it writes these files and removes other versions' files.
- Node loads the hook in every process. The hook returns at once unless the process is npm.
- It acts on these npm commands:

  | Command | What the hook does |
  | --- | --- |
  | `ci`, `clean-install` | Tries the Fast-Path Install, then falls back to the Extract Hook. |
  | `install`, `i`, `add` | Same as `ci`. Package names on the command line, as in `npm install lodash`, always fall back to the Extract Hook. |
  | `update`, `up`, `upgrade` | Extract Hook only. |
  | `rebuild`, `rb` | Gives each package private files before npm runs its scripts, if it still holds hardlinks into the Package Store. |
  | Anything else | Nothing. |

- On an npm version npm-reflink [doesn't support](platforms.md#npm-and-nodejs-versions), the hook does nothing for these commands either.
- If the hook or the binary fails, npm installs as it would without npm-reflink.
- npm turns on Node's [module compile cache](https://nodejs.org/api/module.html#module-compile-cache) in the first lines of its `lib/cli.js`. When the hook needs npm's modules, it loads them before those lines run, so it turns the same cache on first. It does so only if this npm's `lib/cli.js` calls `enableCompileCache()` without an argument. Before npm resolves or installs, the hook always turns it on, except on macOS: files loaded before the cache is on never get into it, so every later install would compile them again. The first install after a change of npm or Node.js version is therefore slower than the next ones, because Node saves npm's compiled code once, as it does for plain npm. On macOS, the hook turns the cache on only if npm's installer is already in it, for example after `npm ls`. Node writes one file per module when npm exits, and on APFS the several hundred files would make the first install slower than in v0.6.0 ([tried alternative](../.out-of-scope/background-compile-cache.md)). A Fast-Path Install that only needs a few of npm's modules, for example to run scripts, turns it on only if npm's installer is already in the cache, because filling it takes longer than compiling them. A Fast-Path Install that needs none of npm's modules never turns it on.
- Before npm resolves or installs, the hook also replaces the function Node uses to find modules, `Module._findPath`, in the npm process (`hook/main/npm-patches/module-search.cjs`). For each module, Node asks the file system about one possible file after another. The hook reads each of npm's folders once instead. It only answers for files inside npm's own folder and passes everything else to Node's function. Node's function stays in place on Windows, when it's missing or another tool has already changed it, and when npm may replace its own files, as in `npm install -g npm`. Install scripts and other programs npm starts always keep Node's function. There is no separate switch.
- npm loads some modules in every install that an install never uses: `sigstore`, for `npm audit signatures`, and Arborist's `query-selector-all.js`, for `npm query` and `npm sbom`. The hook loads each one when npm first uses it (`hook/main/npm-patches/load-when-used.cjs`), and only if the file that loads it, pacote's `lib/registry.js` or Arborist's `lib/node.js`, mentions it in the known places and nowhere else. The conditions for replacing Node's module search apply here too.
- When the command line names packages, npm always resolves, so the hook doesn't run the binary first (`hook/main/cli/added-packages.cjs`). npm's own config code tells the names from the values of flags, so `npm install --omit dev` still takes the Fast-Path. The binary also rewrites a hook from another release. So the hook records the size of its binary, and runs the binary first if the size has changed.
- `NPM_REFLINK=0` turns the hook off for one process.

[ADR 0001](adr/0001-node-options-interception.md) explains why the hook uses `NODE_OPTIONS`.

## Which path an install takes

```mermaid
flowchart TD
    start["npm ci or npm install"] --> hook{"Hook loaded through NODE_OPTIONS?"}
    hook -->|no| plain["Plain npm"]
    hook -->|yes| eligible{"Lockfile, package.json, flags and config eligible?"}
    eligible -->|no| npmpath["npm's normal install, with the Extract Hook"]
    eligible -->|yes| present{"Every package in the Package Store or npm's cache?"}
    present -->|yes| fast["Fast-Path Install"]
    present -->|no| prefetch["Fast-Path Prefetch: npm's pacote fetches only the missing tarballs"]
    prefetch -->|"all fetched"| fast
    prefetch -->|"a fetch failed"| npmpath
```

Every fallback happens before `node_modules` changes. Run `npm-reflink plan --all-reasons -- ci` to see why a project falls back ([Find out why an install falls back](usage.md#find-out-why-an-install-falls-back)).

## Fast-Path Install

The Fast-Path Install builds `node_modules` straight from `package-lock.json`, before npm's Arborist loads.

- **What it checks.** `package-lock.json` (version 2 or 3) is in sync with `package.json`, and every flag and npm config value is one it handles. Every entry is a registry package with a SHA-512 integrity, a workspace, or a Git dependency pinned to a commit.
- **What it writes.** The whole `node_modules` tree, the `.bin` links, and the Hidden Lockfile, swapped into place in one step.
- **An existing tree.** `npm install` over a `node_modules` that matches its Hidden Lockfile, as after `git pull` brings a new `package-lock.json`, updates the tree in place. It adds, replaces and removes only the packages whose lockfile entries changed, keeps the others as they are, build output included, and prints npm's summary of what it added, removed and changed. A file added to or replaced in a workspace's own folder makes the folder newer than the Hidden Lockfile, and npm then reads every installed `package.json` again. The Fast-Path does the same under `install-strategy=hoisted`: it keeps the tree only if each installed name and version matches the Hidden Lockfile and `package-lock.json` describes the same packages, and otherwise npm installs. npm installs instead when the root project or a workspace has lifecycle scripts and `--ignore-scripts` is off, when a package being added or replaced has install scripts, under `install-strategy=linked` on an npm whose linked tree npm-reflink can't update in place (npm 10, for example), or when a workspace link or a bundled dependency changes. npm 10 runs the `prepare` script of workspaces and linked folders even with `--ignore-scripts`. With `NPM_REFLINK_HARDLINKS=0`, npm therefore also installs there when one of them has such a script.
- **Turning hardlinks off.** The first `npm install` with `NPM_REFLINK_HARDLINKS=0` over a `node_modules` that shares files gives the whole tree its own files. The binary only looks: when it finds a shared file, it leaves the install to npm. The hook then prints a warning, the worker copies the files, and npm or the Fast-Path after it resolves goes on. It looks at every file in the root's, the workspaces' and the linked folders' `node_modules`, `.store` included, and copies the ones with more hardlinks than there are names for them in those folders. Copies are made from the installed file, so edits stay, and they keep its modification time. An extended attribute on `node_modules` then says the tree is done, so later installs don't look again ([ADR 0017](adr/0017-record-that-a-tree-shares-no-files.md)). `npm ci` replaces the tree, so it needs neither the check nor the warning.
- **The project's own scripts.** Before an install or `npm rebuild` runs scripts of the project or a workspace, every file in those folders gets its own copy in the same way, without a warning. Each copy replaces its file as soon as it is complete, so a file is always the old or the new one, and a package's folder gets its modification time back when its files are done. If a file can't be read, the rest is still copied. A full disk stops the copying. The scripts then run as with npm, the background check looks at the project's Store Entries afterwards, and the next install copies the files that are left. npm 10 runs the `prepare` script of a linked folder, such as a workspace, even with `--ignore-scripts`. The hook then copies right before the first such script, and packages extracted in that install get private files from the start (`linksWithPrepare` in `hook/main/extract-hook/own-files.cjs`).
- **An out-of-date or missing lockfile.** When `npm install` finds `package-lock.json` missing or out of sync with `package.json`, npm's Arborist resolves the tree as usual. The Fast-Path then installs the tree Arborist resolved, into an empty `node_modules` or in place, and Arborist saves `package-lock.json` itself. When that tree is already installed, as after a workspace's range changes but still fits, it only rewrites the Hidden Lockfile, under the project lock. Arborist doesn't know the contents of a package's bundled dependencies until it unpacks the package, so the Fast-Path takes them from the package's Store Entry. The hook then loads them from the installed package into Arborist's tree, as npm does after unpacking, so the saved `package-lock.json` lists them and the audit covers them. Under `install-strategy=linked`, npm unpacks bundled dependencies inside the bundler's Store Entry, without their own Store Entries or lockfile entries, and leaves them out of the bundler's store key, so the Fast-Path does the same. npm installs instead when a package being added or replaced has install scripts, when the root project has `dependencies` scripts, when it has any install or `prepare` script and `node_modules` is already installed, with `npm install <pkg>`, `--json`, `--long`, `--dry-run`, `--package-lock-only` or a workspace filter, over an existing `install-strategy=hoisted` tree whose Hidden Lockfile lists an orphaned `extraneous` entry, and under `install-strategy=linked` where an existing linked tree goes to npm. When `npm install` finds no `node_modules` and Resolution Prefetch is still downloading some of the resolved packages, the Fast-Path stages the packages already in the Package Store while the rest arrive, and publishes once all have. If a download fails, it falls back before touching `node_modules`, and npm installs and reports the error. `npm ci` still leaves that case to npm. Set `NPM_REFLINK_POST_RESOLVE=0` to send these installs to npm.
- **The commands of workspaces and `file:` folders.** npm links these from the `bin` in the lockfile it loaded, not from the folder's `package.json`, so a changed `bin` gets linked in the next install. When Arborist resolves the tree, the lockfile text the Fast-Path gets already has the new `bin`. The hook therefore sends each `bin` that Arborist loaded and that differs from the folder's `package.json`, and the Fast-Path links those commands and makes those files executable.
- **Packages npm expects in a bundle.** When a tarball ships a bundled package that the lockfile or Arborist's tree doesn't list yet, npm finds that package's dependencies after it unpacks the tarball. A dependency placed beside it, in the bundler's own `node_modules`, then counts as bundled too, and so does what only that dependency needs there. npm doesn't download such a package, even when the tarball lacks it: its folder stays empty, both lockfiles mark it `inBundle`, and "added N packages" leaves it out. The Fast-Path installs the same tree and writes the same lockfiles, but it can still download the package, because it learns what the tarball contains only after it has every package. A package that has bundled dependencies itself is the exception: npm unpacks it to read them, so it is installed. The opposite happens when a bundled package needs the bundler itself: npm can then take other packages in the bundle for unbundled ones and download them again. When such a package lists a bundle of its own that the tarball doesn't contain, npm does the install. On npm before 11.6.2, npm also does the install when it resolves the tree over an installed bundle in which such a package rejects a version the bundle ships. It then downloads or moves packages of that bundle, and which ones count as bundled changes again when npm takes over the installed copies.
- **Skipped packages a bundle replaces.** A tarball can ship another version of a package that is skipped on this machine. After npm unpacks the tarball, it drops the skipped package from `package-lock.json`, together with what only that package needs. The hook applies the same rule to Arborist's tree before it saves the lockfile. When npm would drop a package that gets installed, npm does the install.
- **Dependencies npm resolves again.** When a dependency of the root project, a workspace, or a linked folder is missing from the lockfile or outside its range, npm's Arborist resolves it again and may dedupe other packages. The same goes for a dependency of any package the root project reaches, unless that package bundles it: `npm ci` then exits 1 with npm's `Missing: … from lock file`, and `npm install` adds the entry. A dependency on a tag such as `latest`, a Git repository or a URL also counts when only a package without a `resolved` satisfies it, which is a bundled one: npm can't check where it came from, so it resolves the dependency in every install. The next point says how repeated installs avoid that. A missing optional dependency counts only from npm 11.6.2 on, because older npm accepts such a lockfile, unless the same package bundles a dependency that is missing, outside its range, or a peer in its own `node_modules`: older npm then resolves that package again too. npm-reflink reads that rule from the running npm's `build-ideal-tree.js` and uses the version number only when it can't read the file. The same goes for a peer dependency of any package the root project reaches when a required peer is missing, when the peer is outside its range or locked in that package's own `node_modules`, as a lockfile written with `--legacy-peer-deps` can leave it, or when npm-reflink can't check its range, such as `^019.0.0-rc.1`, which npm reads loosely. On npm 10 and npm 11.0 to 11.1, the same goes for a dependency or peer dependency outside its range that a nested `overrides` rule should cover: these npm versions give a package's dependencies the overrides the package had when npm loaded it from the lockfile, so a rule nested under a package that npm loads later doesn't reach them. npm-reflink follows that load order, workspaces and their links included. In a project that links a folder that isn't a workspace, npm-reflink can't follow it, so npm resolves each such dependency. A dependency of the package a rule names at the top of `overrides` is the exception when that package sits at the top of `node_modules`, such as `b` of `a` under `{ "a": { "b": "2.0.0" } }`: npm gives it the rule in any order. Arborist settles each one as plain npm does: it can install a missing peer, change other packages in the tree, print an `ERESOLVE` warning, or fail with an `ERESOLVE` error before `node_modules` changes. A missing optional peer stays absent, as with plain npm. For `npm ci` as for `npm install`, Arborist resolves the tree first, and the Fast-Path then installs the tree it resolved. In `npm install`, the first run of the binary also plans the install as if npm kept the lockfile. When that plan finds nothing to change, it says so with its fallback. If npm then resolves to exactly that lockfile, and neither `package-lock.json`, the Hidden Lockfile nor a folder that holds packages or command links changed since, the hook uses that answer and doesn't run the binary again. With `NPM_REFLINK_HARDLINKS=0` the binary always runs again, because it also checks that the tree shares no file (see "Turning hardlinks off" above). When the tree is already installed but npm would save a lockfile again, npm finishes that install. `npm ci` still empties `node_modules` and keeps `package-lock.json` as it is.
- **Tags, Git repositories and URLs that a bundled package satisfies.** The first install lets npm resolve the tree. If npm kept the lockfile, the hook saves what npm asked and a digest of each answer in `v2/npm-answers` (`hook/main/post-resolve/npm-answer.cjs`). The next install asks only those questions again, through npm's pacote and with npm's config. When every answer is the same and neither the project, the command line nor npm's config changed, the Fast-Path installs the lockfile. Otherwise npm resolves the tree, so a tag that moved, a rejected lockfile or a registry that is down gives what npm gives. `npm ci` asks before it starts the binary, unless an interrupted install left something beside `node_modules`. A dependency pinned to a Git commit isn't asked for: it needs a prepared copy of that commit in the Git Memo, and without one npm resolves. When `npm install` resolves the tree over an installed bundle, npm often plans to replace bundled packages, and then keeps the installed ones because their bundler stays. The hook compares the trees with npm's own `diff.js` (`hook/main/post-resolve/kept-bundles.cjs`), so such an install changes nothing and doesn't go to npm. Keeping them can leave a package that nothing needs any more. npm 12 doesn't fetch such a package unless `allow-remote` is `all` (`allow-git` for a Git one): the Fast-Path skips it as npm does when it is optional, and otherwise leaves the install to npm. [ADR 0016](adr/0016-remember-npms-answers-for-packages-it-cannot-check.md) has the rules.
- **Extraneous entries.** Lockfile entries marked `extraneous` get what your npm gives them. `npm install` leaves them out and saves `package-lock.json` without them, after the dependency scripts, as npm does. npm works out which packages are `dev`, `optional` or `peer` before it removes these entries, so an optional peer that resolves to one still counts, and npm-reflink does the same. When npm resolves the tree without a lockfile, it removes nothing: from 11.6.3, an optional peer that nothing needs stays, marked `extraneous`, is installed and saved in both lockfiles, and the next `npm install` removes it. The Fast-Path does the same. The lockfile text leaves out the other flags of such a package, which decide whether npm skips it on another platform or with `--omit`, so the hook sends them along. `npm ci` leaves them out on npm 11.11.1 and later and installs them on older npm. An extraneous entry whose parent folder has no entry of its own is never installed and stays in `package-lock.json`, as with npm. A bundled package stays although its entry is marked, as long as something still needs it. npm before 11.3.0 writes such entries: its Hidden Lockfile doesn't list the packages it skipped, so on the next `npm install` a package bundled in one that only a skipped package needs looks extraneous.
- **Peers only optional packages need.** npm 11.5.0 to 11.6.2 also prune every package that is both `peer` and `optional`, such as the peer of an optional dependency, whenever they recompute the flags. An `npm install` that resolves a new tree keeps such a package, and the next `npm install` removes it and its entry in `package-lock.json`. The Fast-Path does the same on these versions. The other packages keep the flags from the walk that still had the pruned ones in the tree.
- **Recomputed lockfile fields.** npm doesn't copy every field of `package-lock.json` as it is. The Fast-Path gives both lockfiles the values your npm would write, and `npm install` saves `package-lock.json` when that changes it. For a repeated install with bundled packages, it first compares the flags with the lockfile and checks that each line is written as npm writes it, and only builds the new text when something differs:
  - `dev`, `optional`, `devOptional` and `peer` come from a walk over the dependency tree. Before 11.6.3 the result depends on the order npm visits packages in, so npm-reflink visits them in the same order. For the root project, workspaces and linked folders that is the order in their `package.json`, not the sorted one in the lockfile. `npm install` always recomputes them. `npm ci` does from 11.11.1, and before that only when npm reads the root project's dependencies differently from the lockfile's root entry, such as for a `workspaces` pattern that ends in a slash.
  - npm reads bundled packages from the bundler's unpacked folder, so they get no `resolved` or `integrity`, and flags that depend only on the bundler. When an install leaves the bundler as it is, npm takes their entries from the installed tree instead: `resolved` and `integrity` as the Hidden Lockfile has them, and flags from a walk over that tree, which can differ from the walk over the new one. Skipped packages are missing from the installed tree (except on npm 11.3 to 11.6.1), so what they need does not count there, and a dependency on a skipped copy leads to the next installed copy further up. On a repeated install, npm-reflink reads that tree only if the recorded flags differ from the new ones, or if leaving out the skipped packages changes a flag; it finds that out from the lockfile while planning. If that walk gives the recorded flags and the Hidden Lockfile's entries are the text of those in `package-lock.json`, there is nothing to rewrite and it doesn't read the tree either. After npm resolved the tree, it also reads it when the current `package.json` changes a flag there: a bundled package that nothing needs anymore becomes `extraneous` in both lockfiles. npm does this for every bundler it keeps, also when the same install adds or replaces other packages. On the next install without a lockfile, Arborist leaves such packages out while it resolves the tree and puts them back before it installs. The hook puts them back too before it hands the tree to the Fast-Path. Loading a new bundler can change the flags of packages outside its bundle too, even when the tarball has none of the packages it lists. With `install-strategy=linked`, npm saves the tree from before it unpacks anything, so none of this applies.
  - A dependency that is also in `optionalDependencies` leaves `dependencies`. A `funding` string becomes `{"url": …}`, a `license` object becomes its `type`, and empty fields are dropped. npm before 11.11.0 doesn't write `libc`, also not for packages that come out of a bundle. When npm would also convert the lockfile to another `lockfile-version`, or change it in a way the Fast-Path doesn't model, npm does the install.
  - A package with a `binding.gyp` and no install script gets `hasInstallScript` when npm builds it.
  - `npm install` takes the root `name` from `package.json`, or from the folder when it has none.
- **Optional packages npm skips.** npm leaves out an optional package whose `os`, `cpu`, `libc` or `engines` rule out this machine, and some of the packages below it. Which ones depends on the npm version, so npm-reflink reads the rule from the running npm's `optional-set.js`. Before 11.6.2, a package that two skipped packages need, or that a skipped package only lists in `optionalDependencies`, is still installed. From 11.6.2, the second kind is left out, and from 11.13.0, both are. A link back to a package further up doesn't count as a use of that package: when only skipped packages need it, npm skips it too. When Arborist resolved the tree, the hook sends the packages npm skips, because npm before 11.11.0 leaves `libc` out of the lockfile. Before 11.6.2, npm decides while it unpacks: it checks the packages with bundled dependencies first, from the top of the tree down, loads what their tarballs contain, and then checks the rest. A bundled copy can take the place of a skipped package, and npm never checks the copy itself. A package beside a bundled one that needs it counts as bundled too, so npm doesn't check it either: its folder stays empty, and npm installs what it depends on elsewhere in the tree. What the lockfile lists below a package that the tarball replaces is gone by then, so it no longer ties a skipped package to the bundler. The Fast-Path reads a bundle the lockfile already lists only when such a package is tied to a skipped one. So for these versions the hook sends only the packages that don't fit this machine, and the Fast-Path follows the same order with the bundles in the Store Entries. When it needs a bundle that isn't in the Package Store yet, it fetches that package and plans again. `npm install` on these versions checks only the packages it adds or changes. So a package that is installed already and only became `optional` stays, and the Fast-Path compares it with the Hidden Lockfile as Arborist does. Before 11.3.0 and from 11.6.2, npm takes a skipped package out of its tree, and with it the target of a link in that package's folder: the target is installed, but npm doesn't count it, and the Hidden Lockfile doesn't list it. The Fast-Path does the same before 11.3.0. From 11.6.2 it counts and lists the target, one of the [small differences from npm](platforms.md#small-differences-from-npm). npm 11.3.0 to 11.6.1 lists skipped packages in the Hidden Lockfile. The next `npm install` over such a `node_modules` looks for their commands, and installs a package with a `bin` that only a skipped package without one needs. The Fast-Path leaves it out, another small difference. We checked this with a `node_modules` that npm made and a second `npm install`, once with npm and once with npm-reflink: they differ on 11.3.0, 11.5.0, 11.5.2, 11.6.0 and 11.6.1, and not on 11.2.0 and 11.6.2. Skipping a package doesn't exempt it from npm's own check: npm rejects an install when any entry that isn't marked `optional` doesn't fit this machine, also inside a skipped package's folder, in the root project or a workspace, also in the folder of a `file:` link `--omit` leaves out, and on npm 10 also among all packages `--omit` leaves out. The Fast-Path hands those installs to npm. That check comes before npm unpacks anything, so it never sees a bundled package that `package-lock.json` doesn't list yet. npm installs such a package whatever it asks for, and so does the Fast-Path. Before 11.6.2, npm creates the parent folder of a package before it skips it, so a scope folder or a whole `node_modules` can stay empty. Before 11.6.1, the same goes for packages `--omit` leaves out. The Fast-Path creates those folders too.
- **Bundles of packages npm skips.** Before 11.6.2, npm unpacks a package with bundled dependencies or an `npm-shrinkwrap.json` before it decides to skip it. By then the contents are in its tree, so `npm install` writes them to `package-lock.json`, also a bundled package that nothing needs, and they can change the flags of other packages. The Fast-Path reads the contents from the Store Entry. When Arborist resolved the tree, the hook loads them into that tree before Arborist saves the lockfile. When `package-lock.json` is in sync but lacks a skipped package's contents, npm's Arborist resolves the tree once and adds them. That happens after npm 11.6.2 or later saved the lockfile, because those versions leave out a skipped package's bundled packages that nothing needs. Once the bundles are loaded, npm removes a package elsewhere in the tree when a skipped bundler brings its own copy and nothing else needs the outer one, along with the dependencies that only the removed package needs. The Fast-Path leaves those out too, and `npm install` resolves once to take them out of `package-lock.json`. `npm ci` writes no lockfile, so it resolves nothing for this. A package that is skipped because it doesn't fit this machine itself is never unpacked, and adds nothing.
- **Packages `--omit` leaves out.** npm omits a package whose lockfile flags match `--omit`, and everything in its folder, even a nested package without the flag. Packages elsewhere in the tree stay, also when only the omitted one needs them. npm 11.6.1 is different when it fills an empty `node_modules`: it installs the nested packages, except bundled ones, but leaves them out of the Hidden Lockfile and the package count. The Fast-Path reads which way your npm does it from its `diff.js`.
- **The old tree.** The folders an install replaces or removes (a whole `node_modules`, or the packages and `.store` entries an in-place update changes) move together into one entry under `<store>/v2/trash/` when they hold 16 or more entries between them, and a detached process deletes it after npm exits. Every file or folder at the top of each one counts as an entry, except that an `@scope` folder, and a `node_modules` folder directly inside it, count the entries they contain instead. Below 16, they are deleted before npm exits. Set `NPM_REFLINK_SYNC_DELETE=1` to always delete them before npm exits.
- **Scripts.** Lifecycle scripts run through npm's own lifecycle code. The Script Policy of your npm version decides which dependency scripts run. As in npm's Arborist, dependency scripts run one phase at a time (`preinstall`, then `.bin` links, `install` and `postinstall`, then the same for workspaces and linked folders, with `prepare` before their `.bin` links). The new tree already has its `.bin` links when the scripts start, so the `.bin` step adds the links whose file a script created, and makes a command's file executable again when a script replaced it. As npm does, it leaves the file alone when the link is older than the install. The scripts of one phase run at once, up to npm's limit: one less than the CPU count, or one with `--foreground-scripts`. A failed optional script removes its package, and its later scripts don't start. A failed required script lets the running scripts finish and starts no new one, then rolls the new tree back. Builds restored from the Build Cache take no slot.
- **The root project's `dependencies` scripts.** npm runs `predependencies`, `dependencies` and `postdependencies` of the root project after it saved both lockfiles, before the root's own `install` scripts, and only when the install changed the tree. The Fast-Path runs them at the same point through npm's lifecycle code. If one fails, the install exits with that script's error and keeps the new tree. Some npm versions also count packages they don't install as a change, so these scripts run on every repeated install there, and the Fast-Path does the same:
  - packages `--omit` leaves out, before 11.6.1
  - packages skipped on this machine, before 11.3.0
  - workspaces the root project doesn't list as a dependency, with `install-strategy=linked`
- **Output.** On a terminal, npm-reflink prints its own install summary in place of npm's. Piped output gets npm's usual summary line. Unless `fund` is off, both end with npm's count of packages looking for funding. The Fast-Path counts them from `package-lock.json` the way npm's `libnpmfund` does: it follows only the first copy it reaches of each package version, in npm's dependency order. The Fast-Path sends no audit request and prints no audit result ([ADR 0013](adr/0013-no-audit-on-the-fast-path-unless-asked.md)).
- **Progress.** Where npm shows its spinner (a terminal, not CI, `progress` on, `loglevel` not `silent`), npm-reflink shows what the install is doing instead. Each finished step gets a line, and the running step gets a live line, with a bar when its total is known. Nothing appears in the first 200 ms, and the display is cleared before the summary prints, so your scrollback keeps only the summary. When npm installs, the display follows npm's steps: resolving, adding packages, running scripts.
- **A killed install.** An install that dies without a chance to clean up, as after `kill -9` or a power cut, can leave a staging tree, an old tree or a lock file behind. A tree that mixes old and new packages never has a Hidden Lockfile that npm trusts. The next `npm install` or `npm ci` removes what the dead process left before it installs, and `npm install` first moves your own dot entries, such as `node_modules/.cache`, back into `node_modules`. If you have a new `.cache` there by then, `npm install` keeps the old one in a `node_modules.npm-reflink-kept-*` folder in the project until the next `npm ci`. Runs that don't write `node_modules`, such as `--dry-run`, clean nothing up, and neither does a run with an option or config value the Fast-Path doesn't handle. Recovery never follows a symlink out of the project. To find leftovers, each install lists the project folder once. If `node_modules` changed after its Hidden Lockfile, as when a tool creates `.cache`, it also lists `node_modules`, and if there is no Hidden Lockfile it lists the nested `node_modules` folders too. It reads npm's config and the workspaces only when it finds a leftover. It renames each leftover before deleting it, and an install checks before it publishes that its staging tree is still the one it created, so a live tree that looks dead, as from another container, makes that install fall back to npm instead of publishing half a tree.
- **A full disk.** An install that runs out of space before it finishes puts the old tree back, and npm then installs and reports the error.
- **Ctrl-C.** An interrupt during downloads leaves `node_modules` unchanged. An interrupt during dependency scripts rolls the new tree back, as npm does.

### Fast-Path Prefetch

When some packages are in neither the Package Store nor npm's cache, the Fast-Path still runs. This happens on the first install on a machine, or after a lockfile change adds a few packages.

1. The binary tells the hook which packages are missing.
2. The hook fetches only those tarballs with npm's own pacote and npm's config, so registry, proxy, and auth settings apply. pacote checks each integrity and writes the tarball to npm's cache.
3. The worker adds each tarball to the Package Store as it arrives. Tarballs over 1 MiB are unpacked while they download.
4. While the downloads run, the binary builds a private staging tree beside `node_modules`: it creates the tree's symlinks, and clones or links each package into it as the package reaches the Package Store. The downloads start without waiting for this step. A project whose workspaces have install scripts skips this step, unless scripts are off.
5. After the last download, the binary checks the install again and runs the Fast-Path Install. It keeps each staged package and symlink that matches what it would place at that path, with the same file modes, and materializes the rest. Nothing reaches `node_modules` before the final swap.

If a fetch fails, the binary removes the staging tree before npm starts, the install goes to npm's normal path, and npm reports the error. If the binary runs past its time limit or crashes before it swaps anything into place, the hook removes the staging trees the binary announced, and only those, before npm starts. Once the swap starts, the hook doesn't stop the binary until it is done. Set `NPM_REFLINK_PREFETCH=0` to send any install with missing packages to npm instead.

### Lockfile entries without a SHA-512

Old lockfiles can leave out `integrity` or `resolved`, or record only a `sha1-` integrity. The Fast-Path looks up the SHA-512 for those entries on this machine. It never requests a packument to find one.

- It reads the integrity memo, `<store>/v2/integrity`, and npm's cached packument or tarball for the entry.
- When npm installs such an entry on its normal path, the Extract Hook records its SHA-512 in the memo. The next install can then take the Fast-Path.
- If no local source has the SHA-512 and the entry has `resolved`, the Fast-Path Prefetch downloads that tarball, the same request `npm ci` makes for it. pacote writes the tarball to npm's cache. The Fast-Path then checks it against the lockfile's `sha1-` integrity, if there is one, reads the SHA-512 from there, and records it in the memo. This happens on `npm ci`, and on `npm install` when `node_modules` is empty, in projects without Git dependencies.
- In every other case, the install falls back to npm. That covers entries without `resolved`, `NPM_REFLINK_PREFETCH=0`, and `npm install` over an existing tree.

npm-reflink uses a cached packument at any age, where npm would ask the registry again once it is stale. The result differs only on a private registry that lets you publish a version again with new contents.

### Registry checks and timing

With `--prefer-online`, npm still revalidates packuments when it resolves dependencies. Neither the Fast-Path nor the Extract Hook revalidates a tarball it can reuse locally. The lockfile integrity pins the contents. If the registry would return an error for that tarball, for example because you lost access or the package was removed, npm-reflink can install it where plain npm would fail.

With `--timing`, npm writes its usual `*-timing.json` file in the logs directory and prints timing lines to stderr. The timer names and durations reflect the steps npm runs during a Fast-Path Install. Phases npm-reflink replaces, such as `reify:unpack`, have no npm timer.

## Extract Hook

When npm runs its normal install, the hook replaces npm's `pacote.extract` for that process.

- If the package is in the Package Store, npm-reflink materializes it from there.
- If not, npm extracts it as usual, and npm-reflink adds it to the store afterwards (Ingestion).
- The hook talks to one `npm-reflink worker` process over stdio for the whole install ([ADR 0003](adr/0003-single-binary-stdio-worker-bridge.md)).

### Resolution Prefetch

When npm has to resolve the dependency graph, Arborist fetches packuments a few at a time. This happens with no lockfile, with `npm install <pkg>`, with `npm update`, or when `package.json` changed.

- While Arborist resolves, the hook walks the same graph and requests every packument at once, through npm's own pacote with npm's options.
- For eligible packument misses, the worker decompresses, hashes, caches, and indexes each packument off Node's main thread into the Packument Index so npm picks versions without parsing the full document on its main thread.
- It downloads the tarballs it expects npm to install into the Package Store. It skips packages that `omit` or the platform rules exclude.
- It skips tarballs the Hidden Lockfile records as installed: by location, and in a linked tree also by integrity under `node_modules/.store/`, where npm 11 keys it (npm 10 keys a linked tree's Hidden Lockfile by hoisted location). It checks the Package Store with one `lstat` per Store Entry before it asks the worker, so a stored tarball costs no worker round trip. It makes no checks when the store has no entries yet, and stops checking after 64 misses in a row, so a cold install pays almost nothing for them.
- With a lockfile, it starts downloading the locked tarballs right away.
- A wrong guess costs one request. Arborist still resolves on its own and writes the same `package-lock.json`.

Resolution Prefetch is off with `--offline`, `NPM_REFLINK_RESOLVE_PREFETCH=0`, or `NPM_REFLINK_PREFETCH=0`.

npm also repeats work while it resolves: it checks every version range for a Git URL, parses each range again for every published version it compares, and picks a version for the same dependency more than once. The hook wraps npm's own `hosted-git-info`, `semver` and `npm-pick-manifest` so each repeat costs a lookup. The wrappers return the same results and errors as npm's functions.

## Built dependencies

Dependencies with `preinstall`, `install`, or `postinstall` scripts often redo the same work on every install, such as a node-gyp build. npm-reflink keeps what those scripts produce, on both the Fast-Path and npm's normal path.

- After the scripts succeed, the worker saves each built package folder as a Built Store Entry. It does that while npm finishes. npm waits for the copy before it runs the project's own scripts, and for the published entry before it exits.
- A later install with the same key restores that entry and skips the package's scripts.
- The key covers the package's integrity, its resolved dependency graph, the npm and Node versions, the platform, `NODE_ENV`, and npm's resolved config. The project's location is not in the key, so worktrees share builds. When two packages have a command of the same name, npm links one of them and makes only that one's file executable, so the key also names the commands of the package and its direct dependencies that npm doesn't link. A saved build whose linked command isn't executable is a miss.
- A key names dependencies by integrity, so it can't tell that someone edited one in `node_modules`. `npm install` keeps such a package. Before the worker restores or saves a build, it compares every package in its dependency graph that npm kept with its Store Entry, contents included. A file with the same size and modification time as in the Store Entry counts as unedited without being read, so an edit that keeps the size and puts the old time back goes unnoticed ([ADR 0015](adr/0015-trust-size-and-mtime-of-kept-files.md)). On APFS, one `getattrlistbulk` call lists many files with their size, time and mode, so a package that is unchanged by these needs no `lstat` per file. Every other package, and every other filesystem, is compared one file at a time. If one differs or has no Store Entry, the script runs and the build isn't saved. If a kept package has install scripts itself, its folder can't be compared with a tarball, so the packages that depend on it are always built. Packages the install has just unpacked aren't compared before a restore, so `npm ci` pays nothing.
- Builds saved by v0.7.0 or earlier are ignored, because those releases didn't compare dependencies and may have saved a build made from an edited one. After the upgrade, each package's install scripts run once more, and the new build is used from then on.
- Some scripts replace a file with a hardlink to a file of a dependency, as esbuild does with its binary. The entry records that link instead of a copy, and a restore links the two files again. On npm's normal path, npm makes a dependency's bin executable only after the restore, so when a package ships that bin without the execute bit, a script that links to it runs on every install.
- The root project's scripts, workspace scripts, and scripts the Script Policy blocks always run as usual.

A restored build skips anything the script did outside its own package folder. For example, Cypress and Puppeteer download a browser into `~/.cache` from `postinstall`.

A build whose script changed the files of a direct dependency, or whether one is executable, isn't saved, so its script runs every time. `bun` is one: its script moves the binary out of its platform package. When projects share files with the store through hardlinks, a script's `chmod` changes the store's file too. Then the build is saved, and later projects get the execute bit with the shared file.

If you delete such a browser cache, run the package's own install command, such as `npx cypress install`, or set `NPM_REFLINK_BUILD_CACHE=0`.

## Git dependencies

For a Git dependency, npm clones or downloads the repository, runs `npm install` and `prepare` in it, and packs the result, on every install. npm-reflink keeps that packed result.

- The first install prepares the dependency through npm's own pacote. The worker stores the result and records it in the Git Memo, `<store>/v2/git`.
- A later install with the same key materializes the stored result. No `git` process runs, and no `prepare` runs. The record also keeps npm's `gitignore-fallback` warning, which npm 11 and later print when they pack a dependency that has a `.gitignore` and no `.npmignore`, so the install prints it as npm does.
- The key covers the commit, whether npm used the host's tarball or a clone, the npm and Node versions, the platform, `NODE_ENV`, `ignore-scripts`, and the config the inner `npm install` resolves.
- For GitHub, GitLab, and Bitbucket, a hit still makes one tarball request, to learn which source npm would use.
- When npm resolves the tree first, as without a lockfile, npm fetches the dependency itself while it resolves. The Fast-Path then installs the tree if the Git Memo has a record for every Git dependency it has to place. The hook builds the keys from npm's loaded config, as the Extract Hook does for the installs npm finishes. Without a record, npm prepares the dependency and the worker records it, so the next install takes the Fast-Path. If a script would run anyway, npm gets the install before the tarball request.

Set `NPM_REFLINK_GIT_CACHE=0` to let npm prepare every Git dependency on every install. [ADR 0005](adr/0005-prepare-git-dependencies-before-npm-loads.md) explains how the Fast-Path prepares Git dependencies before npm loads.

## Package Store

The Package Store lives in `~/.npm-reflink`, or in `$NPM_REFLINK_DIR`.

| Path | Holds |
| --- | --- |
| `v2/packages` | Read-only Store Entries, keyed by SHA-512 integrity. Used where Materialization may hardlink. |
| `v2/writable-packages` | Store Entries with npm's file modes. Used on macOS APFS, where Materialization clones whole directories ([ADR 0004](adr/0004-writable-store-entries-on-cow-stores.md)). |
| `v2/entries`, `v2/writable-entries` | Store Entries from builds up to v0.3.0, which marked every declared bin executable. An install adopts an entry only when its modes match the tarball's, and `gc` removes the rest ([ADR 0007](adr/0007-store-entries-keep-tarball-bin-modes.md)). |
| `v2/records` | One Entry Record per Store Entry, under the same folder names as the entry. |
| `v2/new-records` | Entry Records of new Store Entries, one after another in a single file, until the next Entry Check or `gc` files them in `v2/records`. |
| `v2/sync` | Which Store Entries have reached the disk: a mark while there are new ones that may not have, and the list of those that have ([below](#store-entries-after-a-power-loss)). |
| `v2/repairs` | The damaged Store Entries set aside so far, one JSON object per line. |
| `v2/repair-notices` | Repairs no install has reported yet. |
| `v2/integrity` | The integrity memo. |
| `v2/git` | The Git Memo. |
| `v2/npm-answers` | What npm asked and was told about tags, Git repositories and URLs that a bundled package satisfies, one file per project folder, and one ending in `-ci` for `npm ci` ([ADR 0016](adr/0016-remember-npms-answers-for-packages-it-cannot-check.md)). |
| `v2/install-scripts` | Whether each Store Entry's `package.json` has a `preinstall`, `install` or `postinstall` script, one line per entry: its SHA-512 in hex, then `Y` or `N`. A linked Fast-Path Install writes the Hidden Lockfile's `hasInstallScript` from it, reads `package.json` only for entries it doesn't list yet and appends their answers. It skips the record and reads every `package.json` when the record holds more than 64 lines per package the install needs. A line that isn't whole counts as missing. `gc` drops the lines of removed entries ([ADR 0011](adr/0011-record-install-scripts-per-store-entry.md)). |
| `v2/trash` | Replaced and removed folders waiting for deletion. |

- A Store Entry never changes after Ingestion.
- On a store miss, npm-reflink first unpacks the tarball from npm's cache, `_cacache`. npm-reflink never goes to the network itself ([ADR 0002](adr/0002-delegate-network-fetches-to-npm.md)).
- `npm-reflink gc` deletes entries, Packument Indexes and saved npm answers that no install used recently.
- `npm-reflink verify` checks every Store Entry on demand against its Entry Record and npm's cache, and `npm-reflink verify --repair` removes or rebuilds damaged entries.

### Checking Store Entries

npm checks a tarball's hash each time it reads its cache. npm-reflink does the same job for unpacked packages with an Entry Record: Ingestion writes down each path of the entry with its type, size, mode and mtime ([ADR 0012](adr/0012-check-store-entries-against-a-record.md)). It appends the record to one file, and the check files it later, because a file per package written during the install would slow later installs down.

- **When.** Once npm has exited and no install has used the store for 5 seconds, on every path. Checking first slowed warm installs down, on APFS by seconds, and checking right after npm slowed the next install down. One detached, low-priority process per store checks the entries that installs used, and stops while another install runs. Nothing that waits for npm waits for it. Installs list what they used in `v2/pending-checks/`, so a check that was cut off is finished after a later install.
- **How.** The check lists the entry and compares `stat` results. Only where the mtime or mode of a file differs from the record does it compare contents, with the tarball in npm's cache. If they still match, as after a cache restore, it updates the record. Entries that don't come from a tarball in npm's cache, such as Built Store Entries, have content hashes in their record instead. The first check of a build adds them.
- **Damage.** A damaged entry is set aside and built again from npm's cache. If npm's cache lacks the tarball, the next install downloads it. A Built Store Entry or a prepared Git dependency counts as missing, so its scripts or `prepare` run again. Every saved build is dropped too, because it could have been made from the damaged files. The next install prints a warning that names the package and the project that used it.
- **Permissions.** A changed mode alone isn't damage, because a package's script can change it through a hardlink. The check puts the mode back without a warning, also in the projects that share the file. The exception is an added execute bit. It stays in the store and is written to the record, because a program that a script or tool made executable has to keep running.
- **Entries without a record**, left by an older release or because the disk was full, still take the Fast-Path. The check after the first install that uses one unpacks its tarball from npm's cache, compares the two, and replaces the entry if they differ. Without the tarball, it records the entry as it is.

**`npm-reflink verify`** makes the same comparison for the whole store and reads every file ([ADR 0012](adr/0012-check-store-entries-against-a-record.md#npm-reflink-verify)). `npm-reflink doctor` points to it.

What this leaves uncovered:

- **The first install that uses a damaged entry still gets the damage.** Plain npm would have recovered. So can every install that follows before the check has run, for example the later ones in a script that installs in several folders. The installs after the check get a sound copy.
- On a CI runner or in a container that ends with the install, or within 5 seconds of it, the check doesn't run. If the store is kept, a later install's check makes up for it. The store stays usable. With a store restored from a CI cache, the check costs one `stat` per file as long as the archive keeps mtimes, to the second is enough. If it resets them, as `cp -r` and `zip -X` do, each run unpacks every package it used once more, in the background, and builds that no check has seen yet are dropped, so their scripts run again.
- A store npm-reflink can't write to, such as a read-only one. Nothing in it is repaired or reported.
- An edit that keeps a file's size and puts its mtime back goes unnoticed. `npm-reflink verify` finds it.
- A store copied without its mtimes, for example with `cp -r`, can't be verified if npm's cache is gone. Its packages then count as damaged and are downloaded again.
- Damage from before this release, in an entry whose tarball npm's cache no longer has.

### Store Entries after a power loss

A new file sits in memory for a while before the system writes it to the disk. If the machine loses power or crashes first, the file can come back empty or full of zeros, with the right name and size. npm doesn't wait for the disk either, but it checks each tarball's hash, so its next install recovers. npm-reflink would keep using the broken Store Entry ([ADR 0014](adr/0014-distrust-unsynced-entries-after-a-reboot.md)).

- **An install doesn't wait for the disk.** Before the first new entry, it creates one small file in `v2/sync`, a mark named after the current boot. Installs that add nothing create nothing.
- **The Entry Check's process syncs the store** once no install has used it for 60 seconds. By then the system has written most of it out by itself, so the sync has little left to do. It then lists the entries that are safe in `v2/sync/confirmed` and removes the mark. The process therefore lives for at least 60 seconds after an install that adds packages, and for about 5 seconds after any other. Nothing waits for it: npm, a script that reads npm's output, and the next CI step or `RUN` line go on at once. If it's ended early, the mark stays.
- **After a reboot**, a mark from the earlier boot means that some entries were never synced. An install uses an entry only if it is on the list. It replaces any other entry it needs from npm's cache, or fetches it. An entry whose record has content hashes, such as a Built Store Entry that was checked once, is compared with them first and kept if they match. A build that wasn't checked yet has none, so its scripts run again. That one install is slower, about as slow as a first install with a full npm cache. Entries it doesn't need stay as they are, and the next Entry Check compares them with npm's cache.
- **A store from a CI cache or a copy** can hold a mark too. The mark contains its own inode number and creation time, so npm-reflink sees that it's a copy and ignores it.

What this leaves uncovered:

- Entries that npm-reflink 0.6.0 or older adds, which leave no mark.
- A store that another tool copied or unpacked just before the power loss.
- A disk that loses data it had reported as written.
- `node_modules` itself. As with npm, what an install wrote right before a power loss can be damaged. Run `npm ci` again.
- Stores for which npm-reflink can't tell a reboot of this machine: on network and shared drives, on every filesystem except ext4, XFS, Btrfs, tmpfs and APFS, and in a container's own filesystem. A Docker volume is protected, as long as its filesystem is one of these. Installs use every entry there.
- Stores that something with another boot id has used: a machine through a network or shared drive, a systemd-nspawn or LXC container, or a system without `/proc`. Such a store has the file `v2/sync/maybe-shared` and stays unprotected until you delete the file.
- Linux without `/proc`. npm-reflink can't tell one boot from the next there, so it uses every entry.

## Materialization

```mermaid
flowchart LR
    registry["npm registry"] -->|"npm's pacote"| cache["npm cache (_cacache)"]
    cache -->|"Ingestion"| store["Package Store (~/.npm-reflink)"]
    store -->|"clone or hardlink"| a["project/node_modules"]
    store -->|"clone or hardlink"| b["worktree-1/node_modules"]
    store -->|"clone or hardlink"| c["worktree-2/node_modules"]
```

npm-reflink uses the fastest method the filesystem supports:

- **macOS APFS:** a `clonefile` of each package directory.
- **Linux:** hardlinks to the read-only Store Entry for most packages. Packages that need private, writable files get a `FICLONE` clone on Btrfs and XFS, or a real copy on ext4.
- **Store and project on different filesystems:** a real copy.

[Platforms and limitations](platforms.md#materialization-by-filesystem) has the full table.

## Where the code lives

Each module is named after the [GLOSSARY.md](../GLOSSARY.md) concept it implements. Code under `crates/` has no comments ([ADR 0010](adr/0010-no-comments-in-crates.md)), so this map and the ADRs record what spans files.

### Crates

| Directory | What it holds |
| --- | --- |
| `crates/npm-reflink-cli/src/` | The `npm-reflink` binary. `cli.rs` defines the commands. `fast_path/` runs a Fast-Path Install for the hook. `worker/` is the stdio worker of the Extract Hook; [the worker protocol](worker-protocol.md) defines its requests. `admin/` holds `enable`, `disable`, `status`, `verify`, `gc`, `doctor` and the shell profile. `admin/scratch/` copies a project and installs the copy for `doctor --benchmark` and `doctor --parity`, and `admin/parity/` compares the two installs. `hook/` renders the hook files and writes them. `progress.rs` draws the progress display during `fast-path`. |
| `crates/npm-reflink-cli/hook/` | The hook's JavaScript, bundled by `crates/npm-reflink-cli/build.rs`. See [The hook bundle](#the-hook-bundle). |
| `crates/npm-reflink-core/src/` | Planning and the Package Store, with no CLI and no Node. See the table below. |
| `crates/npm-reflink-fs/src/` | Materialization. `materializer/` clones, hardlinks or copies a Store Entry. `probe.rs` picks the backend for a filesystem. `swap/` stages a tree, swaps it into `node_modules` under the project lock, and clears what an interrupted install left (`recover.rs`). `sys/` holds the platform syscalls. |
| `crates/npm-reflink-lint/` | `cargo repo-lint`, which enforces file size, the comment ban and module layout ([rules](agents/rust.md#module-layout-and-the-repo-linter)). |
| `crates/npm-reflink-testing/` | The temp folder every crate's tests use ([why](agents/testing.md#leave-nothing-behind)). |

| `npm-reflink-core` module | What it does |
| --- | --- |
| `eligibility/` | Decides whether an install can take the Fast-Path Install, gives the reasons when it can't, and builds the plan. It reads npm config and CLI flags, checks lockfile and manifest sync, engines, links, Git and registry entries. |
| `fast_path/` | Runs the Fast-Path Install: Store Entries for each planned node, staging, scripts, updates in place, publication and rollback. `prefetch_session/` stages packages while the Fast-Path Prefetch downloads. |
| `lockfile/`, `hidden_lockfile/`, `extraneous/`, `reconcile/` | Reads and writes `package-lock.json` and the Hidden Lockfile, handles `extraneous` entries, and compares an existing tree with the plan. |
| `overrides/`, `linked/`, `ideal_tree/`, `bundle_synthesis/` | npm's tree rules: `overrides`, the store keys of `install-strategy=linked`, dependency flags and bundled dependencies. |
| `store/`, `store_lock.rs`, `maintenance/` | The Package Store layout, Ingestion, Store Entry lookup, Entry Records (`store/record/`), which entries reached the disk (`store/sync/`), repairs, trash, the Store Lock and `gc`. `store/sys/` holds the ownership, ACL, boot id, sync and bulk listing syscalls. |
| `fault/` | Fault points for tests, compiled out of release builds ([Fault points](worker-protocol.md#fault-points)). |
| `cacache/`, `extract/` | The Cacache Bridge and tarball extraction. |
| `bin_links/` | `.bin` links. |
| `integrity_lookup/` | The Integrity Memo. |
| `packument_index/` | The Packument Index. |
| `git_cache/` | The Git Memo. |
| `build_cache/` | Built Store Entries. `unchanged.rs` compares kept packages with their Store Entries, and `bulk.rs` is its shortcut on APFS. |
| `policy/` | The Script Policy. |
| `npm_support/` | The npm versions npm-reflink supports: the majors and the minimum version. The binary, the hook and `doctor` read them from here, and a test checks that the user docs name the same ones. |
| `npm_semver/`, `nopt/` | Ports of npm's `semver` and `nopt`. `scripts/gen-nopt-tables.cjs` generates `nopt/tables/`. Regenerate it, never edit it by hand. |

### The hook bundle

`hook/loader.cjs` is the loader that `npm-reflink enable` installs as `~/.npm-reflink/hook.cjs`. The hook itself, `hook-main-<digest>.cjs`, is built from the fragments under `hook/main/`:

- `build.rs` writes the version header and `'use strict';`, then concatenates the fragments in the order `hook/main.order` lists them, into `$OUT_DIR/hook.bundle.cjs`. It writes non-ASCII characters as `\uXXXX`, because one character outside Latin-1 makes V8 keep the whole script with two bytes per character, which takes longer to read and compile. So such characters may stand in strings, but not in `String.raw` or on a line with `//`, where the build fails. `src/hook/` embeds the bundle and fills in its placeholders.
- The bundle is one script with one top-level scope, as if the hook were one file. Fragments hold only top-level declarations and never `require` each other. A function in one fragment calls a function in another by name.
- Top-level `function` declarations are hoisted, so calls between fragments at run time work in any order. Top-level `const` and `let` bindings stay in the temporal dead zone until their fragment runs, so an expression evaluated at load may use only bindings from fragments earlier in `main.order`. Moving a fragment in the manifest changes the load order.
- Module state, such as `fastPathFailed`, `packumentIndexState` and `npmStderrColor`, is one top-level binding that every fragment shares. Never declare a top-level name another fragment declares, and never shadow module state in a function. `build.rs` rejects duplicate top-level functions.
- `prelude.cjs` comes first. It holds the version, binary, binary size, supported npm major and minimum npm version placeholders, and `const RECORDED_BIN` stays on one line, because `scripts/release/verify-package.sh` matches it.
- `entry/main.cjs`, the `npmReflinkHook` IIFE that runs the hook, comes last, followed only by `exports.cjs`, the test-only `module.exports`.
- To add a fragment, create the file and add its path to `main.order`. `cargo build` and `cargo repo-lint` fail on a fragment the manifest doesn't list.

| `hook/main/` directory | What it does |
| --- | --- |
| `cli/` | Parses the npm command and decides which commands the hook acts on. |
| `ui/` | Warnings, the progress display, the patch to npm's spinner ([ADR 0009](adr/0009-one-progress-display-drawn-by-whoever-runs.md)) and the install summary. |
| `config/` | Reads npm's config and the toolchain inputs that keys and child processes need. |
| `worker/` | The client for `npm-reflink worker`. |
| `git-memo/` | Git Memo keys, and the request that finds out where npm would get a Git dependency. The Fast-Path sessions and the Extract Hook share it. |
| `fast-path-install/` | Root lifecycle scripts, the phases and concurrency of dependency scripts, the bin phase and rollback around a Fast-Path Install. |
| `fast-path-prefetch/` | Downloads missing tarballs and prepares Git dependencies through npm's pacote ([ADR 0005](adr/0005-prepare-git-dependencies-before-npm-loads.md)). |
| `store-trees/` | Moves `node_modules` trees aside and puts them back. |
| `build-cache/` | Built Store Entry keys and the build plan of the Extract Hook. |
| `npm-patches/` | Exact-text patches to npm's source ([ADR 0008](adr/0008-patch-npm-source-only-on-an-exact-text-match.md)) and the reader that strips comments from npm's files. |
| `post-resolve/` | Hands the tree Arborist resolved to the Fast-Path, and saves and repeats npm's questions about packages it can't check ([ADR 0016](adr/0016-remember-npms-answers-for-packages-it-cannot-check.md)). |
| `hidden-lockfile/` | Checks and reads the Hidden Lockfile. |
| `extract-hook/` | The Extract Hook: the `pacote.extract` replacement and the wrappers around Arborist's reify, rebuild and `buildIdealTree`, npm's run-script and bin links. |
| `resolution-prefetch/` | Resolution Prefetch, and the wrappers around `hosted-git-info`, `semver` and `npm-pick-manifest`. |
| `packument-index/` | The hook's side of the Packument Index: BLAKE3, checks, indexed packuments, cold ingest and the registry fetch wrapper. |
| `entry/` | The hook's entry point: guards, dispatch, the Fast-Path session and the finish. |

A directory groups one concept, and `main.order` keeps the load order. A concept whose code sits in two places in that order, such as `resolution-prefetch/` and `packument-index/`, has fragments listed in two places.

### The progress display in two places

`crates/npm-reflink-cli/src/progress.rs` draws the progress display while `fast-path` runs, and `createInstallProgress` in `hook/main/ui/` draws it in the hook ([ADR 0009](adr/0009-one-progress-display-drawn-by-whoever-runs.md)). The user sees one display, so both draw it the same way:

- nothing for the first 200 ms
- the spinner frames `⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`, every 80 ms
- a 24-cell bar, `━` for done, `╸` for a half cell and `─` for the rest
- step labels padded to 17 characters when a bar follows
- step times as `40ms`, `4.1s`, `12s` or `2m 5s`, from `stepDuration` in the hook
- the colors of `UI_SGR`
- each line cut to fit the terminal's width, so it never wraps

A change to one side is a change to the other. Tests pin the shared format on both sides.
