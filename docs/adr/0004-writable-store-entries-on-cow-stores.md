# Writable Store Entries on stores that clone whole directories

On APFS, `clonefile` gives each project independent files. Store packages with npm's default permissions so a clone is ready to use. This also applies to prepared Git packages and saved builds.

| Original path under `<store>/v2` | Directories | Files plus execute bits |
| --- | --- | --- |
| `writable-entries/<hex[0..2]>/<hex[2..]>` on APFS | `0755` | `0644` |
| `entries/<hex[0..2]>/<hex[2..]>` on every platform | `0555` | `0444` |

With umask `022` and no npm override, APFS can skip a `stat` and `chmod` walk. That walk took over half a warm TypeScript install (310 packages, 8,599 files).

The read-only namespace always stays read-only. Linux needs it even with `FICLONE` because regular packages still use hardlinks. [ADR 0007](0007-store-entries-keep-tarball-bin-modes.md) renamed the two directories to `writable-packages` and `packages`.

## Separate namespace and safe downgrade

`v2/writable-entries` sits beside `v2/entries` under `v2/`, so the existing `v2` layout checks cover it while older builds (v0.1.0, v0.1.1, and any build before this change) never open, follow, or delete it. Older builds' lookup, Cacache Bridge, memos, `gc`, and `doctor` only inspect `v2/entries`.

An older build sees only `v2/entries`. It creates missing read-only copies there. This makes downgrades safe even after restoring an APFS store with its permissions intact on ext4 or HFS+.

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

The Fast-Path migrates each package during Materialization. A `OnceLock` deduplicates by integrity, so each package can enter `node_modules` as soon as it migrates. A crash leaves at most a `.tmp-` directory that lookup ignores and `gc` removes.

Keeping `v2/entries` intact requires a separate clone for `v2/writable-entries`. The first TypeScript install took about 429 ms against 340 ms on main. The second took about 141 ms, recovering the migration cost.

The remaining trade-off is that the user can now modify a writable Store Entry by accident, for example by editing a file under `~/.npm-reflink/v2/writable-entries`. The owner could always `chmod` a read-only entry, so read-only modes never stopped a deliberate change.

## Considered Options

- **Keep entries read-only and `chmod` the clone (previous design)**: Correct everywhere, but on APFS the walk costs more than the clones themselves.
- **A marker file or extended attribute on the entry**: `clonefile` copies both into `node_modules`, so the marker would leak into the project.
- **Writable entries inside `v2/entries`, recognized by `package.json`**: Avoids a second directory, but older builds still read `v2/entries`. If an APFS cache is restored onto a hardlink-only filesystem and used by an older build, it would hardlink writable store files into `node_modules`, letting project edits corrupt the cache.
- **Writable entries on every copy-on-write store**: Linux Materialization may hardlink a single file after a failed `FICLONE`, which would expose a writable store inode.
- **Separate writable directory and lazy migration (chosen).** Older builds see only read-only entries. Migrate each entry on first use. Later APFS installs skip the permission walk.
