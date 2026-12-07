# Writable Store Entries on stores that clone whole directories

> **Note:** [ADR 0007](0007-store-entries-keep-tarball-bin-modes.md) renamed `v2/entries` to `v2/packages` and `v2/writable-entries` to `v2/writable-packages`. The directory names below are the ones this decision used.

On a Package Store where `clonefile` clones directory trees (macOS APFS), Ingestion publishes each Store Entry under `<store>/v2/writable-entries/<hex[0..2]>/<hex[2..]>` with the modes npm gives a package under umask `022`: directories `0755`, files `0644` plus their execute bits. A `clonefile` of such an entry already has npm's modes, so Materialization under umask `022` with no npm `umask` config skips the walk that `stat`s and `chmod`s every file of the clone. On `microsoft/TypeScript` (310 packages, 8,599 files) that walk cost over half of a warm `npm ci`. Prepared Git Store Entries and Built Store Entries go through `Store` too and follow the same rule.

Every other store keeps read-only entries (`0555` directories, `0444` files plus execute bits) in `<store>/v2/entries/<hex[0..2]>/<hex[2..]>`. `v2/entries` stays read-only on every platform: this build never writes a writable entry there and never relaxes modes inside it.

Read-only modes protected shared inodes. That only matters where Materialization hardlinks, and a store that clones whole directories never hands a Store Entry inode to `node_modules`. Linux `FICLONE` stores keep read-only entries in `v2/entries`, because Materialization hardlinks regular packages there and uses `FICLONE` for mutable packages.

## Separate namespace and safe downgrade

`v2/writable-entries` sits beside `v2/entries` under `v2/`, so the existing `v2` layout checks cover it while older builds (v0.1.0, v0.1.1, and any build before this change) never open, follow, or delete it. Older builds' lookup, Cacache Bridge, memos, `gc`, and `doctor` only inspect `v2/entries`.

If an APFS store is later used by an older build, or restored with its modes preserved onto a hardlink-only volume such as ext4 or HFS+ and read by an older build, the older build sees no entries in `v2/entries`, re-ingests read-only copies there, and can never hardlink a writable file into `node_modules`. Moving back to an older build is therefore safe.

This build looks up `v2/writable-entries` first and falls back to `v2/entries` on every platform. If a writable folder is restored onto a filesystem without `clonefile` (for example a macOS CI cache restored onto Linux ext4 or HFS+), Materialization still serves it safely by copying every file and never hardlinking a writable entry. `gc`, `status`, LRU touch, and staging-directory cleanup cover both directories.

## Provenance and skipping the walk

Directory membership in `v2/writable-entries` is what makes a Store Entry writable, carried in `StoreEntry::kind` (`EntryKind::Writable` vs `EntryKind::ReadOnly`). Both `Store::lookup` and publication check with `symlink_metadata` that `v2`, the entries directory, and the shard directory are real non-symlink directories (matching `maintenance::scan`), so writable provenance is never granted through a symlinked layout. Only `Store` constructs a `StoreEntry`, after Ingestion has validated every symlink and rejected special files, and only `Materializer::materialize_entry` (which takes `&StoreEntry`) may skip the post-clone walk. Raw-path `Materializer::materialize` always walks, even for an ordinary package directory with a `0755` root and writable `package.json`.

For a cloned writable entry, Materialization skips the walk only when both the process umask and npm's `umask` config are `022`, `stat` on the clone's root confirms `0755`, and `stat` on its `package.json` confirms a regular file with npm's `022` file mode (`0644` plus any execute bits). Checking both the root directory and `package.json` catches cache restores that reset directory modes or reset regular-file modes (such as `0755` directories over `0444` files). A writable entry without a regular `package.json` still takes the walk.

Before publishing writable entries, `Materializer::supports_writable_entries` probes `clonefile` on a scratch directory tree inside a `.tmp-probe-` staging directory under `v2/writable-entries` (removing `v2/writable-entries` again if the probe fails and it created the directory). Testing a directory tree rather than a single regular file ensures a filesystem with file-only cloning cannot qualify.

## Lazy one-time migration of existing stores

On a store that supports writable entries, when an install looks up an entry and finds only a read-only copy in `v2/entries`, it migrates that entry once:

1. Clone the read-only entry with `clonefile` into a `.tmp-` staging directory in its `v2/writable-entries/<shard>` directory.
2. Validate the tree and set npm's `022` modes (`0755` directories, `0644` files plus execute bits).
3. Atomically rename the staging directory into `v2/writable-entries/<shard>/<rest>`, cleaning up and returning the winner on a concurrent race.
4. Leave the `v2/entries` copy untouched so older builds can still read it; `npm-reflink gc` evicts it once its last-used time ages out.

In Fast-Path Install, migration is fused with Materialization per package (deduplicated per unique integrity with a `OnceLock`), so each migrated package is cloned straight into `node_modules` without waiting on a global barrier. Because `v2/entries` stays intact and both `v2/writable-entries` and `node_modules` need their own APFS clone, the first install after upgrading pays one extra `clonefile` (~90 ms on `microsoft/TypeScript`, ~429 ms vs ~340 ms on `main`), and the second install drops to ~141 ms (2.5x faster), breaking even on install #2. A process killed mid-migration leaves at most a `.tmp-` staging directory that lookup ignores and `gc` removes.

The remaining trade-off is that the user can now modify a writable Store Entry by accident, for example by editing a file under `~/.npm-reflink/v2/writable-entries`. The owner could always `chmod` a read-only entry, so read-only modes never stopped a deliberate change.

## Considered Options

- **Keep entries read-only and `chmod` the clone (previous design)**: Correct everywhere, but on APFS the walk costs more than the clones themselves.
- **A marker file or extended attribute on the entry**: `clonefile` copies both into `node_modules`, so the marker would leak into the project.
- **Writable entries inside `v2/entries`, recognized by `package.json`**: Avoids a second directory, but older builds still read `v2/entries`. If an APFS cache is restored onto a hardlink-only filesystem and used by an older build, it would hardlink writable store files into `node_modules`, letting project edits corrupt the cache.
- **Writable entries on every copy-on-write store**: Linux Materialization may hardlink a single file after a failed `FICLONE`, which would expose a writable store inode.
- **Separate `v2/writable-entries` directory with fallback to `v2/entries` and lazy migration (chosen)**: Older builds never see writable entries, downgrade and cross-OS cache restores stay safe, `v2/entries` entries are migrated once on first use without forcing an upfront re-ingestion of the whole store, and steady-state APFS installs skip the `chmod` walk.
