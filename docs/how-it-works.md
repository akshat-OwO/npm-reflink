# How it works

npm-reflink hooks into npm from the inside. It loads into every Node process through `NODE_OPTIONS`, does nothing unless the process is npm installing packages, and then builds `node_modules` from a machine-wide Package Store. [GLOSSARY.md](../GLOSSARY.md) defines the capitalized terms.

## The hook

`npm-reflink enable` writes a small preload script to `~/.npm-reflink/hook.cjs` and adds `--require <hook>` to `NODE_OPTIONS` in your shell profile. Node loads the hook in every process. The hook returns at once unless the process is npm running `ci`, `clean-install`, `install`, `i`, or `add`. For `update`, it installs only the Extract Hook. [ADR 0001](adr/0001-node-options-interception.md) explains why it uses `NODE_OPTIONS`.

If the hook or the binary fails, the install falls back to plain npm.

## Fast-Path Install

Before npm's Arborist loads, the hook asks the `npm-reflink` binary two things. Is `package-lock.json` (lockfile version 2 or 3) in sync with `package.json`? Is every package in it a registry package with a SHA-512 integrity?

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
