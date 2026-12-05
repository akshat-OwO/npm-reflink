# How it works

npm-reflink hooks into npm from the inside. It loads into every Node process through `NODE_OPTIONS`, does nothing unless the process is npm installing packages, and then builds `node_modules` from a machine-wide Package Store. [GLOSSARY.md](../GLOSSARY.md) defines the capitalized terms.

## The hook

`npm-reflink enable` writes a small preload script to `~/.npm-reflink/hook.cjs` and adds `--require <hook>` to `NODE_OPTIONS` in your shell profile. Node loads the hook in every process. The hook returns at once unless the process is npm running `ci`, `clean-install`, `install`, `i`, or `add`. For `update`, it installs only the Extract Hook. [ADR 0001](adr/0001-node-options-interception.md) explains why it uses `NODE_OPTIONS`.

If the hook or the binary fails, the install falls back to plain npm.

## Fast-Path Install

Before npm's Arborist loads, the hook asks the `npm-reflink` binary two things. Is `package-lock.json` (lockfile version 2 or 3) in sync with `package.json`? Is every package in it a registry package with a known SHA-512 integrity, or a Git dependency pinned to a commit? An entry without an `integrity`, or with only a `sha1-` one, can still qualify; see [Lockfile entries without a SHA-512](#lockfile-entries-without-a-sha-512). For Git dependencies, see [Git dependencies on the Fast-Path](#git-dependencies-on-the-fast-path).

If both answers are yes and every package is already in the Package Store (or in npm's cache, from which the binary adds it to the store), the binary writes the whole `node_modules` tree, the `.bin` links, and npm's Hidden Lockfile (`node_modules/.package-lock.json`). It then swaps the new tree into place in one step. When an existing `node_modules` with at least 16 packages is replaced, the binary moves the old tree into `<store>/v2/trash/` in one rename and spawns a detached process to delete it after `npm` returns; `npm-reflink gc` sweeps any leftovers if that process is killed. Small trees, cross-filesystem stores, and installs with `NPM_REFLINK_SYNC_DELETE=1` delete synchronously instead. The hook runs the lifecycle scripts npm would run, using npm's own lifecycle code. On a terminal, while a cold install downloads tarballs, it shows a one-line download count, unless npm's `progress` is off (`--no-progress`). Ctrl-C during the downloads stops the install at once and leaves `node_modules` unchanged. It then prints npm-reflink's install summary in place of npm's: the logo, the npm-reflink and npm versions, the direct dependencies installed, and how many packages came from the Package Store or were downloaded. `--silent` shortens it to one line, and npm's `color=false` or `NO_COLOR` turns its color off. With output piped or redirected, it prints npm's usual summary line instead. Either way it reports the deprecated packages npm would warn about, from the `deprecated` field npm records in `package-lock.json`: as `npm warn deprecated` lines on stderr, or as `warn:` lines in the install summary. It escapes control characters and, on npm 11 and 12, redacts credentials in those messages, as npm's own output does. Like npm, it shows them only at `loglevel` `warn` and above. If Ctrl-C (or `SIGTERM`/`SIGHUP`) stops the install while dependency scripts run, the hook rolls the new tree back, as npm does, so the next install runs those scripts again. On a terminal, an interrupted install ends with a line that says how long it ran and what state `node_modules` is in, for example `✗ interrupted after 3.2s · node_modules rolled back`.

Which dependency scripts run follows the Script Policy of the npm version in use. npm 10 runs every install script unless `ignore-scripts` is set. It doesn't know the npm 11 keys `allow-scripts`, `strict-allow-scripts`, `dangerously-allow-all-scripts`, `allow-scripts-pending`, and `allow-scripts-pin`, so on npm 10 the Fast-Path Install ignores them in `.npmrc`, `npm_config_*` variables, and flags after the npm command, as npm 10 does. Given before the command, as in `npm --allow-scripts=esbuild ci`, such a flag still sends the install to npm's normal path. npm 11 and 12 apply `allowScripts` and these keys.

Root `overrides` in `package.json` are checked against the locked tree, because `npm ci` rejects a lockfile that the overrides would change. The check reads keys of the form `name` or `name@<semver range>`, nested objects with an optional `.` value, and values that are a semver range, `*`, a `$name` reference to a root dependency, or an `npm:` alias. When several keys at one level name the same package, as in `"glob@10"` and `"glob@11"`, the first key in `package.json` order that matches a dependency wins, as in npm, unless one of them has nested overrides. Version-qualified selectors (`name@<semver range>`) that replace a dependency with a different major version stay on the Fast-Path on npm 11.2+ and 12+ (whose `getEdgeRule` matches `edge.rawSpec`), and on npm 10 and npm 11.0–11.1 (whose `getEdgeRule` matches the already overridden `edge.spec`) whenever the replacement still intersects the selector or the edge's reload count during `loadVirtual` is deterministically even without any ancestor or dependency path carrying a same-name override rule. When a locked package with dependencies is reached through multiple unrelated override contexts, non-conflicting contexts (whose rulesets don't define incompatible ranges for the same key) stay on the Fast-Path on npm 10, npm 11.6.4+, and npm 12+ and every overridden edge is checked against both the incoming contexts and their nearest common ancestor; genuinely conflicting contexts—and any incomparable pair on npm `11.0.0`–`11.6.2`, whose Arborist rejects incomparable override contexts structurally, or any non-empty root `overrides` on npm `11.6.3`, whose `Edge#error` calls `doOverrideSetsConflict` without guarding `this.#to.overrides`—fall back to npm. A key of `*` names a package called `*`, so npm 10, 11, and 12 never apply it or its nested overrides, and the check ignores their values. Any other override syntax, such as a dist-tag or `git` value, sends the install to npm's normal path.

`legacy-peer-deps=true` (via `.npmrc`, `npm_config_legacy_peer_deps`, or `--legacy-peer-deps`) is eligible when omitting `peerDependencies` edges neither prunes any locked package nor changes any `dev`, `optional`, `devOptional`, or `peer` flag recorded in `package-lock.json`. Lockfiles that were generated without `legacy-peer-deps` and carry peer-only entries or flags that depend on peer edges fall back to npm so `node_modules`, the Hidden Lockfile, and `package-lock.json` stay identical.

Bundled dependencies (`bundleDependencies` / `bundledDependencies` and `inBundle: true` entries, inside either registry tarballs or cached Git dependencies) are eligible on the Fast-Path. Bundled children are validated against their enclosing bundler's Store Entry rather than fetched independently from the registry, and the enclosing bundler is materialized with private files on hardlink stores so bundled `.bin` links, bundled lifecycle scripts, and non-bundled nested dependencies placed alongside them never mutate a shared Store Entry. Bundled `.bin` links and lifecycle scripts follow `rebuild-bundle` (`--no-rebuild-bundle` skips both, as in npm), `ignore-scripts`, and the active npm version's Script Policy (running on npm 10 and npm 11, and skipped on npm 12+ unless `--dangerously-allow-all-scripts` is set, never reported as unreviewed). If a bundler's Store Entry does not match the bundled tree in `package-lock.json`, contains a nested `npm-shrinkwrap.json` or symlink, or uses workspace `bundleDependencies`, the install falls back to npm. A lockfile can declare a bundler's `bundleDependencies` without listing the packages inside its tarball (`npm install --package-lock-only` writes one when npm's cache path goes through a symlink, such as macOS's `/tmp`). `npm ci` then takes those packages from the bundler's Store Entry, as npm takes them from the tarball: it records them in the Hidden Lockfile with the dependency flags npm computes for them and leaves `package-lock.json` unchanged. It falls back to npm when a bundled package would change another package's flags, when npm would prune a package the bundle shadows, when a bundled path is also in the lockfile, and when the root has `overrides`. `npm install` falls back, so npm adds the bundled packages to `package-lock.json`.

Anything the check doesn't cover sends the install to npm's normal path, with the Extract Hook, before `node_modules` changes. Some examples:

- unsupported flags or config
- package names on the command line, as in `npm install lodash`
- `install-strategy=linked`
- nested shrinkwraps (`npm-shrinkwrap.json` inside a dependency)
- root `overrides` the check can't verify
- npm 12 manifest extensions

On a terminal, npm-reflink's install summary stays in place of npm's on this path too, and on `npm update` and with `NPM_REFLINK_FAST_PATH=0`. It names npm as the installer, gives the reason for the fallback, and counts the packages the Extract Hook served from the Package Store. npm's audit and funding lines still follow it. npm rolls an interrupted install back only once the step it is in finishes, which can mean every download. So if Ctrl-C (or `SIGTERM`/`SIGHUP`) arrives while npm writes packages, the hook undoes npm's changes itself at once: it moves the packages npm added or changed aside for a detached process to delete, and moves the ones npm set aside back. During dependency scripts, no further script starts and npm's own rollback runs. Either way, on a terminal, the hook prints the same interrupted line as on the Fast-Path. `npm ci` empties `node_modules` before it installs, so after an interrupted `npm ci` the line says to run it again. Run with `NPM_REFLINK_DEBUG=1` to see the full reason. A real install stops at the first reason it finds. To list every reason, run `npm-reflink plan --all-reasons` (see [Find out why an install falls back](usage.md#find-out-why-an-install-falls-back)).

### Packages missing from the Package Store and npm's cache

When some registry packages are in neither the Package Store nor npm's cache, for example after a lockfile change adds or bumps a few packages, or on the first install on a machine, the Fast-Path still does the install. It changes nothing on disk until those packages are in the store:

1. The binary answers the hook with the missing packages.
2. The hook loads npm's config with npm's own `@npmcli/config`, as npm builds it, and fetches only those tarballs with npm's own pacote, the way Arborist would fetch them: the spec `<folder name>@<resolved>`, the lockfile's `resolved` and `integrity`, and on npm 11 and 12 `allowRemote: 'all'` for a registry tarball. pacote checks the integrity and writes each tarball to npm's cache, as it does in a normal install. Registry, proxy, certificate, and auth settings all come from npm's config.
3. As soon as a tarball is in npm's cache, the worker adds it to the Package Store, while the other downloads continue. pnpm overlaps fetching and unpacking the same way. Waiting for every download before unpacking would make a first install slower than npm's. A tarball that passes 1 MiB while it downloads is unpacked as its bytes arrive instead, as npm extracts a download: the hook pipes it to `npm-reflink ingest-stream`, which hashes it while unpacking into a staging folder and publishes the Store Entry only if the SHA-512 matches. pacote still writes the tarball to npm's cache. Without this, a 45 MB tarball would add a second of unpacking after its last byte arrives.
4. The binary runs again and does the install as described above. If a package is still missing, it falls back to npm.

A project with Git dependencies gets the same treatment, in one round with its Git dependencies: the hook first builds their Git Memo keys, then fetches the missing registry packages while it prepares any Git dependency that has no usable record. See [Git dependencies on the Fast-Path](#git-dependencies-on-the-fast-path).

If a fetch fails, for example with a 404, an integrity error, or no network, the hook waits for the other fetches to end, then sends the install to npm's normal path before `node_modules` changes, and npm reports the error as it would without npm-reflink. The hook's fetch doesn't apply npm's `fetch-retries`; npm's own install retries. A failed fetch therefore costs one extra request, or two after an integrity error, which pacote retries once by itself.

A package is fetched only when the hook can repeat exactly the request npm would make. Otherwise a missing package sends the install to npm, as before:

- an entry whose SHA-512 was found locally (see [Lockfile entries without a SHA-512](#lockfile-entries-without-a-sha-512)), or without `resolved`
- a `resolved` URL that `replace-registry-host` rewrites to another registry
- an alias whose folder name and package name map to different registries

`npm install` over an existing `node_modules` that doesn't match the lockfile goes to npm's normal path before the Package Store is checked, so it never fetches this way. To keep a missing package or Git dependency a fallback to npm, set `NPM_REFLINK_PREFETCH=0`.

### Lockfile entries without a SHA-512

Old lockfiles and some tools leave out `integrity` or `resolved` for some entries, or record only a `sha1-` integrity. The Fast-Path Install looks up the SHA-512 for those entries on this machine, and it never contacts the registry. It reads only what npm itself would read for the entry:

- **An entry without `resolved`.** npm reads the packument and fetches the tarball it names. npm-reflink tries the integrity memo in the Package Store (`<store>/v2/integrity`), then the package's packument in npm's cache, if npm fetched it before. It reads the one cache index entry for the packument URL, as npm would build it from the scope's registry, and takes `dist.integrity` for the locked version.
- **An entry with `resolved` and no `integrity`.** npm downloads `resolved` directly and never reads the packument, so npm-reflink never reads it either. The only sources are npm's cached response for that URL and the memo. npm's cache records the SHA-512 of what it downloaded under the URL. npm-reflink reads that one index entry and checks that the tarball is still in the cache. When npm's cache has a record for the URL, that record decides over the memo. If the memo has the same SHA-512 as that record, the memo is enough, even when the tarball itself is gone from npm's cache, and the Fast-Path installs from the Store Entry when the Package Store has it. Otherwise anything short of a clean hit falls back to npm: a missing tarball, an integrity npm-reflink can't read, or a response npm might not reuse. If npm hasn't cached the tarball, it needs the network anyway.

When npm installs such an entry on its normal path, the Extract Hook bridges it after npm extracts it. The worker adds the package to the Package Store from the tarball npm just wrote to its cache, never from the extracted folder, and records its SHA-512 in the memo. For a `sha1-` entry fetched from `resolved`, pacote checks only the SHA-1, so the worker hashes the cached tarball once to learn the SHA-512. npm never waits for this work: it runs alongside the rest of the install, and the worker finishes whatever is still queued after npm exits. The next Fast-Path Install then serves those packages from the Package Store. An install started while the worker is still busy finds the SHA-512 and the package in npm's cache instead, as it would without bridging. If npm's cache doesn't have the tarball, nothing is stored.

None of these lookups scans the cache. If `replace-registry-host` sends npm to another URL than `resolved`, for example after you switch `registry` to a mirror, the memo and the cache are read under the URL npm fetches. The lockfile keeps its own URL. If npm-reflink can't work out that URL exactly, for example a path that would make npm fetch from another host, the entry falls back.

A cached tarball counts only if npm would reuse it for this install without asking the registry again. If the registry's response carries a `Vary` header naming a request header npm sends, such as `User-Agent`, npm reuses it only while that header is unchanged. npm-reflink can't predict that value, so the entry falls back, even if the memo has a record for the URL. The Extract Hook doesn't record such a tarball in the memo, though it still adds it to the Package Store, keyed by the SHA-512 of its contents. A `Vary` on a header npm never sends with a tarball request, such as `Accept-Encoding`, doesn't stop the Fast-Path. registry.npmjs.org sends no `Vary` on tarballs.

A `sha1-` entry gets a SHA-512 only after npm-reflink hashes a cached tarball and its SHA-1 matches the lockfile's. npm-reflink then records the pair in the memo.

An entry without `resolved` needs a `version`. npm fetches it by name and version from the scope's registry, so the packument URL is the one npm uses. If `before` or `min-release-age` sets a cutoff, npm could reject that version, so these entries send the install to npm's normal path. npm-reflink reads those two keys the way npm does: within one config file an explicit `before` wins over `min-release-age`, `min-release-age=null` sets nothing, and `min-release-age=0` clears a cutoff from a lower-priority source. npm 10 has no `min-release-age`.

The Fast-Path Install writes the lockfile entry and the Hidden Lockfile exactly as npm does: `integrity` and `resolved` stay missing, or stay `sha1-`. `npm_package_integrity` and `npm_package_resolved` in lifecycle scripts match npm too.

When no source has the SHA-512, the install falls back, and `plan --all-reasons` lists the entry with the reason, for example `missing integrity: no integrity memo, and no cached packument`.

One difference from npm is accepted. npm checks whether its cached packument is still fresh and asks the registry again when it isn't. npm-reflink uses the cached packument and the memo at any age. A published version's tarball can't change on the public registry, so the result is the same. A private registry that lets you publish the same version again with new contents can make the two differ. To get npm's behavior for one install, run it with `NPM_REFLINK=0`. To stop it for good, give those lockfile entries a SHA-512 `integrity`. `npm install` doesn't add a missing one, so you need to regenerate the lockfile or edit it.

### Built dependencies

A dependency's `preinstall`, `install`, and `postinstall` scripts often do the same work on every install. node-gyp compiles the same C++ code again, and a `postinstall` downloads the same binary again. The Fast-Path Install keeps what those scripts produce, the way pnpm's side-effects cache does. An install on npm's normal path uses the same cache, with the same keys (see [Built dependencies on npm's normal path](#built-dependencies-on-npms-normal-path)):

1. On the first install, the scripts run as usual. After every dependency script has succeeded, and before any workspace or root script runs, the worker copies each built package folder into a built Store Entry. It writes the copy to a temporary sibling, renames it into place, and publishes it with the store's modes, like any other Store Entry.
2. On a later install with the same key, the Fast-Path materializes the built Store Entry in place of the package folder before any script runs, and skips that package's scripts. The package keeps its own nested `node_modules`, which the built entry never holds. A package nested inside another one's `node_modules` is restored after the outer one. If the worker stops partway, for example on a timeout, the hook puts the folder and its nested `node_modules` back as they were and npm runs the scripts. Before the worker renames anything, it tells the hook the identities (device and inode) of the folder and of the staging directory it fills, so the hook keeps an interrupted restore as a hit only when the folder at that path is the one the restore swapped in. When another install has published its own tree at that path in the meantime, the hook leaves that tree alone and npm runs the scripts on it.

`node_modules`, the `.bin` links, `package-lock.json`, and the Hidden Lockfile are the same as with plain npm.

Some scripts always run:

- the root project's scripts
- workspace packages' scripts
- a dependency whose scripts the Script Policy blocks. npm doesn't run those scripts, so there is nothing to keep. The dependency stays as it was extracted.

Nothing is served or saved when:

- `ignore-scripts` is set, or no dependency has a script to run
- npm's `umask` config clears permission bits that the process umask doesn't
- a dependency of the package resolves to a workspace, so its graph isn't fully known
- the package declares a `bin` whose target isn't in its tarball. npm links bins after `preinstall` and before `install` and `postinstall`, so it links a target a script creates only if `preinstall` created it. A hit runs no script and can't tell which links npm would make.
- the hook can't read npm's resolved config, or a value in it has a type the hook doesn't encode
- `NPM_REFLINK_BUILD_CACHE=0`

If any dependency script fails, the install fails as it does with npm and nothing is saved. When an optional dependency's script fails, npm removes that dependency, and it isn't saved either.

The worker saves a folder only if a hit would recreate it exactly. A folder isn't saved when its scripts wrote into its nested `node_modules`, left a symlink that points outside the package or at nothing, or gave a file or directory a mode the Package Store wouldn't reproduce. It also isn't saved when a script changed the mode of one of the package's bin targets: npm makes each target executable between `preinstall` and `install`, so a dependent's script that runs before that change sees the executable mode, and a hit holds only the mode the last script left. In those cases npm runs the scripts again next time. For example, on macOS node-gyp writes `build/gyp-mac-tool` with mode `0755` whatever the umask, so with a umask other than `022` a native addon built on macOS isn't saved.

The key holds everything this machine's npm passes to the scripts that can change their output:

| Input | Why |
| --- | --- |
| The package's SHA-512 integrity | Names the files the scripts start from. |
| The integrity and `resolved` the lockfile records, as a keyed digest | npm passes them to scripts as `npm_package_integrity` and `npm_package_resolved`. A `resolved` URL can hold credentials, so it is never in the key in clear. |
| The `optional`, `dev`, `peer`, and `devOptional` flags | npm passes them to scripts as `npm_package_optional` and so on. |
| A digest of the package's dependency graph | A build can read its dependencies: a header from another package, a code generator, a prebuilt binary. See below. |
| The npm version | npm's lifecycle code and its bundled node-gyp differ between releases. |
| The full Node version and `process.versions.modules` | A native build targets one Node ABI. A download can pick a binary for the exact Node version. |
| `process.platform`, `process.arch`, and the C library on Linux (glibc version or musl) | Native builds and platform-specific downloads. |
| `NODE_ENV` | Build tools read it. Unset and empty count as different. |
| npm's resolved configuration, as a keyed digest | npm exports its config to every script as `npm_config_*`. Scripts and node-gyp read it: `nodedir`, `python`, `arch`, registries, proxies, and so on. |

The dependency graph digest starts at the package and follows its `dependencies`, `optionalDependencies`, and `peerDependencies`, transitively. It resolves each name the way Node's `require` does from the package's folder. For every package it reaches, it records the integrity, whether that package's own scripts run, and which package each dependency name resolves to, or that none is installed. It doesn't depend on where the package sits in `node_modules`. The same package with the same resolved graph gets the same digest in any project, so other projects and worktrees share the build. A different version anywhere in the graph, a dependency whose scripts now run or don't, or an optional peer that is now installed gives a new key.

The config digest uses the same machinery as [Git dependencies](#git-dependencies): the hook reads the `Config` npm loaded, encodes each layer's values as a type and a payload, and never parses an `npmrc` itself. When every script the Fast-Path would run is a dependency's that the cache may serve, and npm has nothing else to do (no root or workspace scripts, no unreviewed-script or Git warnings to print), the hook serves the cache before npm loads. It keys on the `Config` it loaded with npm's own `@npmcli/config` for the Git keys, or loads one the same way, which gives the same key as `npm.load()`. It loads npm only for the scripts that missed, and saves their builds under the config npm loaded. When every build hits, npm never loads: the hook writes the Hidden Lockfile and the summary line itself, as for an install without scripts. With `timing` set, npm still loads to write its timing file. Unlike a Git dependency's inner install, scripts here run in this npm process, so the key reads every layer npm loaded: `default`, `builtin`, `global`, `user`, `project`, `env`, and `cli`. It holds each setting with the value npm resolved for it, from whichever layer set it, plus `rawEnv`, every `npm_config_*` variable of npm's process after npm exported its config, as exact strings. The Script Policy keys (`allow-scripts` and the others) are among these settings, and its result for each package is in the graph digest.

Keying on resolved values, not on each layer, lets an install that a lifecycle script runs share builds with one run from a shell. A monorepo whose root `postinstall` runs `cd app && npm ci` is the common case. npm exports its settings to that script as `npm_config_*`, and the nested npm reads them back into its `env` layer. That gives the same values, from another layer. The key holds the value npm parsed, not just the variable: npm expands `${VAR}` in `npm_config_x=${VAR}` and leaves the variable as it was, so the same variable can mean two values. Three settings need care, and for each the key holds the variable npm writes instead of the setting. `global-prefix` is in no layer: npm computes it and always exports it as `npm_config_global_prefix`, which a nested npm reads into its `env` layer. `user-agent` is a template such as `npm/{npm-version} node/{node-version} …` in an npm run from a shell, and the filled-in string in a nested one. npm sends and exports the filled-in string either way, as `npm_config_user_agent`. `node-gyp` is a setting in npm 11 and later, which always export it as `npm_config_node_gyp`. npm 10 has no such setting, yet `@npmcli/run-script` sets the variable on every script to the node-gyp it resolves. A nested npm 10 inherits the variable into its `env` layer, so the hook puts the same path in `rawEnv` for every npm 10 install. `undefined`, `null`, a missing key, and the strings `"undefined"` and `"null"` all differ, and a date is encoded as its time. Any value the hook doesn't encode means no key, so npm runs the scripts.

| Left out | Why |
| --- | --- |
| `local-prefix` in every layer, and in `rawEnv` the exact lowercase `npm_config_local_prefix` that npm writes. Any other spelling you set yourself, such as `NPM_CONFIG_LOCAL_PREFIX`, stays in the key. | It only says where the consuming project lives, and it differs per worktree. Keying on it would make every new worktree miss, which defeats sharing builds across worktrees. pnpm doesn't key on the project's location either. A script can read it, so this is a trade-off, not a claim that it can't matter; see the differences below. `INIT_CWD`, `PWD`, `npm_command`, and `PATH` also differ per project or command, but they aren't config, so the key never held them. |

The keyed digest is HMAC-SHA256 under the store's secret in `<store>/v2/git/hmac-key`, which Git dependencies use too. The worker creates the secret only when it saves a built entry. A miss, a rejected request, or a folder the check refuses writes nothing to the store. The name of a built Store Entry is a SHA-512 of the key, so it reveals no config value, token, or URL.

Some differences from npm are accepted. A built Store Entry keeps the result of the run that saved it, until one of the key's inputs changes. It can differ from what npm would produce now when a script:

- writes outside its own package folder, for example into another package, a global cache, or the home directory. A hit restores only the package folder, so those writes don't happen again. Cypress and Puppeteer are the common cases: their `postinstall` downloads a browser or the Cypress binary into a cache in your home directory (`~/.cache/Cypress`, `~/.cache/puppeteer`, or `~/Library/Caches/Cypress` on macOS). If you delete that cache, a later install that hits doesn't download it again. To get it back, run the package's own install command, such as `npx cypress install` or `npx puppeteer browsers install chrome`, or reinstall with `NPM_REFLINK_BUILD_CACHE=0`.
- modifies another package's folder. A hit doesn't repeat that change. For example, when a project installs `node-gyp` as a dependency, building another package runs that copy's Python code, and Python writes `__pycache__` directories into `node_modules/node-gyp`. On a hit nothing runs, so those directories are missing. Python recreates them when it needs them.
- produces output that depends on what the key doesn't cover: the time, the network (a download from a URL whose content changed), compilers and other tools on `PATH`, or environment variables other than `npm_config_*` and `NODE_ENV`.
- records the project's path. node-gyp writes absolute paths into `build/config.gypi`, `build/Makefile`, and the other files it generates, so a hit in another worktree keeps the paths of the worktree that saved the build. The compiled addon doesn't depend on them.
- requires a package that isn't one of its declared dependencies but happens to be hoisted next to it. Such a package isn't in the graph digest.
- reads another dependency's build output, such as files a script in another package created. The graph digest records whether that package's scripts run, but not what they produce.

Settings that resolve to different values do not share a key. That includes `progress`: on npm 11 and 12 its default depends on whether npm's output goes to a terminal, so an install in a terminal and one with piped output build and save separately.

To get npm's behavior, set `NPM_REFLINK_BUILD_CACHE=0`. That turns the cache off on npm's normal path too.

## Extract Hook

When npm runs its normal install, the hook replaces npm's `pacote.extract` for that process. If a package npm wants to unpack is in the Package Store, npm-reflink materializes it from there. If not, npm extracts it as usual and npm-reflink copies it into the store afterwards (Ingestion).

The hook talks to one long-running `npm-reflink worker` process over stdio for the whole install. [ADR 0003](adr/0003-single-binary-stdio-worker-bridge.md) covers that design.

### Resolution Prefetch

When npm has to resolve the dependency graph (no lockfile, `npm install <pkg>`, `npm update`, `--package-lock-only`, or a `package.json` the lockfile no longer matches), Arborist fetches packuments a few at a time as it walks the graph. Most of that time goes to waiting on the registry.

While Arborist's `buildIdealTree` runs, the hook walks the same graph breadth-first and requests every packument at once, through npm's own pacote with Arborist's options. The requests match npm's: the same URLs, full packuments as npm 11 asks for, the same auth, proxy, scoped registries and `_cacache`. Arborist reads each packument from memory, or waits on the request already in flight, through its packument cache, so no packument is fetched twice. The extra references go once `buildIdealTree` returns, and the hook stops keeping packuments in memory if the heap passes half its limit.

The walk picks versions as npm does. It follows `npm:` aliases, root `overrides` (`name` and `name@range` keys), `before` and `min-release-age`, and peer dependencies unless `legacy-peer-deps` is set. It skips Git, file and remote specs, links between workspaces, and the lockfile entries Arborist keeps. For each version it expects npm to install, it downloads the tarball into the Package Store, behind the packuments: at most 3 downloads at once while packuments are still in flight, then up to npm's `maxsockets` (15 by default). Tarballs over 1 MiB are unpacked as they arrive, as on the Fast-Path (see [Packages missing from the Package Store and npm's cache](#packages-missing-from-the-package-store-and-npms-cache)). It downloads nothing that `omit` leaves out, nothing whose `os`, `cpu` or `libc` excludes this platform (or that only such a package depends on), and nothing under `--package-lock-only` or `--dry-run`. A tarball already in the Package Store or npm's cache isn't downloaded again. Under a restrictive `allow-remote` (npm 11 and 12), a download gets npm's registry exemption only where Arborist would give it: every dependency on the package is a registry spec, and its URL is on the registry npm picks for it. Otherwise pacote applies `allow-remote` and refuses before it sends a request, and npm handles the package as usual.

With a lockfile, including for `npm ci` and for an install the Fast-Path sends to npm's normal path, the hook starts on the lockfile's entries right away. Arborist needs no packuments for those, so it queues the tarball of every entry npm would install: the entries reachable from the root and the workspaces through installable packages, the same set npm leaves out of `omit` and platform checks. It skips entries already in `node_modules` with the same integrity, linked and bundled entries, and entries without a SHA-512 or an `http(s)` `resolved`. `npm update` without names prefetches no locked tarball, and `npm update <names>` skips those names. A tarball the Fast-Path's own fetch failed on is left to npm, so the registry sees no extra request.

When `buildIdealTree` returns, no new packument request starts. A download the resolved tree doesn't need is cancelled, and every queued download the tree needs starts at once. When npm extracts a package that is still downloading, the Extract Hook waits for that download and serves the package from the Package Store. The install summary counts these packages as downloaded.

A wrong guess costs a request, never correctness: Arborist resolves as it would without the hook, and writes the same `package-lock.json`. Any error in the prefetch is ignored. It is off with `--offline`, and with `NPM_REFLINK_RESOLVE_PREFETCH=0` or `NPM_REFLINK_PREFETCH=0`.

### Built dependencies on npm's normal path

When an install takes npm's normal path, for example with `install-strategy=nested` or `linked`, with `npm update`, or with a lockfile the Fast-Path doesn't cover, the hook uses the same [built dependencies](#built-dependencies) cache. It computes the same keys, so a build that one path saves, the other path serves.

npm's Arborist runs the install scripts in its `rebuild` step, after it has extracted every package. The hook wraps that step:

1. Before any script runs, the hook finds the candidates among the packages Arborist added or changed. It applies the rules in [Built dependencies](#built-dependencies) to Arborist's tree instead of the lockfile, and builds each key from the same inputs. Then it restores each candidate that has a built Store Entry, as the Fast-Path does. A package nested inside another one's `node_modules` is restored after the outer one.
2. Arborist links bins and runs scripts as usual. For a restored package, the hook answers each `preinstall`, `install`, and `postinstall` call to npm's `@npmcli/run-script` without running the script. Arborist still links the package's bins.
3. After every dependency script has succeeded, and before the first workspace or link script runs, the worker saves each candidate whose scripts all ran and succeeded. It skips a package that npm removed as a failed optional dependency, and a package whose dependency graph includes one.

Some differences from the Fast-Path:

- Only packages that Arborist installs in this run are candidates. A package that `npm install` keeps as it is runs no script, so the hook serves and saves nothing for it.
- A kept package with install scripts may or may not have run them: an earlier `npm install --ignore-scripts` could have installed it. A candidate whose dependency graph reaches one gets no key, so npm runs its scripts against the kept package as it is.
- The hook reads which packages run scripts from npm's own Script Policy code in Arborist (`rebuild.js` and `script-allowed.js`). If it doesn't recognize that code, it serves and saves nothing for that install.
- A package needs a SHA-512. For a package whose lockfile entry has none, the hook takes the SHA-512 that bridging learned for the package when Arborist extracted it in this run (see [Lockfile entries without a SHA-512](#lockfile-entries-without-a-sha-512)), and keys it like the Fast-Path does: the lockfile's own `integrity`, missing or `sha1-`, is part of the key. Before it plans, the hook waits for any SHA-1 lookups still running, but only when some dependency has install scripts. A kept package without a SHA-512 isn't a candidate, and a dependency graph that reaches one gets no key. The same applies to Git dependencies, links, and packages patched by npm 12's `patchedDependencies`.
- With `install-strategy=linked`, npm installs each package into `node_modules/.store` and links its dependencies next to it. The hook resolves a package's dependencies through those links, as Node does from the package's folder, and takes each store package's integrity from the tree npm resolved before it built the store. `install-strategy` is part of npm's config, so linked and hoisted installs never share a build. A store package with its own `node_modules`, which holds bundled dependencies, isn't in Arborist's tree, so a graph that reaches one gets no key.
- The hook must wrap `@npmcli/run-script` before Arborist loads. If Arborist loaded first, the hook serves and saves nothing for that install.

If a request to the worker fails, npm runs the scripts. To send one install to npm's normal path, set `NPM_REFLINK_FAST_PATH=0`.

### Git dependencies

For a Git dependency, npm does a lot of work on every install. It clones the repository, or downloads its tarball for a hosted repository. If the package has build scripts, it runs `npm install` with dev dependencies and then `prepare` in that copy. It packs the result with `npm-packlist` and extracts the packed tarball into `node_modules`. npm-reflink keeps that result, the way pnpm keeps a prepared Git dependency in its store:

1. On the first install, the dependency is prepared as npm prepares it: cloned (or downloaded), prepared, and packed by npm's own pacote, which writes the packed tarball to `_cacache` under its SHA-512. The worker unpacks that tarball into a Store Entry and records the SHA-512 in the Git Memo (`<store>/v2/git`). On the Fast-Path the hook does this before npm loads (see [Git dependencies on the Fast-Path](#git-dependencies-on-the-fast-path)). On npm's normal path npm does it while it extracts, and the worker records the result after npm's extract finishes, without npm waiting.
2. On a later install with the same key, the Fast-Path Install materializes that Store Entry (see [Git dependencies on the Fast-Path](#git-dependencies-on-the-fast-path)). When the install takes npm's normal path instead, the Extract Hook materializes it and answers pacote's Git fetch with it. Either way, no `git` process runs, and no `npm install` or `prepare` runs in a clone.

For a hosted repository, npm downloads the host's tarball of the commit and clones only if that download fails. The two can hold different files: the tarball leaves out `export-ignore` paths and submodules. So the key records which source npm used, and the Extract Hook never serves one source's result for the other:

- On a miss, the hook watches pacote's calls to `@npmcli/git` and records the result under `clone` if pacote cloned, or `tarball` if it didn't.
- On a later install with a record, the hook first requests the tarball the way pacote does. On the Fast-Path this request comes last, after every other check has passed and every other Store Entry is present. If the download and unpack succeed, it serves only a `tarball` record. If they fail in a way pacote falls back from (an HTTP error on npm 10 and 11; an HTTP status of 400 or more, or a broken tarball, on npm 12), it serves only a `clone` record. On any other error, or with no record for that source, npm does its normal work.

So a hit for a hosted repository still makes that one tarball request, but runs no `git` and no `prepare`. A private repository whose tarball needs credentials npm doesn't send gets the HTTP error each time and keeps hitting its `clone` record.

The dependency's own `preinstall`, `install`, and `postinstall` scripts still run under npm's normal rules, because npm runs those after the extract. `node_modules`, the `.bin` links, `package-lock.json`, and the Hidden Lockfile are the same as with plain npm.

The key holds everything that can change what npm's Git path produces on this machine:

| Input | Why |
| --- | --- |
| The lockfile's `resolved` URL, pinned to a full commit SHA, with credentials removed | Names the repository and commit. A subdirectory (`::path:`) stays in the key. |
| The source: the host's tarball or a clone | The two can produce different files, as described above. |
| The npm version | pacote, `npm-packlist`, and the `prepare` rules differ between npm releases. |
| The Node major version and `process.versions.modules` | A `prepare` can build native code or depend on the Node version. The patch version isn't a field of its own, but npm's exported user agent and its `node-version` default hold the full version, so a Node upgrade changes the config digest too. |
| `process.platform`, `process.arch`, and the C library on Linux (glibc version or musl) | Native builds and platform-specific dev dependencies. |
| `NODE_ENV` | `prepare` scripts and build tools read it. Unset and empty count as different. |
| `ignore-scripts` | With it, npm doesn't run `prepare`, so the packed result differs. |
| The configuration the inner `npm install` resolves, as a keyed digest | npm prepares a Git dependency by running `npm install` in the clone. What that install fetches and builds depends on its config: `registry`, scoped registries (`@scope:registry`), auth keys, `legacy-peer-deps`, `before`, and so on. |

The hook doesn't parse any `npmrc` itself. On npm's normal path it wraps `Config#load` of npm's own `@npmcli/config` to keep the `Config` npm loads; on the Fast-Path it loads its own `Config` with that module, as npm does (see [Git dependencies on the Fast-Path](#git-dependencies-on-the-fast-path)). It builds the inner install's config from it with npm's own parser (`parse-field.js` and `env-replace.js`), the same in npm 10, 11, and 12. So `ini` decoding, `${VAR}` replacement, JSON-quoted keys and values, and keys that aren't config definitions all come out as npm resolves them. The key holds these layers, which the inner install reads:

| Layer | What the inner install reads |
| --- | --- |
| `default` | The same npm, so the same defaults. |
| `builtin`, `global`, `user` | The same `npmrc` files, read again. The hook decodes each one under the environment the inner install gets. |
| `env` | This process's environment, where npm has exported every config value that isn't the default as `npm_config_*`. That includes values from the command line and the project's `.npmrc`. |
| `rawEnv` | The same `npm_config_*` variables as exact strings. The inner install passes them on to the dependency's `prepare` script, which can read them, including empty values that npm's config skips. |
| `cli` | The arguments pacote passes (`install --force --cache=… --prefer-offline=… --no-audit …`, plus `--global=false` on npm 12). |

The project layer isn't in the key. The inner install runs inside the clone, so its project `.npmrc` is the clone's own file, never the outer project's. Values from the outer project's `.npmrc` reach it only through the `env` layer. npm doesn't export scoped and auth keys (those starting with `@`, `_`, or `//`), so those can't reach it. The Git dependency's own committed `.npmrc` is part of the commit, but the environment variables it references aren't in the key.

Each layer holds every key the layer sets, with its value encoded as a type and a payload. So `undefined`, `null`, a missing key, and the strings `"undefined"` and `"null"` all differ. That matters because a user `@scope:registry=undefined` is a key of its own that hides the global `@scope:registry`. A `Date`, which npm makes of `before`, is encoded as its time, and an invalid date differs from every valid one. The hook encodes only the types npm's config holds: strings, numbers, booleans, `null`, `undefined`, dates, arrays, and plain objects (`npmrc` sections). Any other value, such as a `Map`, a `Buffer`, or a class instance, means no key: npm prepares the dependency itself and nothing is recorded.

npm exports every config value it ends up with to the `prepare` script as `npm_config_*`, so a script can read even a location or an output setting. The key therefore keeps every key except one. An extra miss costs one `prepare`; a wrong hit serves the wrong build.

| Left out | Why |
| --- | --- |
| `local-prefix` (and, in `rawEnv`, the exact lowercase `npm_config_local_prefix` that npm writes; any other spelling you set yourself, such as `NPM_CONFIG_LOCAL_PREFIX`, stays in the key) | It only says where the consuming project lives, and it differs per worktree. Keying on it would make every new worktree miss, which defeats sharing prepared builds across worktrees. pnpm doesn't key on the consumer's location either. This is a deliberate trade-off, not a claim that it can't matter. The inner install never reads it (it takes its local prefix from the clone), but pacote runs `prepare` a second time in npm's own process. There `npm_config_local_prefix`, `INIT_CWD`, and `PWD` hold the consuming project's path. `INIT_CWD` and `PWD` aren't config, so the key never held them. |

Everything else stays in, including `cache`, `userconfig`, `globalconfig`, `global-prefix`, `node-gyp`, `user-agent`, `loglevel`, `audit`, `fund`, `progress`, and the `--cache` and `--prefer-*` arguments. Other worktrees on one machine still share a key, and so do `npm ci` and `npm install` with the same settings. Settings that differ do not share. That includes `progress`: on npm 11 and 12 its default depends on whether npm's output goes to a terminal, so an install in a terminal and one with piped output get different keys.

If the hook can't read npm's resolved config (npm didn't load it through `@npmcli/config`, or the module or its parser isn't where npm 10 to 12 keep them), no key is built. npm prepares the Git dependency itself and nothing is served or recorded.

The digest is HMAC-SHA256 under a random 32-byte secret in `<store>/v2/git/hmac-key`, readable only by its owner. [Built dependencies](#built-dependencies) share it. The worker creates the secret only when it is about to write the first Git Memo record or built Store Entry, so a lookup, a miss, or a rejected request writes nothing to the store. A record holds digests, never config values or environment variables. A plain hash would let anyone who can read the Git Memo test guesses of a short token offline; without the secret, a digest confirms nothing. Deleting the secret only makes every record miss.

The Script Policy (`allowScripts`) doesn't decide whether npm 10, 11, or 12 runs a Git dependency's `prepare`. Only `ignore-scripts` does, so the Script Policy isn't part of the key.

Some inputs are left out. The inner `npm install` and `prepare` also inherit the rest of the environment, such as `PATH`, compilers, and `NODE_OPTIONS`. The key covers none of that, nor the time, the network, or where the consuming project lives. npm runs `npm install` and `prepare` again on every install. A cached copy keeps its first result until one of the key's inputs changes. If a Git dependency's build depends on the time, the network, the consuming project's path, or such an untracked part of the environment, the cached copy can differ from what npm would build now. To get npm's behavior, set `NPM_REFLINK_GIT_CACHE=0`.

What each form gets:

- **Git URLs** (`git+ssh://`, `git+https://`, `git+http://`, `git+file://`, `git://`) pinned to a full commit in `package-lock.json`. npm clones these, and the cache skips the clone.
- **Hosted shorthands** (`github:`, `gitlab:`, `bitbucket:`, and hosted URLs such as `git+ssh://git@github.com/…`). npm records them as `git+ssh://git@github.com/o/r.git#<sha>` and downloads the host's tarball for the commit instead of cloning. The cache skips the `prepare` and any clone. It still requests the tarball once, to learn which source npm would use.
- **Not covered**: a Git dependency whose `resolved` isn't a full commit SHA, a SHA-256 commit on npm 10 (npm 10 treats it as unpinned), a dependency that pacote doesn't prepare because it is already being prepared further up the chain, and the clone npm makes to read `package.json` when it resolves a Git dependency without a lockfile entry (for example `npm install <git url>`). The extract that follows that clone is covered. Plain tarball URLs aren't Git dependencies, so the registry path handles them.

npm 12 refuses Git dependencies unless `allow-git` allows them, and the Extract Hook applies the same check first.

#### Git dependencies on the Fast-Path

A project whose lockfile has Git entries takes the Fast-Path Install. A Git dependency the Git Memo has no usable record for is prepared first, through npm's own pacote, as described below. The binary treats an entry as a Git dependency when its `resolved` is a Git URL pinned to a full commit, and checks what npm would check:

- every edge to it is a Git spec (a Git URL or a hosted shorthand) for the repository in `resolved`, naming no other commit and no `semver:` range. As in npm's `dep-valid.js`, a hosted repository matches in any spelling of the same host, owner, and project (`github:o/r`, `o/r`, `git+ssh://git@github.com/o/r.git`, `git+https://github.com/o/r`). Any other repository matches only the same URL. A spelling npm-reflink doesn't read exactly the way `hosted-git-info` does goes to npm, and so does a hosted path with a `.` or `..` segment. So does an edge that a merge pointed at another repository while `resolved` still names the old one;
- `allow-git` lets npm fetch it: npm 11 defaults to `all`, npm 12 to `none`, and `root` allows only dependencies of the project or a workspace;
- `replace-registry-host` can't rewrite its URL (`npmjs`, the default, or `never`);
- on npm 10, the commit is a SHA-1.

The Git Memo key depends on npm's resolved config, which only npm can work out. So the binary checks everything else first, without reading the Git Memo records or contacting anything: the lockfile, the config, the Script Policy, whether `node_modules` is already up to date, and which registry packages' Store Entries are missing. A missing one that the hook can't fetch exactly as npm would (see [Packages missing from the Package Store and npm's cache](#packages-missing-from-the-package-store-and-npms-cache)) sends the install to npm here. Only then does the hook load npm's config. It does this with npm's own `@npmcli/config`, the way npm builds it (same definitions, argv, and environment, and the `@` npm adds to a `scope` set without one), into a copy of the environment, then builds each key exactly as the Extract Hook would and hands the keys to the binary. A project without Git entries never gets that far, so it pays nothing for this.

With the keys, the binary looks up each Git dependency's record and answers with what the Package Store still lacks, all in one list:

- the registry packages in neither the Package Store nor npm's cache;
- the Git dependencies to prepare: every one when the store has no Git Memo yet, one with no record for its key, a hosted one whose source (below) has no record, and one whose record names a Store Entry that is gone;
- the hosted Git dependencies with a record whose source the hook must learn.

The hook does all of it at once. It fetches the registry packages as described in [Packages missing from the Package Store and npm's cache](#packages-missing-from-the-package-store-and-npms-cache). For a hosted repository with a record, it requests the host's tarball once, as described above, to learn which source's record applies. When nothing is missing, that request is all the binary asks for, and it comes last, after every other check has passed. The Extract Hook reuses its answer if the install falls back after all.

To prepare a Git dependency, the hook calls the same pacote `GitFetcher` that Arborist calls when it extracts a Git dependency without a record, with the same options and npm's `Arborist` class (see [ADR 0005](adr/0005-prepare-git-dependencies-before-npm-loads.md)). pacote clones the repository or downloads the host's tarball, runs `npm install` and `prepare` there, packs the result, and writes it to npm's cache, exactly as in a normal install. Only the step that unpacks the result into `node_modules` is left out. So `allow-git`, `ignore-scripts`, `foreground-scripts`, the Script Policy, and the output and error of a failing `prepare` are npm's own. For the duration, the hook's environment is the one npm would have exported (the same environment the key was built from), because the inner `npm install` and the `prepare` script inherit it. The worker then adds the packed tarball to the Package Store and records it in the Git Memo under the source pacote used, which the hook also hands to the binary, so no probe follows. Every Git dependency is prepared at the same time, as Arborist's reify extracts them. On a terminal, the download line counts them too (`preparing 1/2 Git dependencies`), and the install summary counts them as `prepared`.

All exchanges happen in one run of the binary, a Git session (`fast-path --git-session`). The hook starts it as soon as the first check reports Git entries, and it runs while the hook loads npm's config. The session reads the lockfile and checks the install once, holds its Package Store read lock across the exchanges, and checks only the Store Entries each new answer adds. It reads one JSON line of keys and sources on stdin and writes one JSON answer line on stdout per exchange. If something the hook fetched or prepared is still missing afterwards, the session falls back instead of asking again. If the hook closes the session or sends a line the binary can't read, the binary answers `fallback` with a `git-session:` reason, and the install goes to npm's normal path before `node_modules` changes.

The tree, the `.bin` links, `package-lock.json`, and the Hidden Lockfile come out as npm writes them, with the lockfile's `resolved` URL. npm records an `integrity` for a hosted repository (the digest of the tarball it packed) and keeps it, though pacote never checks it. pacote prints `npm warn skipping integrity check for git dependency <url>` for each one, and the hook prints the same warning through npm's log. Install scripts follow the Script Policy and the [built dependencies](#built-dependencies) cache as for any other package. `npm_package_resolved` is the Git URL, and `npm_package_integrity` is the lockfile's value, or `null` without one, as npm passes them. npm 11 and 12 list a Git dependency's `prepare` among its unreviewed install scripts, though only pacote runs it, in the clone; so does the Fast-Path.

A key the hook can't build, a failed download, probe, or preparation, or anything still missing after the hook fetched or prepared it sends the install to npm's normal path before `node_modules` changes. The hook first waits for its other fetches and preparations to end; the ones that succeeded stay recorded. A Git dependency whose `prepare` fails under the hook fails under npm too, so the Extract Hook doesn't prepare it again: it hands npm the error pacote threw, and npm reports it, or skips an optional dependency, as if its own preparation had failed. The dependency's scripts run once, as without the hook. `npm ci` empties the root's and each workspace's `node_modules` before it prepares, so on `npm ci` the hook first moves each of those trees that has entries aside, to `.npm-reflink-old-node_modules-*` in the same folder, and leaves an empty `node_modules` in its place. The preparation then sees what it sees under npm. When the install publishes, the old tree goes to `<store>/v2/trash/` and is deleted in the background, as the Fast-Path does with the tree it replaces. On a fallback, an interrupt, or an exit before that, the hook puts it back first, so npm finds `node_modules` as it was. The hook records each move under `<store>/v2/aside/` before making it. If the install is killed outright (`SIGKILL`, a crash), the next hooked install finds the record of a process that's gone and retires the tree to the trash, as the killed `npm ci` would have. `NPM_REFLINK_GIT_CACHE=0` sends every project with Git dependencies to npm. With `NPM_REFLINK_PREFETCH=0`, nothing is fetched or prepared: a missing record or Store Entry, or a host whose answer doesn't match a record, sends the install to npm.

## Package Store

Store Entries are unpacked package directories, keyed by the package's SHA-512 integrity. They live in `~/.npm-reflink`, or in `$NPM_REFLINK_DIR` if you set it.

On macOS APFS, Store Entries live in `v2/writable-entries` with the modes npm gives a package under umask `022`, so a clone of one needs no `chmod` when your umask is `022`. On every other filesystem they live in `v2/entries` and are read-only, because Materialization may hardlink them. Existing read-only entries in `v2/entries` on APFS are copied into `v2/writable-entries` once on first use while the old copy stays in `v2/entries` for older builds until `gc` evicts it. [ADR 0004](adr/0004-writable-store-entries-on-cow-stores.md) explains the layout and trade-offs.

On a store miss, npm-reflink first tries to unpack the tarball from npm's own cache (`_cacache`). npm-reflink never goes to the network itself. Real network misses go to npm ([ADR 0002](adr/0002-delegate-network-fetches-to-npm.md)).

## Materialization

npm-reflink uses the fastest method the filesystem supports.

| Filesystem | Method |
| --- | --- |
| macOS APFS | `clonefile` of each package directory. Under a umask other than `022`, or with an npm `umask` config, npm-reflink then `chmod`s the clone to npm's modes. |
| Linux Btrfs, XFS with `reflink=1` | Hardlinks to the read-only Store Entry for regular packages. Packages with install scripts, installs that run root or workspace lifecycle scripts (such as `patch-package`), restrictive umasks, `NPM_REFLINK_HARDLINKS=0`, and Ingestion use `FICLONE` per file. |
| Other filesystems, such as ext4 and tmpfs | Hardlinks to the read-only Store Entry. Packages with install scripts get a real copy, so a script never writes into the store. |
| Store and project on different devices | Real copy |

Clones and hardlinks only work when the store and the project are on the same filesystem. If your projects live on another volume, point `NPM_REFLINK_DIR` at a directory on that volume.
