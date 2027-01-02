# How npm versions affect an install

Use this reference when debugging a difference between npm and the [Fast-Path Install](how-it-works.md#fast-path-install). Arborist is npm's dependency resolver. The Hidden Lockfile is `node_modules/.package-lock.json`.

- [Updating an existing tree](#updating-an-existing-tree)
- [When Arborist resolves again](#when-arborist-resolves-again)
- [Links to local folders](#links-to-local-folders)
- [Projects that depend on themselves](#projects-that-depend-on-themselves)
- [Bundled packages](#bundled-packages)
- [Packages with their own shrinkwrap](#packages-with-their-own-shrinkwrap)
- [Lockfile fields](#lockfile-fields)
- [Optional packages](#optional-packages)
- [Scripts](#scripts)
- [Recovery](#recovery)

## Updating an existing tree

Suppose `git pull` changes one dependency. If the Hidden Lockfile still describes the installed tree, `npm install` replaces that package in place. It keeps unchanged packages, including build output, and reports additions, removals and replacements.

Adding or replacing a file in a workspace can make the directory newer than the Hidden Lockfile. For hoisted installs, npm-reflink then rereads the installed manifests. Names and versions must match the Hidden Lockfile, and `package-lock.json` must describe the same packages.

npm ignores a Hidden Lockfile that is missing, older than a package folder, or from before `lockfileVersion` 3, and reads the installed packages from disk instead. When a hoisted tree has one and npm has to resolve it, the hook loads the installed tree with npm's own `loadActual()` and the Fast-Path updates that. npm uses the same loaded tree if the Fast-Path declines. Before each plan, under the project lock, the Fast-Path compares the package folders with that tree. It notices a package that was added, removed or replaced after npm read the tree, and any other change that makes a package folder newer, and then npm does the update. Like the comparison with the Hidden Lockfile, it doesn't notice a file that was rewritten in place. npm also does the update, without a second plan, when:

- the tree has links, workspaces, bundles, packages with their own shrinkwrap, or extraneous packages that the lockfile doesn't have in that folder;
- an added or replaced package has install scripts and scripts are on.

If `package-lock.json` is up to date, npm reads the same tree from disk, and the Fast-Path updates it too. The first run of the binary leaves the install to npm when its plan already shows one of the cases above. Otherwise the hook starts `loadActual()` and the second run plans the update. When the loaded tree shows one of them, npm continues with that tree and there is no second run. npm also does the update if it keeps a package inside the folder of one it replaces.

A `node_modules` without packages and without a Hidden Lockfile is what [a failed script](#scripts) leaves: links, `.bin` and files that scripts made. npm does the install if scripts will run and the folder holds either of these:

- with a hoisted tree, files or folders without a dot in front, other than links;
- with `install-strategy=linked`, links or commands that the new tree doesn't have.

If a script fails, npm puts the files back, and leaves the old links as the scripts left them. The Fast-Path can't do either, because it has replaced the folder by then. In all other cases it builds a new tree beside the folder, as for an empty folder, and matches what npm does with the rest:

- A link that is right and has its commands isn't counted. One that lacks a command, or points elsewhere, counts as changed.
- With a hoisted tree, anything else without a dot in front is removed and counted. With `install-strategy=linked`, files and folders stay, and old links go uncounted.
- `.bin` links of packages that are gone stay with a hoisted tree.
- npm makes a command executable only when it makes its link. A `.bin` link that is already there keeps the file's mode from the tarball.

npm handles the update itself in these cases:

- Workspace lifecycle scripts, root `dependencies` scripts, or a root `preinstall` script on npm 12 are enabled, or a new or replaced package has install scripts.
- A workspace link or bundled dependency changes.
- The npm version can't support an in-place linked update, as on npm 10.
- npm 10 will run a linked folder's `prepare`, even with `--ignore-scripts`.

### Making files private

With `NPM_REFLINK_HARDLINKS=0`, the binary detects sharing and hands control to the hook. The hook warns once and asks the worker to inspect `node_modules` in the root, workspaces and linked folders, including `.store`. Installation resumes through npm or the Fast-Path after resolution. A clean `npm ci` replaces the tree and skips this check.

The worker counts names for each file within those directories. A higher link count means another name exists outside them. The worker copies the installed file so local edits and timestamps survive. An [extended attribute](adr/0017-record-that-a-tree-shares-no-files.md) lets future installs skip the scan.

Before root, workspace or linked `file:` folder scripts, including during `npm rebuild`, the same operation runs silently. The worker replaces each file atomically and restores the package directory's timestamp. Unreadable files don't stop other copies. A full disk does. Scripts still run, the background check inspects the entries and the next install retries unfinished copies. For a `file:` folder, the hook waits until npm starts the first such script and copies the folder's own `node_modules` too, under its own lock and record, while packages extracted in that install get private files from the start (`runsLinkScripts` in `hook/main/extract-hook/own-files.cjs`).

On npm 10, linked folders can run `prepare` even with `--ignore-scripts`. The Fast-Path runs that script with private files, and on npm's own path new packages are private from the start. For files already in the tree, the worker [copies them while npm loads](adr/0023-copy-shared-files-before-npm-needs-them.md) and puts the copies in place just before the first such script.

## When Arborist resolves again

npm checks dependencies reachable from the root, including workspaces and linked folders. Missing or out-of-range dependencies can change the whole tree through deduplication. For an ordinary missing required entry, `npm ci` reports `Missing: … from lock file` and exits 1. `npm install` adds the entry. Bundles have [separate rules](#bundled-packages).

| Input | When npm resolves again |
| --- | --- |
| Missing optional dependency | From 11.6.2. On older npm, also check whether the parent bundles a missing or incompatible dependency or a peer in its own `node_modules`. Read `build-ideal-tree.js` first and use the version only if unavailable. |
| Peer | A required peer is missing, incompatible, nested inside its dependent or has a range npm-reflink can't check, such as `^019.0.0-rc.1`. Missing optional peers stay absent. |
| Override | npm-reflink can't check a root override, such as a dist-tag or rules that give one package different versions, or a package npm checks doesn't satisfy it. |
| Tag, Git or URL | Only a bundled copy satisfies the request and it lacks `resolved`. npm must check the source again. |

Arborist may install peers, change other packages, warn or fail with `ERESOLVE` before touching the tree. Both commands can return to the Fast-Path after resolution. `npm ci` still clears the tree and preserves the project lockfile.

### `npm ci` with an older lockfile

npm takes the dependencies of the root project and workspaces from each `package.json`, then checks that the lockfile has a package for each one. The Fast-Path does the same when only these parts of the lockfile are behind:

- Dependencies removed from `package.json`, or moved to another dependency type.
- A changed semver range that the locked version satisfies, including when the lockfile holds a malformed range such as `undefined1.0.0`.
- The version of a workspace, or the name and version of the root project.

`npm ci` never writes these differences back to `package-lock.json`. npm resolves again when a dependency is missing or out of range, when a new spec is a tag, an alias or a Git source, or when `bundleDependencies` changed.

### Overrides

npm-reflink compares each overridden dependency with its locked package. It needs no entry for an optional peer npm leaves out. A Git value must name the locked repository, and the locked commit if it has one. A folder value, with or without `file:`, must name the linked folder, which can't have dependencies of its own. Both apply only to rules for every version of a package.

When a rule conflicts with a direct dependency, npm reports `EOVERRIDE`. For other rules npm-reflink can't check, Arborist decides whether the lockfile is right.

npm accepts some lockfiles that don't match their overrides, and the Fast-Path installs them as locked:

- npm checks workspaces and linked folders, but not the packages only they need. One of those can keep a version its override doesn't allow.
- Since npm 11.2, a rule such as `"part@<1.0.3": "1.0.3"` leaves a locked `1.2.0` alone, because that version is outside the rule's range.
- Before npm 11.2, npm doesn't compare the rules that reach one package. Later versions resolve again when they conflict, and so does npm-reflink.

On npm 10 and 11.0–11.1, npm applies nested overrides in lockfile load order. A rule loaded later may miss a dependency or peer, and npm compares the range in a rule such as `"part@^2"` with the value an earlier rule gave the dependency. npm-reflink follows the same order through workspaces and linked folders, including a linked folder inside another.

Since npm 11.2, loading order still decides which rules reach a package. While npm loads the lockfile, a dependency points at the copy higher up until its own nested copy loads. The higher copy gets the rules in that moment and passes them on, and the packages below it keep them. npm resolves again when one of those rules isn't satisfied. npm-reflink loads the lockfile in the same steps, so it leaves such a project to npm too. The steps follow the lockfile's own order. If a package is listed before the one whose folder it is in, npm attaches it to the nearest folder loaded so far and moves it once its parent loads, without looking at its dependencies again.

A top-level rule for a top-level package always applies to its dependencies. For example, `{ "a": { "b": "2.0.0" } }` applies to `b` if `a` lives directly under `node_modules`.

### Reusing a plan

For `npm install` the binary first plans against the current lockfile. If nothing would change, the hook can reuse that answer after Arborist returns the same lockfile. Both lockfiles and the directories containing packages and command links must still be unchanged.

With hardlinks disabled, the binary runs again to check for sharing. If the installed tree matches but npm needs to save a lockfile again, npm can finish the install itself.

### Installing Arborist's result

Arborist saves `package-lock.json`. When the tree already matches, for example after a compatible workspace range change, the Fast-Path only refreshes the Hidden Lockfile under the project lock.

On a fresh install the binary stages available packages while Resolution Prefetch finishes. It publishes only after every download succeeds. On failure npm takes over and reports the error. Set `NPM_REFLINK_POST_RESOLVE=0` to leave the install to npm.

Resolution Prefetch can miss packages Arborist then picks. The binary lists them before it stages anything, and the hook starts downloading them through npm's pacote. A fresh install stages meanwhile. An existing tree stays as it is until they are stored. With Git dependencies the hook also prepares the ones without a [Git Memo](how-it-works.md#git-dependencies) record, and nothing is staged until all are stored. If the install still goes to npm, npm waits for the downloads under way instead of requesting those packages again.

npm also finishes the install for:

- Named packages, workspace filters, `--json`, `--long`, `--dry-run` or `--package-lock-only`.
- Added or replaced packages with install scripts, install scripts in a workspace or a linked folder, a root `dependencies` script, or a root `preinstall` script on npm 12 over an existing tree.
- Packages still to download in a fresh install of workspaces or linked folders with active install scripts. The binary can't stage those early, and npm unpacks while it downloads.
- Existing linked trees that require npm, or hoisted trees with orphaned `extraneous` entries in the Hidden Lockfile.

For workspace and `file:` commands, npm uses the `bin` value it originally loaded. A manifest edit can take another install to appear. The hook sends the old value when Arborist's new lockfile would link different commands. The binary links those commands and sets their execute bits.

## Links to local folders

A dependency such as `file:./packages/forms` or `./packages/forms` makes npm link the folder into `node_modules` and install the folder's own dependencies. Those that can't be shared with the root go in `packages/forms/node_modules`. The Fast-Path does the same. It publishes the folder's `node_modules` together with the root's, so a failed or interrupted install restores both.

npm leaves other files in that `node_modules` alone, even on `npm ci`. npm-reflink replaces the whole folder, so npm does the install when the folder holds something npm would keep:

- A package, file or command the lockfile doesn't put there, or an empty scope or `.bin` folder.
- A folder whose permissions differ from the ones npm would give it.

When a script fails, npm leaves the packages that were in the folder before and removes the ones it added. npm does the install if scripts will run and some of the folder's packages are missing.

The folder's `preinstall`, `install`, `postinstall` and `prepare` scripts run as with npm. npm 12 runs them only with `dangerously-allow-all-scripts` or an `allowScripts` entry for the folder; npm does the install when there is such an entry.

A lockfile entry can repeat the folder's own name in `name`. npm drops it when it next saves the entry, also for a folder that `--omit` leaves out.

A folder outside the project, such as `file:..`, only gets a link. npm doesn't install its dependencies, and neither does npm-reflink. When npm would write to the folder, npm does the install.

`npm-reflink plan` names the condition when a link sends the install to npm:

- The folder is missing or has no `package.json`, except as [described below](#folders-missing-from-the-checkout).
- The link is optional and npm would run the folder's scripts. When one fails, npm removes the link and continues.
- The folder is outside the project and has commands (`bin`) or install scripts, or the lockfile lists packages inside it.
- The folder is outside the project and is reached through a symlink.
- npm would save another `name` for the folder in the lockfile. It saves the package's name only when it differs from the folder's.
- The folder has `bundleDependencies`, or its `package.json` doesn't match the lockfile.
- The folder has packages of its own and is reached through a symlink or lies inside `node_modules`.
- A dependency asks for another folder or for a version the folder doesn't have.
- npm skips the folder's package on this platform or Node version, or the lockfile marks the folder extraneous.
- `install-strategy=linked`, or an `allow-directory` value that refuses the link.

### Folders missing from the checkout

A lockfile can list workspaces and linked folders that aren't on disk, for example Git submodules that weren't checked out or `../` folders of another repository. npm takes the folder's dependencies from the lockfile, and the Fast-Path does the same:

- **Something depends on the folder.** npm creates the link, which then points at nothing, and installs the folder's packages. Packages that can't be shared with the root go in the folder's own `node_modules`, which creates the folder. When a script fails, npm removes the folders it created for packages, and keeps a folder that only got links. npm skips the folder's commands.
- **Nothing depends on it.** A missing workspace isn't a workspace to npm. npm leaves out its link and the packages only it needs, and treats its entry like one of a folder nothing links to.

npm can't trust the Hidden Lockfile while a link points at nothing. It makes the link again on every install and reports `changed 1 package` for each. npm also counts a link as changed while the lockfile lists commands for it that the folder lacks. The Fast-Path does the same.

npm does the install in these cases:

- The lockfile entry has an install script and scripts can run.
- A symlink or a file is in the folder's path.
- The folder exists without a `package.json`, and it is outside the project or contains a `binding.gyp` or a command from its lockfile entry.
- npm would save another entry for the folder.
- `install-strategy=linked`.
- An existing `node_modules` lacks the link, or has packages of a folder that is no longer needed.

### Folders npm builds with node-gyp

npm adds `install: node-gyp rebuild` to a linked folder or workspace that has a `binding.gyp`, no `preinstall` or `install` script and no `"gypfile": false`. It does so while it collects the scripts to run, also with `--ignore-scripts` or when it then refuses to run them, and saves `hasInstallScript` in both lockfiles.

- When the folder comes from the lockfile, npm does this only if its `package.json` has a `scripts` object, even an empty one. Without a lockfile a hoisted install needs no `scripts`.
- npm skips folders that `--omit` leaves out.
- With `install-strategy=linked` npm also marks the project itself, and only the workspaces it links:
  - those the root project lists under their own name in a dependency section that `--omit` doesn't name
  - those a workspace or an installed package needs as a dependency that isn't optional or omitted

### Folders nothing links to any more

A lockfile can keep an entry for a folder after the last link to it is gone. npm marks it `extraneous` and installs nothing for it. The Fast-Path saves both lockfiles as the active npm does:

| npm version | Entry |
| --- | --- |
| Before 11.15.0 | Kept. |
| 11.15 and 11.16 | Dropped. |
| 11.17.0 and later | Dropped, unless the folder lies inside another folder the lockfile lists. |

npm does the install when it would keep packages inside such a folder.

## Projects that depend on themselves

A project can list itself as a dependency with `file:.`, for example to import its own package by name. npm creates a link such as `node_modules/my-lib -> ..` and records it with an empty `resolved`. The Fast-Path publishes the same link and never walks through it. A workspace can link to the root in the same way, with `file:../..`.

- **Scripts.** Before npm 12, npm runs the project's install scripts twice: first for the link, then for the root project. The Fast-Path does the same. npm 12 runs them for the link only with `dangerously-allow-all-scripts`. With `--ignore-scripts`, npm 10 still runs `prepare` once.
- **Flags.** Before 11.6.3, npm copies the link's `dev`, `optional` and `peer` flags to the root project. It saves them at the top level of both lockfiles and keeps them there. They never affect the project's other dependencies.
- **`--omit`.** From 11.6.3 on, npm leaves out a link that only an omitted dependency type needs. `npm ci` always does so from 11.11.1.

npm handles the install itself in these cases:

- `install-strategy=linked`, `bundleDependencies` in the root project, or an `allow-directory` value that refuses the link.
- Another package needs a version of the project that its `package.json` doesn't have.
- An in-place update when the project's scripts would run for the link.
- The link is optional and the project's scripts would run for it. When one fails, npm removes the link and continues.
- Before 11.6.3, when npm computes the flags again and the link is optional or left out by `--omit`. npm then treats the root project as optional or omitted too, and can delete the project's files. `npm install` always computes them again. `npm ci` does when `package.json` lists a dependency twice, for example.

## Bundled packages

Arborist learns the full contents of a bundle only after extraction. The Fast-Path reads them from the Store Entry. The hook adds them to Arborist's tree for the lockfile and audit. With `install-strategy=linked`, bundled dependencies stay inside the bundler. They have no separate entries and don't contribute to its store key.

If a lockfile marks a nested package `inBundle` but its enclosing package declares no `bundleDependencies`, npm handles the install. It can request the nested package from the registry even when the tarball contains a copy.

The commands of a bundled package can come from the files in its `directories.bin` folder. npm before 11.6.1 finds them in another way than later versions. The Fast-Path reads the folder both ways and hands the install to npm if the results differ. When the package also has a `bin` without any command in it, such as `{}`, npm before 11.6.1 still reads the folder and later versions don't. The Fast-Path does what your npm version does.

A lockfile can list a package in a bundle that the tarball never shipped. npm leaves such a package out and keeps its lockfile entry. A repeated `npm install` then changes nothing, so the Fast-Path finishes without npm after it has reread the installed manifests. It hands the install to npm when a folder or a bundled `package.json` changed since the last install, or when something else is missing.

npm decides again which packages a bundle holds after it has left out skipped optional packages. An `inBundle` mark can therefore differ between `package-lock.json` and the Hidden Lockfile. The Fast-Path computes the marks of the Hidden Lockfile the same way.

When an install leaves a bundler in place, npm moves the packages that were in its bundle over from the installed tree, with their dependency flags from there. A package that only now becomes part of the bundle, for example because another package was removed, gets its flags from the new tree. The Fast-Path does the same. When a package was in the bundle and no longer is, npm installs it again from the registry, even if its version stays the same, and so does the Fast-Path. If a bundled package in the Hidden Lockfile has no folder, npm ignores that lockfile and computes the flags of the installed tree from nothing. The Fast-Path then does so too, without the missing package.

Old npm versions wrote fields such as `_resolved` and `_integrity` into the `package.json` files they published in bundles. npm ignores them, and so does the Fast-Path. Root `overrides` don't change what a tarball bundles.

A lockfile can list a bundled package that the tarball lacks. When only the bundle needs it, npm doesn't install or count it and keeps its lockfile entries unchanged. The Fast-Path does the same unless the entry lists an install script or npm would correct its dependency flags.

### Packages discovered during extraction

A bundled package can depend on a sibling in the bundler's `node_modules`. npm treats the sibling and its exclusive local dependencies as bundled too. If the tarball lacks one, npm leaves an empty folder, marks it `inBundle` in both lockfiles and excludes it from the count.

The Fast-Path may already have downloaded that package before seeing the bundle. A package with a bundle of its own gets unpacked and installed so npm can inspect it.

A dependency back to the bundler can make npm download other bundled packages again. npm takes over if one declares a missing bundle. Before 11.6.2 it also takes over when resolving an installed bundle whose version a package in this situation rejects. Moving or downloading packages can change bundle membership again.

A tarball can contain a package that npm installs separately. For a copy outside the bundle, the In-Process Resolver can reuse a fresh registry manifest and a matching Store Entry. Otherwise the hook asks npm for the exact registry version. It checks the Package Store and npm cache before downloading the tarball. The Fast-Path replaces the shipped files in the staging directory before publishing `node_modules`. Arborist reads the original manifests from the parent’s Store Entry for the lockfile and audit.

A tarball can also contain a package that the lockfile lists separately under the bundler, often in another version. npm installs the tarball's copy. In the lockfiles it writes, the entry has `inBundle` and no `resolved` or `integrity`. The Fast-Path does this only if the listed package has no bundle, its dependencies are in the tarball or the copy needs them too, and every other package that needs it accepts the copy's version. Otherwise npm can leave packages behind that nothing needs, and npm 12 can fail with `EALLOWREMOTE`, so npm handles the install.

If a tarball replaces a skipped package with another version, the hook removes the skipped entry and its exclusive dependencies before Arborist saves. If npm would remove an installed package, npm handles the install.

### Checking the source of a bundled dependency

When npm keeps the lockfile, the hook records its questions and answer digests in `v2/npm-answers`. On repeat installs, pacote repeats those requests with npm's config. Reuse requires identical answers, project inputs, arguments and config. A moved tag, rejected lockfile or unavailable registry sends resolution back to npm.

`npm ci` checks before starting the binary unless recovery is pending. Pinned Git commits require a prepared copy in the Git Memo. Without one npm resolves again. See [ADR 0016](adr/0016-remember-npms-answers-for-packages-it-cannot-check.md) and `hook/main/post-resolve/npm-answer.cjs`.

Arborist may plan replacements but keep installed copies when their bundler stays. `kept-bundles.cjs` uses npm's `diff.js` to detect this. A leftover package can lose all dependents. Unless `allow-remote` (or `allow-git` for Git) is `all`, npm 12 won't fetch it. The Fast-Path skips optional leftovers and hands required ones to npm.

## Lockfile fields

`npm install` saves changes to `package-lock.json`. For repeat installs with bundles, the binary first compares flags and npm's line format. It generates new text only for differences. npm handles lockfile version conversions and unsupported rewrites.

- npm moves duplicate dependencies to `optionalDependencies`, wraps a funding string in `{"url": …}`, uses the `type` of a license object and drops empty fields.
- Before 11.11.0 npm omits `libc` even inside bundles.
- Building a package with `binding.gyp` and no install script sets `hasInstallScript`. [Linked folders](#folders-npm-builds-with-node-gyp) have their own rule.
- `npm install` saves the root's `dev`, `optional`, `devOptional`, `peer` and `extraneous` flags in both lockfiles. With `--no-save` the Hidden Lockfile keeps the flags npm loaded, even when it calculated new ones.
- The root name comes from `package.json` or, if absent, the directory name. The version at the top comes from `package.json` too, and stays as it is when `package.json` has none. `npm ci` and `--no-save` copy the old name and version to the Hidden Lockfile.
- Every save writes the whole file in npm's format: key order, indentation, line ends and one final newline. The planner compares the text with that format in one pass. Keys are sorted with English (`en`) collation, using a byte table for plain ASCII keys and ICU collation whenever a key contains non-ASCII or control characters. Two keys can be equal in that collation, such as `é` written as one character or as `e` with an accent. npm leaves those in the order the lockfile had them, and so does the planner.
- Git URLs of known hosts are rewritten. npm 10 and 11 save `git+ssh://` unless the URL has a login. npm 12 keeps `git+https://`. An install that reads a Hidden Lockfile treats the forms as equal.

### Dependency flags

npm walks the tree to set `dev`, `optional`, `devOptional` and `peer`. Before 11.6.3 traversal order matters. For root, workspace and linked manifests, follow `package.json` order instead of the sorted lockfile.

npm 11.6.1 and 11.6.2 walk the tree again after they unpacked a bundle, and then follow the order in the `package.json` files it ships. The Fast-Path reads those files from the Store Entry when a bundled package has several dependencies and its bundler reaches a peer dependency. If the bundler isn't in the Package Store yet, it plans again after the download. npm reads the bundles of one depth at the same time and recalculates the flags after each one, so the bundle it finishes last decides the `peer` flags. That is mostly the one that needs the most reads one after another, and bundles that need about the same number can finish in either order. The Fast-Path uses the order in which npm starts them, so a flag [can differ](platforms.md#small-differences-from-npm).

`npm install` always recalculates flags. `npm ci` always does so from 11.11.1. Earlier versions do this only when root dependencies differ from the lockfile, for example with a trailing slash in a workspace pattern.

### New and retained bundles

A fresh bundle gets flags from its bundler and lacks `resolved` and `integrity`. Loading it can change unrelated flags even if the tarball contains none of the declared packages. Linked installs save the tree before extraction, so these adjustments don't apply.

A retained bundle gets those fields from the Hidden Lockfile and flags from the installed tree. This applies even when other packages change. Except on 11.3–11.6.1, skipped packages disappear from that tree. Their dependencies stop counting and references can point to a copy higher up.

To avoid reading the tree on repeat installs, the planner checks whether flags differ or skipping packages could change them. It can skip the read if the resulting flags match and both lockfiles have identical entry text.

After resolution a manifest edit can also trigger a read. A newly unused bundled package becomes `extraneous` in both files. On the next install without a lockfile, Arborist omits it during resolution and restores it before installation. The hook follows that sequence.

### Extraneous packages

npm computes flags before pruning, so optional peers can still count. `npm install` removes extraneous entries and saves after dependency scripts. `npm ci` installs them before 11.11.1 and omits them from that release onward.

An entry that nothing depends on is extraneous even if the lockfile doesn't mark it. The planner finds such entries from the recalculated flags and removes them with everything inside their folders. From 11.6.3 this includes packages that only an optional peer dependency points to. If the lockfile isn't in npm's key order, the save after pruning rewrites the whole file, as npm does.

- Without a lockfile, from 11.6.3 an unused optional peer can survive one install as `extraneous` in both files. The hook sends the omitted flags separately for platform and `--omit` checks. The next `npm install` removes it.
- An orphan with no parent entry stays in the project lockfile and never installs.
- A tarball can bundle a package that nothing depends on, such as `is-unicode-supported` in `@clack/prompts`. npm prunes its entry and finds the package again when it unpacks the tarball, so it stays in `node_modules` and in both lockfiles. The Fast-Path does the same if the bundler is always installed and names the package in `bundleDependencies`, the package has no dependencies, install script or bundle of its own, and nothing is omitted. The bundler must contain the package with the fields the lockfile lists: npm drops the entry of a missing package and rewrites one that differs. Other cases go to npm.
- A needed bundled package stays even if marked extraneous. Before 11.3.0 a skipped package missing from the Hidden Lockfile could cause that label.
- Versions 11.5.0–11.6.2 prune packages marked both `peer` and `optional` when recalculating flags. A new resolution can keep one until the next install. Other flags reflect the walk before pruning.

## Optional packages

The running npm's `optional-set.js` determines which dependencies disappear when `os`, `cpu`, `libc` or `engines` rules exclude an optional package. Backlinks to ancestors don't count as independent uses.

| Dependency needed only by skipped packages | First npm release that skips it too |
| --- | --- |
| Listed only in a skipped package's `optionalDependencies` | 11.6.2 |
| Shared by two skipped packages | 11.13.0 |

Arborist sends the skipped set because older lockfiles lack `libc`. Before 11.6.2 it sends just the incompatible packages. npm checks changed or added packages only, so a retained package that just became optional stays. The Fast-Path checks the Hidden Lockfile for that case.

### Skipped packages in a linked install

With `install-strategy=linked`, npm skips an optional package but still looks at the links inside its folder. Such a link can lead back to a package in `.store`, for example when the skipped package and an installed one need each other. npm 11 and later then treat the package's place in a hoisted tree, such as `node_modules/a/node_modules/b`, as a local folder. They create it, link its dependencies and commands in it, list it in the Hidden Lockfile and can repeat the package's deprecation warning. The Fast-Path does the same (`linked/folders.rs`).

### Older npm and bundles

Before 11.6.2 npm checks bundlers top down, loads their contents, then checks other packages. A bundled replacement bypasses the platform check and removes the old subtree. A sibling treated as bundled also bypasses it. Its folder can stay empty while dependencies elsewhere still install.

The Fast-Path reads a known bundle only when it affects a skipped package. If necessary it fetches the bundle and plans again.

A package incompatible in its own right stays packed. Otherwise npm may unpack a bundle or shrinkwrap before deciding to skip its parent. Even unused contents can then affect flags and the saved lockfile. The hook loads them from the Store Entry into Arborist's tree.

After a downgrade from 11.6.2 or later, `npm install` may resolve again to restore omitted contents. It also drops outer copies replaced by a bundled version if nothing else needs them, along with their exclusive dependencies. `npm ci` doesn't resolve just to rewrite those fields.

### Counts and platform errors

Before 11.3.0 and from 11.6.2, removing a skipped package can remove a link target from npm's count and Hidden Lockfile while leaving it installed. The Fast-Path follows the older rule but lists the target from 11.6.2.

Versions 11.3.0–11.6.1 list skipped packages. A second install over npm's tree can add a package with a command needed only by a skipped package without one. The Fast-Path omits it. See [known differences](platforms.md#small-differences-from-npm).

npm handles incompatible required entries, even under skipped packages, at the root, in workspaces or in omitted `file:` links. npm 10 checks all omitted packages too. A bundled package absent from the lockfile escapes this check because extraction happens later.

Before 11.6.2 npm creates parent directories before skipping packages. Empty scopes or `node_modules` directories can remain. For `--omit` this applies before 11.6.1.

### Explicit omissions

`--omit` drops matching packages and their whole subtree. Dependencies elsewhere stay even if only the omitted package needs them. On a fresh tree npm 11.6.1 installs nested packages except bundles, but leaves them out of the count and Hidden Lockfile. The Fast-Path reads the rule from npm's `diff.js`.

## Packages with their own shrinkwrap

A package can ship an `npm-shrinkwrap.json`, as `netlify-cli` 13 does. npm 10 and 11 unpack the package first and replace everything below it with the tree from that file. npm 12 ignores the file, installs the entries of `package-lock.json` and drops `hasShrinkwrap` when it saves.

On npm 10 and 11 the Fast-Path compares the shrinkwrap with the entries below the package. It reads the file from the Store Entry of the locked integrity, because npm can replace an installed copy of the same version. If the store lacks that entry and `npm install` finds the package installed, the Fast-Path reads the installed copy, but only finishes if nothing changes. npm handles any other update of such a tree. Without an installed copy, and for `npm ci`, the Fast-Path downloads the package before the others. The comparison covers every field except `dev`, `optional`, `devOptional`, `peer` and `extraneous`, which npm computes again.

npm first prunes the entries that nothing needs, then the shrinkwrap brings them back. They stay installed and marked `extraneous`. From 11.6.2 npm no longer checks their platform, so packages for another system are installed too. The Fast-Path does the same.

npm handles the install when:

- the shrinkwrap differs from the lockfile, or has no `packages` section;
- npm resolves the tree, or `install-strategy` isn't `hoisted`;
- the package is optional, or is or contains a bundler, a link, another shrinkwrapped package or a source other than a registry tarball;
- `omit` is set and an entry below the package has a dependency flag;
- npm is older than 11.6.2 and an optional or unneeded entry doesn't support this system or Node version;
- npm would change whether an entry is optional.

## Scripts

The [native runner](adr/0019-run-lifecycle-scripts-without-npm.md) follows npm's Script Policy, shell, environment and output. Each phase finishes before the next starts.

1. Run dependency `preinstall` scripts.
2. Refresh `.bin` links. The new tree already has links, but scripts may create commands or replace files that need execute bits. Leave older links alone.
3. Run `install` and then `postinstall`.
4. Repeat for workspaces and linked folders, adding `prepare` before linking. If any of them has a `preinstall` or `prepare` script, none of their commands are linked earlier, because a script in one folder can create a command of another. This step checks all their commands again after dependency scripts, which can create or replace the files.

The `npm_package_*` variables come from the manifest npm has loaded, not from the installed `package.json`. For a dependency that is its lockfile entry, which has no `config`. Packages resolved without a lockfile use the packument, which does. Workspaces and linked folders use their `package.json` with `bin` and `directories.bin` normalized. Each manifest is read once, before the first script, so a script that changes a `package.json` or adds a command file doesn't affect the scripts after it. Only the root project's own scripts read their `package.json` again for each event. The variables are part of the Build Cache key.

npm reads `"gypfile": false` from that same loaded manifest, not from the installed `package.json`. A locked package ignores `"gypfile": false` and still runs `node-gyp rebuild` when it ships `binding.gyp` and has no `preinstall` or `install` script. A package resolved from a packument with `"gypfile": false`, a bundled package, a workspace or a linked folder skips `node-gyp rebuild`. When npm decides otherwise than the installed `package.json` says, the Build Cache key records the decision, also in the keys of packages that depend on it.

When npm warns about unreviewed install scripts, it walks its non-linked tree in inventory order (lockfile key order for locked installs, resolution order for unlocked installs). With `install-strategy=linked`, each hoisted node is checked separately: aliases of one package count individually, and a hoisted path missing from disk reports `(install scripts present)` instead of reading from `.store`.

Concurrency is one less than the CPU count, or one with `--foreground-scripts`. Restored builds use no slot. Optional failures remove the package and cancel its remaining scripts. Required failures stop new work, wait for running scripts and roll back. npm reports the first error. The hook lists any others below it.

The rollback ends with what npm leaves:

- npm removes the folders it made for packages, and a whole `node_modules` that it made for them.
- Links stay, such as those to workspaces and, with `install-strategy=linked`, into `.store`. So does a `node_modules` that only got links. npm removes a scope folder that it made for a package, with its links.
- The `.bin` links npm had made by then stay: none during the `preinstall` scripts of dependencies, those of dependencies until workspaces and linked folders have run `prepare`, and all after that. Links that a script made stay too. The rollback removes only a link with the name and target that npm would have given it later.
- Of the links that were there before the install, such as those an earlier failed script left, npm puts back the ones it moved aside: those it removed or replaced, and the `.bin` links of what they led to. It does so even if a script put something else there. All others stay as the scripts left them, so a link that a script deleted stays deleted. With `install-strategy=linked`, npm moves nothing aside, and a link it replaced keeps its new target. npm does the install if [old files or links](#updating-an-existing-tree) need more than that.
- When a script turned `.bin` or a scope folder into a link to another folder, the link stays and the folder it leads to isn't touched.
- Files that scripts added to `node_modules` stay too, unless npm made the folder they are in for a package.

The rollback changes the published tree in place. It deletes the Hidden Lockfile first, then moves each package out in one step, so a killed rollback leaves only whole packages in a tree the next install doesn't trust. Only the rollback does this work: it finds the packages in the Hidden Lockfile.

### Root scripts

After saving both lockfiles and before root install scripts, npm runs `predependencies`, `dependencies` and `postdependencies` if the tree changed. Failure here keeps the new tree and returns the script error.

Some versions count even uninstalled packages as changes on repeated installs:

- packages `--omit` leaves out, before 11.6.1
- packages skipped on this machine, before 11.3.0
- workspaces the root project doesn't list as a dependency, with `install-strategy=linked`

## Recovery

A full disk before completion restores the old tree and lets npm report the error. Ctrl-C during downloads leaves the tree untouched. During dependency scripts it [rolls back](#scripts) the new tree.

A crash can leave staging directories, old packages or locks. A mixed tree has no trusted Hidden Lockfile. The next install that writes the whole tree cleans up before installation, including `npm install <package>`. Dry runs, global installs, workspace-filtered installs and unreadable configurations leave recovery pending.

`npm install` first restores user dot entries such as `.cache`. If a new one already exists, the old one stays in `node_modules.npm-reflink-kept-*` until `npm ci`.

Recovery lists the project once. It checks `node_modules` if newer than its Hidden Lockfile and nested directories if the lockfile is absent. Only leftovers trigger config and workspace reads. Recovery never follows symlinks outside the project.

Each leftover moves before deletion. Before publishing, an installer verifies its staging tree still belongs to it. If another container mistook a live tree for a leftover, the installer falls back safely.

### Retiring the old tree

Count top-level entries across replaced or removed directories, including changed packages and `.store` entries. For scopes and their direct `node_modules` folders, count contents instead.

Below 16 entries npm-reflink deletes them before exit. Otherwise it moves them together under `<store>/v2/trash/` for a detached process to delete after npm exits. Set `NPM_REFLINK_SYNC_DELETE=1` to finish deletion before exit.
