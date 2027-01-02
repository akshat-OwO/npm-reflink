# How it works

Suppose two worktrees need the same version of a package. The first install unpacks it into the [Package Store](#package-store). The second builds its own `node_modules` from those files. Each worktree keeps its own dependency layout and command links.

The hook can help at two points. It can [build the whole tree](#fast-path-install) or [supply individual packages](#extract-hook) while npm installs. Both paths share the store.

See the [glossary](../GLOSSARY.md) for terms, [platforms](platforms.md) for limitations and the [code map](#where-the-code-lives) for implementation details.

## The hook

`npm-reflink enable` writes `~/.npm-reflink/hook.cjs`. A [shell profile block](adr/0001-node-options-interception.md) adds it to `NODE_OPTIONS` with `--require` when the file exists. The block uses shell builtins.

Node loads this small file at startup. It returns immediately for other programs, `NPM_REFLINK=0` or [unsupported npm versions](platforms.md#npm-and-nodejs-versions).

| Command | What the hook does |
| --- | --- |
| `ci`, `clean-install` | Tries the Fast-Path Install, then falls back to the Extract Hook. |
| `install`, `i`, `add` | Same as `ci`. Package names on the command line, as in `npm install lodash`, always fall back to the Extract Hook. |
| `update`, `up`, `upgrade` | Extract Hook only. |
| `rebuild`, `rb` | Gives each package private files before npm runs its scripts, if it still holds hardlinks into the Package Store. |
| `uninstall`, `un`, `unlink`, `remove`, `rm`, `r` | npm removes the package. The hook gives the tree private files before workspace scripts can edit other dependencies. |
| Anything else | Nothing. |

When you name a package, the hook normally skips the initial binary call. It uses npm's config parser to distinguish `npm install lodash` from `npm install --omit dev`. A change in binary size forces the call so the new release can refresh the hook.

## Which path an install takes

```mermaid
flowchart TD
    start["npm ci or npm install"] --> hook{"Hook loaded through NODE_OPTIONS?"}
    hook -->|no| plain["Plain npm"]
    hook -->|yes| eligible{"Lockfile, package.json, flags and config eligible?"}
    eligible -->|no| npmpath["npm's normal install, with the Extract Hook"]
    eligible -->|yes| present{"Every package in the Package Store or npm's cache?"}
    present -->|yes| fast["Fast-Path Install"]
    present -->|no| prefetch["Fast-Path Prefetch: fetches only the missing tarballs"]
    prefetch -->|"all fetched"| fast
    prefetch -->|"a fetch failed"| npmpath
```

Every fallback happens before `node_modules` changes. Run `npm-reflink plan --all-reasons -- ci` to see why a project falls back ([Find out why an install falls back](usage.md#find-out-why-an-install-falls-back)).

## Fast-Path Install

For a fresh tree the binary checks the manifests, lockfile, flags and npm configuration. It can use a matching v2 or v3 lockfile with registry packages, workspaces and Git dependencies pinned to commits.

1. Find each package in the store. If only npm's cache has it, unpack the cached tarball.
2. [Fetch missing packages](#fast-path-prefetch) and build a staging tree with command links.
3. Publish the tree with its Hidden Lockfile, `node_modules/.package-lock.json`.
4. Run [lifecycle scripts](install-details.md#scripts) under npm's Script Policy. A required dependency failure rolls back the tree.

### What changes on the next install?

| Situation | Action |
| --- | --- |
| `npm ci` | Replace the tree and leave `package-lock.json` alone. |
| `npm install` after a lockfile change | [Update in place](install-details.md#updating-an-existing-tree) when the installed tree matches the Hidden Lockfile. Keep unchanged packages and build output. |
| Missing or stale lockfile | Try the [In-Process Resolver](#in-process-resolver). If Arborist resolves instead, npm-reflink can still [install its result](install-details.md#installing-arborists-result). |
| A previous install stopped midway | [Recover old files](install-details.md#recovery) before writing the new tree. |

The [version reference](install-details.md) covers bundles, peer conflicts, optional packages and lockfile rewrites.

### What you see

On a terminal, the hook replaces npm's spinner with step progress after 200 ms. It shows a bar for known totals and clears the display before printing its summary. CI, silent logging and disabled progress suppress it.

Pipes get npm's usual summary. Both formats include funding unless disabled. Like `libnpmfund`, the counter follows the first copy of each version in dependency order.

A successful install that never loads npm leaves no npm debug log or saved warnings. Direct installs and the In-Process Resolver [skip audit](adr/0013-no-audit-on-the-fast-path-unless-asked.md). A Fast-Path Install after Arborist resolves still audits.

### Fast-Path Prefetch

When both local sources miss, the binary reads npm's network config. It [downloads directly](adr/0018-download-plain-registry-tarballs-in-rust.md) only if it can reproduce every request. The hook starts the binary asynchronously for this second run, or from the outset on the first install in a home.

Otherwise npm's pacote fetches the missing tarballs. This covers proxies, custom CAs, client certificates, `strict-ssl=false`, `--offline`, Git dependencies, other Node options and unanswered requests. Set `NPM_REFLINK_NATIVE_FETCH=0` to always use pacote.

Both paths verify integrity and populate the store. Direct downloads check SHA-512 and respect `no-store` for npm's cache. Tarballs over 1 MiB start unpacking during download.

While downloads continue, the binary stages symlinks and packages beside `node_modules`. It skips staging for workspaces with active install scripts. After the final download it checks the plan again, keeps matching paths and modes, and fills any gaps before the swap.

A failed fetch leaves error reporting to npm. This includes a 404, rejected login, checksum mismatch or untrusted certificate. The fallback starts at the first failure, except in projects with Git dependencies, where it waits for the whole round. Downloads already running continue, and npm waits for them and doesn't request them again. Before a swap, the hook cleans up only announced staging trees if the binary crashes or times out. Once a swap starts, it waits for completion.

Set `NPM_REFLINK_PREFETCH=0` to let npm handle missing packages.

### Lockfile entries without a SHA-512

Old lockfiles can leave out `integrity` or `resolved`, or record only a `sha1-` integrity. The Fast-Path looks up the SHA-512 for those entries on this machine first. When it isn't there, the Fast-Path Prefetch makes the requests npm itself makes to install the entry, and no others.

- It reads the integrity memo, `<store>/v2/integrity`, and npm's cached packument or tarball for the entry.
- When npm installs such an entry on its normal path, the Extract Hook records its SHA-512 in the memo. The next install can then take the Fast-Path.
- If no local source has the SHA-512, pacote fetches the package with the arguments npm gives it, and writes what it downloads to npm's cache.
  - **With `resolved`,** pacote requests that tarball. An `http://registry.npmjs.org` URL is requested over `https`, as npm does.
  - **Without `resolved`,** pacote requests the packument and then the tarball it lists for the locked version. npm makes the same two requests, and packages that share a packument request it once. The hook keeps the locked versions of each packument in memory until npm exits, so a fallback doesn't request it again.
- As soon as npm's cache has such a tarball, a worker unpacks it into the Package Store while the others still download. An unpack that fails doesn't fail the install: the Fast-Path unpacks what is missing later.
- The Fast-Path then plans again from npm's cache. It checks the tarball against the lockfile's `sha1-` integrity, if there is one, and records the SHA-512 in the memo.
- Without `resolved`, npm accepts a tarball that matches the packument's SHA-512 even if the lockfile's `sha1-` belongs to other contents. The Fast-Path leaves such an entry to npm. The hook asks for entries with a `sha1-` npm doesn't compare first and hashes each one as it arrives, so the install can fall back before the other downloads finish.

This happens on `npm ci` and `npm install`, including projects with Git dependencies. It also happens after npm resolves the tree.

On `npm install` over an existing tree, a package npm keeps needs no SHA-512, and nothing is downloaded for it. npm keeps a package when its version and integrity match the Hidden Lockfile and its bin links exist. If neither side has an integrity, `resolved` has to match. If only one side has an integrity, npm replaces the package. Only added and replaced packages are fetched.

The install falls back to npm:

- with `NPM_REFLINK_PREFETCH=0`, when npm adds or replaces such a package;
- on `npm install` over an existing tree with `install-strategy=linked`, or when a bundle has to be read first;
- in a project with Git dependencies, after npm resolves the tree or with `install-strategy=linked`;
- with `before` or `min-release-age`, for entries without `resolved` that [npm may refuse](#release-age);
- when npm may rewrite the host of `resolved` and the result isn't certain: the URL has a query or a login, or `replace-registry-host` is a full URL on npm 11;
- when the request fails, the packument doesn't list the version, the contents don't match the lockfile's `sha1-` integrity, or the registry's `no-store` keeps the response out of npm's cache.

npm-reflink uses a cached packument at any age, where npm would ask the registry again once it is stale. The result differs only on a private registry that lets you publish a version again with new contents.

### Release age

`before` and `min-release-age` make npm refuse versions published after a date. npm checks a locked version only when its lockfile entry has no `resolved`, by reading the publish time in the packument. Entries with `resolved` install at any age.

The Fast-Path makes the same check. It reads the publish time from npm's cached packument, or fetches the packument as npm would, and records it in the integrity memo. This happens last, so an install that falls back for another reason reads no packuments. The install goes to npm when:

- the version is too new, so that npm reports the error;
- the packument restricts the version, lists no tarball URL for it, or lists an integrity that contradicts the lockfile;
- npm-reflink can't read the date, or `min-release-age` isn't a plain number of days;
- the entry is an `npm:` alias that may run scripts, on an npm version with `allowScripts`. npm looks up the name behind the alias from the packages that depend on it;
- both settings are set. Which one npm follows depends on where each is set and on the npm version;
- the version turned old enough within the last minute.

`min-release-age-exclude` doesn't change this check. npm applies it when it chooses a version, and still refuses to install a locked one that is too new.

### Tarballs in the project

A dependency on a local tarball, such as `file:vendor/pkg.tgz`, can take the Fast-Path. Each install reads the file and compares it with the SHA-512 in the lockfile. If the file is missing or changed, npm does the install and reports the error. npm also installs a local tarball that:

- has install scripts, a `binding.gyp`, a `bin` or bundled dependencies, according to the lockfile or its own `package.json`;
- is in a `node_modules` folder, which npm may clear before it reads the file;
- isn't a relative path to a `.tgz` or `.tar.gz` file, or is a dependency of a package that isn't the root or a workspace;
- is limited by `allow-file`, or installed with `install-strategy=linked`.

### Tarballs from a URL

A dependency on an `https` tarball outside a registry can take the Fast-Path when the lockfile has its SHA-512 or `sha1-` integrity. With only a `sha1-`, the Fast-Path Prefetch downloads the tarball as npm would, checks it and records its SHA-512. Without an integrity, nothing ties the contents to the lockfile, so npm does the install. On npm 12, `allow-remote` has to allow the URL.

### Tarballs on another registry

A lockfile written against a mirror keeps the mirror's URLs, and npm downloads from them whatever `registry` is set to. The Fast-Path does the same. It uses the stored copy, or downloads from the URL npm would use after `replace-registry-host`, and leaves `resolved` in both lockfiles as npm does. A login goes only to the host it is configured for, also after a redirect.

Where `allow-remote` isn't `all`, which is the default on npm 12, these entries stay with npm. npm refuses most of them with `EALLOWREMOTE`.

On any registry, a tarball URL with a query, or one that isn't `<name>-<version>.tgz` under `/-/`, doesn't tell npm which package it is. GitHub Packages, GitLab and `/download/` mirrors have such URLs. npm and the Fast-Path then match `allowScripts` by the name the dependents use, without a version: `"foo": true` allows the scripts, `"foo@1.0.0": true` doesn't, and either key denies them with `false`. If the package is installed under an `npm:` alias and has install scripts, the install goes to npm.

An entry without `resolved` has no URL to name the package either, so the same name rules apply. Under an alias, the name is the one behind `npm:`. If some dependents use the alias and others a plain range, npm takes the name from the dependent it loads first, which is the package the folder belongs to. Without such a dependent, an install where the names differ goes to npm if the package has install scripts.

### Registry checks and timing

With `--prefer-online`, npm still revalidates packuments when it resolves dependencies. Neither the Fast-Path nor the Extract Hook revalidates a tarball it can reuse locally. The lockfile integrity pins the contents. If the registry would return an error for that tarball, for example because you lost access or the package was removed, npm-reflink can install it where plain npm would fail.

The same goes for a lockfile entry without `resolved`, such as the ones `omit-lockfile-registry-resolved` writes. npm asks the registry about that version on every install. When the Package Store or npm's cache has the package, the Fast-Path doesn't ask. It then installs a package that npm refuses when:

- the registry lists the version in `policyRestrictions.versions`, which npm reports as `E403`;
- the integrity in the registry's packument differs from the one in the lockfile, which npm reports as `EINTEGRITY`;
- the packument has no tarball URL for the version, which npm reports as `Invalid package manifest: no dist.tarball field`.

The lockfile integrity still pins the contents. The [release age](#release-age) is still checked, and while it is, so are these three cases.

With `--timing`, npm writes its usual `*-timing.json` file in the logs directory and prints timing lines to stderr. The timer names and durations reflect the steps npm runs during a Fast-Path Install. Phases npm-reflink replaces, such as `reify:unpack`, have no npm timer.

### In-Process Resolver

With a missing or stale lockfile, `npm install` can [resolve locally](adr/0021-resolve-simple-projects-without-arborist.md) without loading Arborist. A packument is the registry's version metadata for a package.

Every packument must match npm's request, have a Packument Index and allow reuse without revalidation. At least ten seconds of `max-age` must remain. The public registry normally sets 300 seconds. The resolver verifies each selected version's BLAKE3 hash.

#### When Arborist takes over

- npm older than 11.11.0, which leaves `libc` out of the lockfile, and majors npm-reflink doesn't support.
- A project with `overrides`, `workspaces`, `packageExtensions`, `patchedDependencies`, `npm-shrinkwrap.json` or `yarn.lock`, or one that has `node_modules` but no `package-lock.json`.
- A project with `bundleDependencies` of its own, a nested package that a new version of its parent bundles, or a bundled package whose own dependency is missing from the bundle and would go below it.
- On npm 12, a tree without a lockfile in which a package lost every dependent while npm resolved it. With `allow-remote` at its default, npm refuses that package's tarball and installs the rest.
- A peer conflict that makes npm stop with `ERESOLVE`. npm reports it.
- A project npm itself would never finish resolving, because its peers make npm repeat the same steps forever. The resolver stops when its whole state is one it was in before.
- A dependency that isn't a registry range, version or tag, or an `npm:` alias of one: `file:`, `git:`, a URL.
- A project where two packages have names that differ only in case.
- A tree in which npm would link a package to one of its own dependents, because the two need each other in several versions.
- A lockfile that isn't version 3, or has links or tarballs outside the configured registry.
- A packument with a publish time npm can't read, because npm then treats that version as unavailable.
- A range no cached version matches, or a package without a SHA-512 `integrity`.
- Config that changes how npm resolves, such as `install-strategy`, `before`, `prefer-online` or `tag`, and `audit=true`.

#### Peers and downloads

The resolver first places a package and its peers in a virtual tree. They must agree on one version per peer. It then places the set as high as it fits, preserving manifest order, `peerDependenciesMeta`, `legacy-peer-deps` and `strict-peer-deps`.

For recoverable conflicts, the hook loads npm's `explain-eresolve.js` to format each warning with the state at the time of conflict. Unknown or missing formatters send the install to npm.

The resolver uses heap storage for nested peers. Memory limits depth. npm itself typically exhausts Node's default heap around 1,000 levels.

After eight packages, up to three threads read likely versions ahead. Only the resolver chooses versions. Bundled contents come from the actual Store Entry and go into the lockfile.

If only tarballs are missing, the binary downloads them itself, as in an install from a lockfile. Its second start resolves the tree again. If the download fails, npm does the install.

If the Fast-Path can't install the tree it resolved, it starts over and npm resolves the tree, as without the resolver. Set `NPM_REFLINK_RESOLVER=0` to turn it off. `NPM_REFLINK_DEBUG=1` prints why a project was left to npm.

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
- The hook skips installed paths in the Hidden Lockfile. For linked trees npm 11 also records integrity under `node_modules/.store/`. npm 10 uses hoisted locations.
- A single `lstat` per entry avoids worker calls for stored packages. Checks stop after 64 consecutive misses and never start for an empty store.
- With a lockfile, it starts downloading the locked tarballs right away.
- A wrong guess costs one request. Arborist still resolves on its own and writes the same `package-lock.json`.
- It asks the registry once for each packument and tarball, without npm's waits between retries. After a server error or a broken connection, the Fast-Path Install that follows asks once more for a tarball. npm's own requests keep their retries.
- The [Fast-Path Install that follows](install-details.md#installing-arborists-result) downloads what the walk missed.

Resolution Prefetch is off with `--offline`, `NPM_REFLINK_RESOLVE_PREFETCH=0`, or `NPM_REFLINK_PREFETCH=0`.

npm also repeats work while it resolves: it checks every version range for a Git URL, parses each range again for every published version it compares, and picks a version for the same dependency more than once. The hook wraps npm's own `hosted-git-info`, `semver` and `npm-pick-manifest` so each repeat costs a lookup. The wrappers return the same results and errors as npm's functions.

## Built dependencies

A dependency might compile a native module on every install. Both paths can save the resulting package directory and restore it later. Only successful dependency scripts qualify. Root and workspace scripts follow npm's usual rules, and blocked scripts stay blocked.

The worker copies the directory before project scripts start and publishes the Built Store Entry before npm exits. A hit skips the package's scripts, including side effects outside the folder. If a browser download is missing, run the package's installer (for example `npx cypress install`) or set `NPM_REFLINK_BUILD_CACHE=0`.

### What makes a build reusable?

- The key includes integrity, dependency graph, npm and Node versions, platform, `NODE_ENV` and resolved npm config. It excludes the project path so worktrees can share builds.
- Command collisions affect execute bits. The key includes unlinked commands of the package and its direct dependencies. A linked command without execute permission invalidates the build.
- The worker checks retained dependencies against their Store Entries before saving or restoring. Missing entries, edits or retained dependencies with their own install scripts require a fresh build. Freshly unpacked packages need no comparison.
- Matching size and modification time [stand in for a content check](adr/0015-trust-size-and-mtime-of-kept-files.md). An edit that restores both can escape detection. APFS batches metadata reads with `getattrlistbulk`. Other comparisons run file by file.
- Builds from 0.7.0 and earlier lack these checks. Scripts run again once after upgrading.

### Scripts that change other packages

When a script links to a dependency's file, as esbuild does, the worker records and recreates the hardlink. On npm's normal path, execute bits can arrive after restore. A script linking to such a command runs every time.

Before uncached dependency scripts start, npm-reflink gives each script's package and its direct dependencies private files, or the whole tree under `CAP_DAC_OVERRIDE` ([ADR 0022](adr/0022-isolate-dependencies-before-scripts.md)). A build whose script changed the files or permissions of a direct dependency isn't saved, so its script runs every time. `bun` and `opencode-ai` fall in this group. When a dependency file still shares an inode with the Package Store, the worker verifies its mode, size and mtime against the Entry Record before saving or restoring a build.

## Git dependencies

npm normally fetches a repository, installs its dependencies, runs `prepare` and packs the result. On the first install, pacote does this work and the worker records the packed result in `<store>/v2/git`.

A Git Memo hit skips Git and `prepare`. It replays npm 11+ `gitignore-fallback` warnings for packages with `.gitignore` but no `.npmignore`.

- The key covers the commit, whether npm used the host's tarball or a clone, the npm and Node versions, the platform, `NODE_ENV`, `ignore-scripts`, and the config the inner `npm install` resolves.
- For GitHub, GitLab, and Bitbucket, a hit still makes one tarball request, to learn which source npm would use.

A dependency can name its repository in any form npm knows: `github:owner/repo`, `https://github.com/owner/repo`, `git+ssh://`, `git@github.com:owner/repo`, or the same for GitLab, Bitbucket and gists. The lockfile must list the same repository at a full commit. A `#semver:` range must accept the locked version. npm 10 and 11 save a `git+https://` entry as `git+ssh://` and npm 12 keeps it. The Fast-Path installs from and saves the same URL. An `https://` dependency stays with npm when its entry carries a login.

If Arborist resolves first, npm fetches during resolution. The hook uses npm's loaded config to look up every Git dependency it needs to place. On a miss it prepares the package with npm's own code while other packages download, as in ADR 0005. If install scripts require npm, the hook hands over before it prepares or requests anything.

npm passes options such as `--no-save` to scripts as `npm_config_*` variables. `prepare` can read them, so installs with other options have their own records.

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
| `v2/node-trusted` | One small file for each server whose certificate Node accepted and Mozilla's roots rejected. For 30 days, installs leave downloads from it to npm's pacote ([ADR 0018](adr/0018-download-plain-registry-tarballs-in-rust.md)). |
| `v2/install-scripts` | Whether each Store Entry's `package.json` has a `preinstall`, `install` or `postinstall` script, one line per entry: its SHA-512 in hex, then `Y` or `N`. A linked Fast-Path Install writes the Hidden Lockfile's `hasInstallScript` from it, reads `package.json` only for entries it doesn't list yet and appends their answers. It skips the record and reads every `package.json` when the record holds more than 64 lines per package the install needs. A line that isn't whole counts as missing. `gc` drops the lines of removed entries ([ADR 0011](adr/0011-record-install-scripts-per-store-entry.md)). |
| `v2/trash` | Replaced and removed folders waiting for deletion. |
| `v2/kept` | Package folders that changed while npm-reflink replaced them and couldn't be put back. The install warns with the path of each one, and nothing deletes them ([ADR 0023](adr/0023-copy-shared-files-before-npm-needs-them.md)). |

- A Store Entry never changes after Ingestion.
- On a store miss, npm-reflink first unpacks the tarball from npm's cache, `_cacache`. What the cache lacks is downloaded by the [Fast-Path Prefetch](#fast-path-prefetch), or by npm.
- `npm-reflink gc` deletes entries, Packument Indexes and saved npm answers that no install used recently.
- `npm-reflink verify` checks every Store Entry on demand against its Entry Record and npm's cache, and `npm-reflink verify --repair` removes or rebuilds damaged entries.

### Checking Store Entries

[Ingestion](adr/0012-check-store-entries-against-a-record.md) appends a record of paths, types, sizes, permissions and timestamps. The background checker files those records separately so installs avoid writing one extra file per package.

1. Installs list used entries in `v2/pending-checks/`. After npm exits and the store sits idle for five seconds, one low-priority process per store checks them. New installs pause it. Interrupted work resumes after a later install.
2. The checker compares directory listings and `stat` data. Changed timestamps or permissions trigger a content comparison against npm's cached tarball or recorded hashes. It updates matching records and adds hashes on a build's first check.
3. It restores permissions silently, including on shared files. Added execute bits stay and become part of the record.
4. Damaged entries move aside. npm-reflink rebuilds from cache or downloads on the next install. Git preparation and build scripts may run again. It drops all saved builds because any could depend on damaged files. If the checker cannot move a saved build or finish scanning the records, it replaces the Build Cache key before setting the damaged entry aside. The old builds can stay on disk, but later installs look them up under different addresses. This also covers a damaged build that cannot itself move. If the key update fails, the checker stops and keeps the claimed list. The next checker retries that list with the original install start times, even if a repaired dependency has since left the store.

The Git Memo and Build Cache initially share the 32-byte key in `v2/git/hmac-key`. The first failed cleanup replaces that file atomically with the prefix `npm-reflink-keys-v1`, the original 32-byte Git Memo key and a new random 32-byte Build Cache key. Older versions that only understand a single key cannot use either cache after this change.

An entry without a record still qualifies for reuse. Its first check compares it to the cached tarball if available. Otherwise the checker records the current state and can't detect earlier damage.

### What the check can miss

- Before the check runs, several installs can receive damaged files. Short CI jobs may end before it starts. Follow the [repair warning](usage.md#damaged-packages-in-the-store) to reinstall affected projects.
- A read-only store prevents repairs and reports. An edit that preserves size and timestamp can escape the quick check. [Verify the whole store](usage.md#verify-the-package-store) to read every file.
- Preserve timestamps to the second when archiving the store. Otherwise the checker must unpack packages again. Without npm's cache it treats them as damaged. Unchecked builds can be lost too.

### Store Entries after a power loss

A crash can leave a file full of zeros with the expected size. [ADR 0014](adr/0014-distrust-unsynced-entries-after-a-reboot.md) explains how npm-reflink handles that risk.

1. Before publishing the first new entry, an install writes a boot marker in `v2/sync`. Installs never wait for a disk sync.
2. After 60 idle seconds, the checker syncs the filesystem, records confirmed entries and removes the marker.
3. A previous boot's marker triggers checks before reuse. Copied markers have different inode numbers or creation times and don't count.
4. The install keeps confirmed entries and those with matching hashes. It unpacks or downloads other required packages again. Unchecked builds run again. The background checker handles unused entries later.

The first install after a crash can therefore cost about as much as a first install with a warm npm cache. These cases remain outside that protection:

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
    registry["npm registry"] -->|"Fast-Path Prefetch or npm"| cache["npm cache (_cacache)"]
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
| `crates/npm-reflink-cli/src/` | The `npm-reflink` binary. `cli.rs` defines the commands. `fast_path/` runs a Fast-Path Install for the hook. `run_scripts.rs` runs lifecycle scripts for the hook; it talks to it over [a socket](worker-protocol.md#run-scripts). `worker/` is the stdio worker of the Extract Hook; [the worker protocol](worker-protocol.md) defines its requests. `admin/` holds `enable`, `disable`, `status`, `verify`, `gc`, `doctor` and the shell profile. `admin/scratch/` copies a project and installs the copy for `doctor --benchmark` and `doctor --parity`, and `admin/parity/` compares the two installs. `hook/` renders the hook files and writes them. `progress.rs` draws the progress display during `fast-path`. |
| `crates/npm-reflink-cli/hook/` | The hook's JavaScript, bundled by `crates/npm-reflink-cli/build.rs`. See [The hook bundle](#the-hook-bundle). |
| `crates/npm-reflink-core/src/` | Planning and the Package Store, with no CLI and no Node. See the table below. |
| `crates/npm-reflink-fs/src/` | Materialization. `materializer/` clones, hardlinks or copies a Store Entry. `probe.rs` picks the backend for a filesystem. `swap/` stages a tree, swaps it into `node_modules` under the project lock, and clears what an interrupted install left (`recover.rs`). `sys/` holds the platform syscalls. |
| `crates/npm-reflink-fetch/src/` | The HTTPS client the binary downloads tarballs with: `ureq` and `rustls`, with a connector that tries addresses as Node does (`connect.rs`) and a DNS cache (`dns.rs`). |
| `crates/npm-reflink-lint/` | `cargo repo-lint`, which enforces file size, the comment ban and module layout ([rules](agents/rust.md#module-layout-and-the-repo-linter)). |
| `crates/npm-reflink-testing/` | The temp folder every crate's tests use ([why](agents/testing.md#leave-nothing-behind)). |

| `npm-reflink-core` module | What it does |
| --- | --- |
| `eligibility/` | Decides whether an install can take the Fast-Path Install, gives the reasons when it can't, and builds the plan. It reads npm config and CLI flags, checks lockfile and manifest sync (`followed_manifests.rs` covers an [older lockfile](install-details.md#npm-ci-with-an-older-lockfile)), engines, links, Git and registry entries. |
| `fast_path/` | Runs the Fast-Path Install: Store Entries for each planned node, staging, scripts, updates in place, publication and rollback. `publish/leftovers.rs` finds what npm leaves [after a failed script](install-details.md#scripts), and `unpackaged.rs` lets the next install build on that. `linked_folders.rs` finds the `node_modules` of [linked folders](install-details.md#links-to-local-folders), and `run/recovery.rs` clears what an interrupted install left in them. `prefetch_session/` stages packages while the Fast-Path Prefetch downloads. `native_fetch/` downloads tarballs through the `RegistryClient` trait (`registry_client.rs`) and writes them to npm's cache and the Package Store. |
| `lockfile/`, `hidden_lockfile/`, `extraneous/`, `reconcile/` | Reads and writes `package-lock.json` and the Hidden Lockfile, handles `extraneous` entries, and compares an existing tree with the plan. |
| `resolver/` | [In-Process Resolver](#in-process-resolver). `eligibility/project_dir/resolve_here.rs` checks config and `fast_path/run/resolve_here.rs` runs it. |
| `resolver/fresh.rs`, `pick.rs`, `read_ahead.rs` | Check cached metadata, select versions and read ahead. |
| `resolver/dependencies.rs`, `tree/`, `queue.rs`, `repeats.rs` | Follow manifest order, track pending work and detect cycles that prevent resolution. |
| `resolver/peer_sets.rs`, `can_place.rs`, `peers_fit.rs`, `place.rs`, `explain/` | Load peers, choose placements and explain overrides. |
| `resolver/flags.rs`, `saved.rs` | Compute dependency flags and read or write the project lockfile. |
| `overrides/`, `linked/`, `ideal_tree/`, `bundle_synthesis/` | npm's tree rules: `overrides`, the store keys of `install-strategy=linked`, dependency flags and bundled dependencies. |
| `store/`, `store_lock.rs`, `maintenance/` | The Package Store layout, Ingestion, Store Entry lookup, Entry Records (`store/record/`), which entries reached the disk (`store/sync/`), repairs, trash, the Store Lock and `gc`. `store/sys/` holds the ownership, ACL, boot id, sync and bulk listing syscalls. |
| `lifecycle/` | Runs lifecycle scripts as npm does: the environment, the phases and their concurrency, and the root project's scripts ([ADR 0019](adr/0019-run-lifecycle-scripts-without-npm.md)). |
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

#### Startup and module loading

`build.rs` hashes the bundle. The loader uses `hook-main-<digest>.cjs` and a V8 cache keyed by Node version, platform, architecture and tag. With no other options the tag hashes Node's path. Otherwise it uses V8's version and flags. V8 rejects incompatible caches.

The first install writes the cache at exit. Compiling from scratch costs about 2 ms per npm start. Only the first part loads for ordinary lockfile installs. When a first install falls back to npm or downloads through Node, the first part writes a `partial` cache until a clean Fast-Path install replaces it with the main cache. The [second part](adr/0020-compile-the-hook-in-two-parts.md) compiles from the same text on demand and uses separate `later` and `later-used` caches. `hook.lock` protects updates and cleanup.

The hook mirrors npm's argument-free `enableCompileCache()` call before loading npm modules. Otherwise modules loaded early would miss Node's [compile cache](https://nodejs.org/api/module.html#module-compile-cache). An npm or Node upgrade can make the first run slower.

On macOS, writing hundreds of cache files at exit [cost more than it saved](../.out-of-scope/background-compile-cache.md). There, and on paths needing only a few modules, the hook enables caching only if npm's installer is already cached. A run needing no npm modules skips it entirely.

`npm-patches/module-search.cjs` reads each npm folder once and answers `Module._findPath` requests inside npm. Node handles other paths and child processes. The hook skips Windows, missing or patched functions and commands that can replace npm itself.

The same conditions apply to `load-when-used.cjs`. It defers `sigstore`, `tar`, `glob`, `socks-proxy-agent`, `http-proxy-agent`, `https-proxy-agent`, `npm-packlist`, `@npmcli/git`, `@npmcli/run-script` and Arborist's `query-selector-all.js` until needed. Each patch requires exact known references in its caller, and for `socks-proxy-agent` the exact protocol list in the target module.

#### Editing the bundle

`hook/loader.cjs` is the loader that `npm-reflink enable` installs as `~/.npm-reflink/hook.cjs`. The hook itself, `hook-main-<digest>.cjs`, is built from the fragments under `hook/main/`:

- `build.rs` writes the version header and `'use strict';`, then joins fragments in `hook/main.order` into `$OUT_DIR/hook.bundle.cjs`. `src/hook/` embeds the result and fills placeholders.
- The build escapes non-ASCII text as `\uXXXX`. A single character outside Latin-1 would double V8's storage per character. The build rejects non-ASCII in `String.raw` and on lines with `//`.
- Removing indentation preserves line numbers and reduces reads. Without a code cache, compiling each KB takes V8 about 17 µs.
- The bundle is one script with one top-level scope, as if the hook were one file. Fragments hold only top-level declarations and never `require` each other. A function in one fragment calls a function in another by name.
- A blank line in `main.order` separates the first part from the later part. `build.rs` wraps the later part in the function `npmReflinkLaterPart`, passes it the functions, classes and constants of the first part and returns its own. The first part calls them as `laterPart().name` (`entry/later-part.cjs`), and `cargo repo-lint` rejects any other use. Put a fragment into the first part only if an install from `package-lock.json` runs it.
- Top-level `function` declarations are hoisted, so calls between fragments at run time work in any order. Top-level `const` and `let` bindings stay in the temporal dead zone until their fragment runs, so an expression evaluated at load may use only bindings from fragments earlier in `main.order`. Moving a fragment in the manifest changes the load order.
- Module state, such as `fastPathFailed`, `packumentIndexState` and `npmStderrColor`, is one top-level binding that every fragment shares. Never declare a top-level name another fragment declares, and never shadow module state in a function. `build.rs` rejects duplicate top-level functions.
- `prelude.cjs` comes first. It holds the version, binary, binary size, supported npm major and minimum npm version placeholders, and `const RECORDED_BIN` stays on one line, because `scripts/release/verify-package.sh` matches it.
- `entry/main.cjs`, the `npmReflinkHook` IIFE that runs the hook, comes last in the first part, followed only by `exports.cjs`, the test-only `module.exports`.
- To add a fragment, create the file and add its path to `main.order`. `cargo build` and `cargo repo-lint` fail on a fragment the manifest doesn't list.

| `hook/main/` directory | What it does |
| --- | --- |
| `cli/` | Parses the npm command and decides which commands the hook acts on. |
| `ui/` | Warnings, the progress display, the patch to npm's spinner ([ADR 0009](adr/0009-one-progress-display-drawn-by-whoever-runs.md)) and the install summary. |
| `config/` | Reads npm's config and the toolchain inputs that keys and child processes need. |
| `worker/` | The client for `npm-reflink worker`. |
| `git-memo/` | Git Memo keys, and the request that finds out where npm would get a Git dependency. The Fast-Path sessions and the Extract Hook share it. |
| `fast-path-install/` | The client for `npm-reflink run-scripts`, rollback, and what runs scripts through npm's lifecycle code instead: root lifecycle scripts, the phases and concurrency of dependency scripts and the bin phase. |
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
