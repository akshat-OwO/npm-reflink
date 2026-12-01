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
