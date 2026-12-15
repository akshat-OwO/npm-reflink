# How it works

npm-reflink runs inside npm. It builds `node_modules` from a machine-wide Package Store and leaves the network to npm.

[GLOSSARY.md](../GLOSSARY.md) defines the capitalized terms. [Platforms and limitations](platforms.md) lists what each platform supports and when npm-reflink falls back to npm.

## The hook

- `npm-reflink enable` writes `~/.npm-reflink/hook.cjs` and adds `--require <hook>` to `NODE_OPTIONS` in your shell profile.
- `hook.cjs` is a small loader. The hook itself is `hook-main-<digest>.cjs` next to it, named after a hash of its contents. The loader compiles it from a V8 code cache, `hook-main-<digest>.cjs.<node version>-<platform>-<arch>-<V8 tag>.v8cache`, which the first install the hook serves on that Node and set of V8 flags writes at exit. Compiling the hook without the cache adds about 2 ms to every npm start. The loader checks `NPM_REFLINK=0` and npm's entry point first, so other Node processes read nothing more. `npm-reflink` holds `hook.lock` while it writes these files and removes other versions' files.
- Node loads the hook in every process. The hook returns at once unless the process is npm.
- It acts on these npm commands:

  | Command | What the hook does |
  | --- | --- |
  | `ci`, `clean-install` | Tries the Fast-Path Install, then falls back to the Extract Hook. |
  | `install`, `i`, `add` | Same as `ci`. Package names on the command line, as in `npm install lodash`, always fall back to the Extract Hook. |
  | `update`, `up`, `upgrade` | Extract Hook only. |
  | Anything else | Nothing. |

- If the hook or the binary fails, npm installs as it would without npm-reflink.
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
- **An existing tree.** `npm install` over a `node_modules` that matches its Hidden Lockfile, as after `git pull` brings a new `package-lock.json`, updates the tree in place. It adds, replaces and removes only the packages whose lockfile entries changed, keeps the others as they are, build output included, and prints npm's summary of what it added, removed and changed. npm installs instead when the root project or a workspace has lifecycle scripts and `--ignore-scripts` is off, when a package being added or replaced has install scripts, under `install-strategy=linked` on an npm whose linked tree npm-reflink can't update in place (npm 10, for example), or when a workspace link or a bundled dependency changes.
- **An out-of-date or missing lockfile.** When `npm install` finds `package-lock.json` missing or out of sync with `package.json`, npm's Arborist resolves the tree as usual. The Fast-Path then installs the tree Arborist resolved, into an empty `node_modules` or in place, and Arborist saves `package-lock.json` itself. npm installs instead when a package being added or replaced has install scripts, when the root project has `dependencies` scripts, with `npm install <pkg>`, `--json`, `--long`, `--dry-run`, `--package-lock-only` or a workspace filter, when `node_modules` doesn't exist yet and packages are still downloading, over an existing `install-strategy=hoisted` tree whose Hidden Lockfile lists an orphaned `extraneous` entry, and under `install-strategy=linked` where an existing linked tree goes to npm. Set `NPM_REFLINK_POST_RESOLVE=0` to send these installs to npm.
- **Dependencies npm resolves again.** When a dependency of the root project, a workspace, or a linked folder is missing from the lockfile or outside its range, npm's Arborist resolves it again and may dedupe other packages. The same goes for a peer dependency of any package the root project reaches when a required peer is missing, when the peer is outside its range or locked in that package's own `node_modules`, as a lockfile written with `--legacy-peer-deps` can leave it, or when npm-reflink can't check its range, such as `^019.0.0`, which npm reads loosely. On npm 10 and npm 11.0 to 11.1, the same goes for a dependency or peer dependency outside its range that a nested `overrides` rule should cover: these npm versions give a package's dependencies the overrides the package had when npm loaded it from the lockfile, so a rule nested under a package that npm loads later doesn't reach them. npm-reflink follows that load order, workspaces and their links included. In a project that links a folder that isn't a workspace, npm-reflink can't follow it, so npm resolves each such dependency. A dependency of the package a rule names at the top of `overrides` is the exception when that package sits at the top of `node_modules`, such as `b` of `a` under `{ "a": { "b": "2.0.0" } }`: npm gives it the rule in any order. Arborist settles each one as plain npm does: it can install a missing peer, change other packages in the tree, print an `ERESOLVE` warning, or fail with an `ERESOLVE` error before `node_modules` changes. A missing optional peer stays absent, as with plain npm. For `npm ci` as for `npm install`, Arborist resolves the tree first, and the Fast-Path then installs the tree it resolved. `npm ci` still empties `node_modules` and keeps `package-lock.json` as it is.
- **Extraneous entries.** Lockfile entries marked `extraneous` get what your npm gives them. `npm install` leaves them out and saves `package-lock.json` without them, after the dependency scripts, as npm does. `npm ci` leaves them out on npm 11.11.1 and later and installs them on older npm. An extraneous entry whose parent folder has no entry of its own is never installed and stays in `package-lock.json`, as with npm.
- **The old tree.** A replaced `node_modules` of 16 or more packages moves to `<store>/v2/trash/`, and a detached process deletes it after npm exits. Set `NPM_REFLINK_SYNC_DELETE=1` to delete it before npm exits.
- **Scripts.** Lifecycle scripts run through npm's own lifecycle code. The Script Policy of your npm version decides which dependency scripts run.
- **Output.** On a terminal, npm-reflink prints its own install summary in place of npm's. Piped output gets npm's usual summary line.
- **Progress.** Where npm shows its spinner (a terminal, not CI, `progress` on, `loglevel` not `silent`), npm-reflink shows what the install is doing instead. Each finished step gets a line, and the running step gets a live line, with a bar when its total is known. Nothing appears in the first 200 ms, and the display is cleared before the summary prints, so your scrollback keeps only the summary. When npm installs, the display follows npm's steps: resolving, adding packages, running scripts.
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
- With a lockfile, it starts downloading the locked tarballs right away.
- A wrong guess costs one request. Arborist still resolves on its own and writes the same `package-lock.json`.

Resolution Prefetch is off with `--offline`, `NPM_REFLINK_RESOLVE_PREFETCH=0`, or `NPM_REFLINK_PREFETCH=0`.

npm also repeats work while it resolves: it checks every version range for a Git URL, parses each range again for every published version it compares, and picks a version for the same dependency more than once. The hook wraps npm's own `hosted-git-info`, `semver` and `npm-pick-manifest` so each repeat costs a lookup. The wrappers return the same results and errors as npm's functions.

## Built dependencies

Dependencies with `preinstall`, `install`, or `postinstall` scripts often redo the same work on every install, such as a node-gyp build. npm-reflink keeps what those scripts produce, on both the Fast-Path and npm's normal path.

- After the scripts succeed, the worker saves each built package folder as a Built Store Entry.
- A later install with the same key restores that entry and skips the package's scripts.
- The key covers the package's integrity, its resolved dependency graph, the npm and Node versions, the platform, `NODE_ENV`, and npm's resolved config. The project's location is not in the key, so worktrees share builds.
- The root project's scripts, workspace scripts, and scripts the Script Policy blocks always run as usual.

A restored build skips anything the script did outside its own package folder. For example, Cypress and Puppeteer download a browser into `~/.cache` from `postinstall`.

If you delete that cache, run the package's own install command, such as `npx cypress install`, or set `NPM_REFLINK_BUILD_CACHE=0`.

## Git dependencies

For a Git dependency, npm clones or downloads the repository, runs `npm install` and `prepare` in it, and packs the result, on every install. npm-reflink keeps that packed result.

- The first install prepares the dependency through npm's own pacote. The worker stores the result and records it in the Git Memo, `<store>/v2/git`.
- A later install with the same key materializes the stored result. No `git` process runs, and no `prepare` runs.
- The key covers the commit, whether npm used the host's tarball or a clone, the npm and Node versions, the platform, `NODE_ENV`, `ignore-scripts`, and the config the inner `npm install` resolves.
- For GitHub, GitLab, and Bitbucket, a hit still makes one tarball request, to learn which source npm would use.

Set `NPM_REFLINK_GIT_CACHE=0` to let npm prepare every Git dependency on every install. [ADR 0005](adr/0005-prepare-git-dependencies-before-npm-loads.md) explains how the Fast-Path prepares Git dependencies before npm loads.

## Package Store

The Package Store lives in `~/.npm-reflink`, or in `$NPM_REFLINK_DIR`.

| Path | Holds |
| --- | --- |
| `v2/packages` | Read-only Store Entries, keyed by SHA-512 integrity. Used where Materialization may hardlink. |
| `v2/writable-packages` | Store Entries with npm's file modes. Used on macOS APFS, where Materialization clones whole directories ([ADR 0004](adr/0004-writable-store-entries-on-cow-stores.md)). |
| `v2/entries`, `v2/writable-entries` | Store Entries from builds up to v0.3.0, which marked every declared bin executable. An install adopts an entry only when its modes match the tarball's, and `gc` removes the rest ([ADR 0007](adr/0007-store-entries-keep-tarball-bin-modes.md)). |
| `v2/integrity` | The integrity memo. |
| `v2/git` | The Git Memo. |
| `v2/trash` | Replaced `node_modules` trees waiting for deletion. |

- A Store Entry never changes after Ingestion.
- On a store miss, npm-reflink first unpacks the tarball from npm's cache, `_cacache`. npm-reflink never goes to the network itself ([ADR 0002](adr/0002-delegate-network-fetches-to-npm.md)).
- `npm-reflink gc` deletes entries that no install used recently.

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
