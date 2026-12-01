# How it works

npm-reflink hooks into npm from the inside. It loads into every Node process through `NODE_OPTIONS`, does nothing unless the process is npm installing packages, and then builds `node_modules` from a machine-wide Package Store. [GLOSSARY.md](../GLOSSARY.md) defines the capitalized terms.

## The hook

`npm-reflink enable` writes a small preload script to `~/.npm-reflink/hook.cjs` and adds `--require <hook>` to `NODE_OPTIONS` in your shell profile. Node loads the hook in every process. The hook returns at once unless the process is npm running `ci`, `clean-install`, `install`, `i`, or `add`. For `update`, it installs only the Extract Hook. [ADR 0001](adr/0001-node-options-interception.md) explains why it uses `NODE_OPTIONS`.

If the hook or the binary fails, the install falls back to plain npm.

## Fast-Path Install

Before npm's Arborist loads, the hook asks the `npm-reflink` binary two things. Is `package-lock.json` (lockfile version 2 or 3) in sync with `package.json`? Is every package in it a registry package with a known SHA-512 integrity? An entry without an `integrity`, or with only a `sha1-` one, can still qualify; see [Lockfile entries without a SHA-512](#lockfile-entries-without-a-sha-512).

If both answers are yes and every package is already in the Package Store, the binary writes the whole `node_modules` tree, the `.bin` links, and npm's Hidden Lockfile (`node_modules/.package-lock.json`). It then swaps the new tree into place in one step. The hook runs the lifecycle scripts npm would run, using npm's own lifecycle code, and prints npm's usual summary line.

Which dependency scripts run follows the Script Policy of the npm version in use. npm 10 runs every install script unless `ignore-scripts` is set. It doesn't know the npm 11 keys `allow-scripts`, `strict-allow-scripts`, `dangerously-allow-all-scripts`, `allow-scripts-pending`, and `allow-scripts-pin`, so on npm 10 the Fast-Path Install ignores them in `.npmrc`, `npm_config_*` variables, and flags after the npm command, as npm 10 does. Given before the command, as in `npm --allow-scripts=esbuild ci`, such a flag still sends the install to npm's normal path. npm 11 and 12 apply `allowScripts` and these keys.

Root `overrides` in `package.json` are checked against the locked tree, because `npm ci` rejects a lockfile that the overrides would change. The check reads keys of the form `name` or `name@<semver range>`, nested objects with an optional `.` value, and values that are a semver range, `*`, a `$name` reference to a root dependency, or an `npm:` alias. When several keys at one level name the same package, as in `"glob@10"` and `"glob@11"`, the first key in `package.json` order that matches a dependency wins, as in npm, unless one of them has nested overrides. A key of `*` names a package called `*`, so npm 10, 11, and 12 never apply it or its nested overrides, and the check ignores their values. Any other override syntax, such as a dist-tag or `git` value, sends the install to npm's normal path.

Anything the check doesn't cover sends the install to npm's normal path, with the Extract Hook, before `node_modules` changes. Some examples:

- unsupported flags or config
- package names on the command line, as in `npm install lodash`
- `install-strategy=linked`
- bundled dependencies
- root `overrides` the check can't verify
- npm 12 manifest extensions

Run with `NPM_REFLINK_DEBUG=1` to see the reason. A real install stops at the first reason it finds. To list every reason, run `npm-reflink plan --all-reasons` (see [Find out why an install falls back](usage.md#find-out-why-an-install-falls-back)).

### Lockfile entries without a SHA-512

Old lockfiles and some tools leave out `integrity` or `resolved` for some entries, or record only a `sha1-` integrity. The Fast-Path Install looks up the SHA-512 for those entries on this machine, and it never contacts the registry. It reads only what npm itself would read for the entry:

- **An entry without `resolved`.** npm reads the packument and fetches the tarball it names. npm-reflink tries the integrity memo in the Package Store (`<store>/v2/integrity`), then the package's packument in npm's cache, if npm fetched it before. It reads the one cache index entry for the packument URL, as npm would build it from the scope's registry, and takes `dist.integrity` for the locked version.
- **An entry with `resolved` and no `integrity`.** npm downloads `resolved` directly and never reads the packument, so npm-reflink never reads it either. The only sources are npm's cached response for that URL and the memo. npm's cache records the SHA-512 of what it downloaded under the URL. npm-reflink reads that one index entry and checks that the tarball is still in the cache. When npm's cache has a record for the URL, that record decides over the memo. If the memo has the same SHA-512 as that record, the memo is enough, even when the tarball itself is gone from npm's cache, and the Fast-Path installs from the Store Entry when the Package Store has it. Otherwise anything short of a clean hit falls back to npm: a missing tarball, an integrity npm-reflink can't read, or a response npm might not reuse. If npm hasn't cached the tarball, it needs the network anyway.

When npm installs such an entry, the Extract Hook records the SHA-512 that npm verified in the memo. It writes the record after the extract, so npm doesn't wait for it.

None of these lookups scans the cache. If `replace-registry-host` sends npm to another URL than `resolved`, for example after you switch `registry` to a mirror, the memo and the cache are read under the URL npm fetches. The lockfile keeps its own URL. If npm-reflink can't work out that URL exactly, for example a path that would make npm fetch from another host, the entry falls back.

A cached tarball counts only if npm would reuse it for this install without asking the registry again. If the registry's response carries a `Vary` header naming a request header npm sends, such as `User-Agent`, npm reuses it only while that header is unchanged. npm-reflink can't predict that value, so the entry falls back, even if the memo has a record for the URL. The Extract Hook doesn't record such a tarball in the memo. A `Vary` on a header npm never sends with a tarball request, such as `Accept-Encoding`, doesn't stop the Fast-Path. registry.npmjs.org sends no `Vary` on tarballs.

A `sha1-` entry gets a SHA-512 only after npm-reflink hashes a cached tarball and its SHA-1 matches the lockfile's. npm-reflink then records the pair in the memo.

An entry without `resolved` needs a `version`. npm fetches it by name and version from the scope's registry, so the packument URL is the one npm uses. If `before` or `min-release-age` sets a cutoff, npm could reject that version, so these entries send the install to npm's normal path. npm-reflink reads those two keys the way npm does: within one config file an explicit `before` wins over `min-release-age`, `min-release-age=null` sets nothing, and `min-release-age=0` clears a cutoff from a lower-priority source. npm 10 has no `min-release-age`.

The Fast-Path Install writes the lockfile entry and the Hidden Lockfile exactly as npm does: `integrity` and `resolved` stay missing, or stay `sha1-`. `npm_package_integrity` and `npm_package_resolved` in lifecycle scripts match npm too.

When no source has the SHA-512, the install falls back, and `plan --all-reasons` lists the entry with the reason, for example `missing integrity: no integrity memo, and no cached packument`.

One difference from npm is accepted. npm checks whether its cached packument is still fresh and asks the registry again when it isn't. npm-reflink uses the cached packument and the memo at any age. A published version's tarball can't change on the public registry, so the result is the same. A private registry that lets you publish the same version again with new contents can make the two differ. To get npm's behavior for one install, run it with `NPM_REFLINK=0`. To stop it for good, give those lockfile entries a SHA-512 `integrity`. `npm install` doesn't add a missing one, so you need to regenerate the lockfile or edit it.

## Extract Hook

When npm runs its normal install, the hook replaces npm's `pacote.extract` for that process. If a package npm wants to unpack is in the Package Store, npm-reflink materializes it from there. If not, npm extracts it as usual and npm-reflink copies it into the store afterwards (Ingestion).

The hook talks to one long-running `npm-reflink worker` process over stdio for the whole install. [ADR 0003](adr/0003-single-binary-stdio-worker-bridge.md) covers that design.

### Git dependencies

For a Git dependency, npm does a lot of work on every install. It clones the repository, or downloads its tarball for a hosted repository. If the package has build scripts, it runs `npm install` with dev dependencies and then `prepare` in that copy. It packs the result with `npm-packlist` and extracts the packed tarball into `node_modules`. npm-reflink keeps that result, the way pnpm keeps a prepared Git dependency in its store:

1. On the first install, npm clones, prepares, and extracts as usual. pacote also writes the packed tarball to `_cacache` under its SHA-512. After npm's extract finishes, the worker unpacks that tarball into a Store Entry and records the SHA-512 in the Git Memo (`<store>/v2/git`). npm doesn't wait for this.
2. On a later install with the same key, the Extract Hook materializes that Store Entry and answers pacote's Git fetch with it. No `git` process runs, and no `npm install` or `prepare` runs in a clone.

For a hosted repository, npm downloads the host's tarball of the commit and clones only if that download fails. The two can hold different files: the tarball leaves out `export-ignore` paths and submodules. So the key records which source npm used, and the Extract Hook never serves one source's result for the other:

- On a miss, the hook watches pacote's calls to `@npmcli/git` and records the result under `clone` if pacote cloned, or `tarball` if it didn't.
- On a later install with a record, the hook first requests the tarball the way pacote does. If the download and unpack succeed, it serves only a `tarball` record. If they fail in a way pacote falls back from (an HTTP error on npm 10 and 11; an HTTP status of 400 or more, or a broken tarball, on npm 12), it serves only a `clone` record. On any other error, or with no record for that source, npm does its normal work.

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

The hook doesn't parse any `npmrc` itself. It wraps `Config#load` of npm's own `@npmcli/config` to keep the `Config` npm loads, and builds the inner install's config from it with npm's own parser (`parse-field.js` and `env-replace.js`), the same in npm 10, 11, and 12. So `ini` decoding, `${VAR}` replacement, JSON-quoted keys and values, and keys that aren't config definitions all come out as npm resolves them. The key holds these layers, which the inner install reads:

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

The digest is HMAC-SHA256 under a random 32-byte secret in `<store>/v2/git/hmac-key`, readable only by its owner. The worker creates the secret only when it is about to write the first Git Memo record, so a lookup, a miss, or a rejected request writes nothing to the store. A record holds digests, never config values or environment variables. A plain hash would let anyone who can read the Git Memo test guesses of a short token offline; without the secret, a digest confirms nothing. Deleting the secret only makes every record miss.

The Script Policy (`allowScripts`) doesn't decide whether npm 10, 11, or 12 runs a Git dependency's `prepare`. Only `ignore-scripts` does, so the Script Policy isn't part of the key.

Some inputs are left out. The inner `npm install` and `prepare` also inherit the rest of the environment, such as `PATH`, compilers, and `NODE_OPTIONS`. The key covers none of that, nor the time, the network, or where the consuming project lives. npm runs `npm install` and `prepare` again on every install. A cached copy keeps its first result until one of the key's inputs changes. If a Git dependency's build depends on the time, the network, the consuming project's path, or such an untracked part of the environment, the cached copy can differ from what npm would build now. To get npm's behavior, set `NPM_REFLINK_GIT_CACHE=0`.

What each form gets:

- **Git URLs** (`git+ssh://`, `git+https://`, `git+http://`, `git+file://`, `git://`) pinned to a full commit in `package-lock.json`. npm clones these, and the cache skips the clone.
- **Hosted shorthands** (`github:`, `gitlab:`, `bitbucket:`, and hosted URLs such as `git+ssh://git@github.com/…`). npm records them as `git+ssh://git@github.com/o/r.git#<sha>` and downloads the host's tarball for the commit instead of cloning. The cache skips the `prepare` and any clone. It still requests the tarball once, to learn which source npm would use.
- **Not covered**: a Git dependency whose `resolved` isn't a full commit SHA, a SHA-256 commit on npm 10 (npm 10 treats it as unpinned), a dependency that pacote doesn't prepare because it is already being prepared further up the chain, and the clone npm makes to read `package.json` when it resolves a Git dependency without a lockfile entry (for example `npm install <git url>`). The extract that follows that clone is covered. Plain tarball URLs aren't Git dependencies, so the registry path handles them.

npm 12 refuses Git dependencies unless `allow-git` allows them, and the Extract Hook applies the same check first. The Fast-Path Install still sends a project with Git dependencies to npm's normal path, so these installs go through the Extract Hook.

## Package Store

Store Entries are read-only, unpacked package directories, keyed by the package's SHA-512 integrity. They live in `~/.npm-reflink`, or in `$NPM_REFLINK_DIR` if you set it.

On a store miss, npm-reflink first tries to unpack the tarball from npm's own cache (`_cacache`). npm-reflink never goes to the network itself. Real network misses go to npm ([ADR 0002](adr/0002-delegate-network-fetches-to-npm.md)).

## Materialization

npm-reflink uses the fastest method the filesystem supports.

| Filesystem | Method |
| --- | --- |
| macOS APFS | `clonefile` of each package directory |
| Linux Btrfs, XFS with `reflink=1` | `FICLONE` per file |
| Other filesystems, such as ext4 and tmpfs | Hardlinks to the read-only Store Entry. Packages with install scripts get a real copy, so a script never writes into the store. |
| Store and project on different devices | Real copy |

Clones and hardlinks only work when the store and the project are on the same filesystem. If your projects live on another volume, point `NPM_REFLINK_DIR` at a directory on that volume.
