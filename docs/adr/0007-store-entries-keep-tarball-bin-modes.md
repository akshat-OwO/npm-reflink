# Store Entries keep the tarball's bin modes

Plain `npm ci` gives a registry package's files the tarball's execute bits, except for the files the registry manifest's `bin` names, which pacote marks executable while it unpacks (`isPackageBin` in `lib/fetcher.js`). It never adds execute bits to a bin that only the lockfile or the tarball's `package.json` declares. Builds up to v0.3.0 marked every bin the tarball's `package.json` declares executable at Ingestion, so when the registry manifest and the tarball disagree, a hooked install left `0755` where npm leaves `0644` ([#122](https://github.com/akshat-OwO/npm-reflink/issues/122)).

Store Entries now keep the tarball's execute bits for every file. Materialization adds execute bits only to the targets the registry manifest's `bin` names, as pacote does:

- **Fast-Path Install** reads them from the version's manifest in npm's cached packument when present (recording them in `<store>/v2/manifest-bins` with the packument body's SHA-512), and falls back to `<store>/v2/manifest-bins` when npm's cache has no packument (keeping warm Package Stores on the Fast-Path even when npm's `_cacache` is empty), for each node whose lockfile entry has no `resolved`. When npm's index still names a packument whose body is missing, npm refetches it, so the memo stands in only if its record names that same digest. When neither has the manifest, or the cached body is corrupt or unparseable, the install falls back to npm.
- **Extract Hook** awaits `fetcher.manifest()`, sends the worker the manifest's bin targets (recording them in `v2/manifest-bins`, tied to the cached packument's digest only when that packument declares the same targets), and wraps `bin-links/lib/fix-bin.js` so `chmod` never reaches a read-only Package Store file through a hardlink (even for bins declared only in the registry manifest). A hardlink that is already executable stays as it is, and any other is detached before `chmod` runs.

## Decisions

- **New entries directories.** Entries with tarball modes live in `v2/packages` and `v2/writable-packages`. The old builds' `v2/entries` and `v2/writable-entries` become legacy directories. A warm lookup only reads the new directories, so the Fast-Path makes no extra syscall per entry.
- **Lazy adoption.** When a lookup misses in the new directories, `Store::lookup` checks the legacy directory of each kind. It copies (cloning on CoW filesystems) a legacy entry into the new directory of the same kind, leaving the legacy path intact for concurrent older readers holding the shared Store lock (`gc` evicts it under the exclusive lock), only when its modes are provably the tarball's:
  - no regular file in it has an execute bit, so no bin was promoted; or
  - the Git Memo names its integrity. npm packs a Git dependency with `tar-create-options`, which already marks every declared bin executable, so promotion changed nothing.
- **Re-ingestion for the rest.** Any other legacy entry reads as a miss. The package is ingested again from npm's cache or the network, the same as a cold install of that package. A Built Store Entry that an older build made counts as any other legacy entry, so its Build Cache record misses once if the folder has an executable file.
- **`gc` and `status`.** `maintenance::scan` walks the legacy directories too. `status` counts their entries separately, and `gc` evicts them by last use like any other entry. This build never updates a legacy entry's last-used time, so an entry it does not adopt ages out. `doctor` checks only the store root, so the change does not affect it.
- **Hardlink isolation.** A project file that is a hardlink of a legacy entry's file still counts as a store file, so Materialization isolates it before writing to it.
- **Older builds.** An older build never opens `v2/packages` or `v2/writable-packages`. Because adoption leaves the legacy entry in place, concurrent older readers keep working and a downgrade finds every legacy entry until `gc` removes it.

## Considered options

- **Keep the directories and reset bin modes when reading an entry.** Rejected: knowing which files to reset needs the tarball's original modes, which an older build did not record. Reading the entry's `package.json` at every lookup also costs syscalls on the warm Fast-Path.
- **Bump the store version to `v3`.** Rejected: it also discards the Git Memo, the Integrity Memo, the Packument Index and every Built Store Entry, which keep their meaning across this change.
- **Adopt every legacy entry and fix its bins at Materialization.** Rejected: the entry would still hold the wrong modes, and on hardlink stores a `chmod` of a hardlinked file changes the Store Entry.
- **Re-ingest every legacy entry.** Rejected: most packages have no executable file, and re-ingesting them makes the first install after an upgrade as slow as a cold one.
- **Use the lockfile's or the tarball's `bin` at Materialization.** Rejected: pacote uses the registry manifest's `bin`, and the three can differ.
