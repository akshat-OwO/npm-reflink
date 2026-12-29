# Store Entries keep the tarball's bin modes

pacote's `isPackageBin` in `lib/fetcher.js` adds execute bits only for commands in the registry manifest. A lockfile or tarball declaration alone doesn't qualify.

Through v0.3.0, Ingestion made every command in the tarball's `package.json` executable. When manifests disagreed, npm-reflink produced `0755` where npm produced `0644` ([#122](https://github.com/akshat-OwO/npm-reflink/issues/122)).


Store Entries now keep the tarball's execute bits for every file. Materialization adds execute bits only to the targets the registry manifest's `bin` names, as pacote does:

- **Fast-Path Install.** For each entry without `resolved`, read bin targets from the cached version manifest. Save them with the packument's SHA-512 in `<store>/v2/manifest-bins`. If npm lacks the packument, try that record so a warm store still works with an empty `_cacache`.

  When npm's index still names a packument whose body is missing, npm refetches it, so the memo stands in only if its record names that same digest. When neither has the manifest, or the cached body is corrupt or unparseable, the install falls back to npm.
- **Extract Hook.** Await `fetcher.manifest()` and send its bin targets to the worker. Tie the memo to the cached digest only if both sets of targets agree. Wrap `bin-links/lib/fix-bin.js` to protect shared files, including commands only the registry declares. Keep executable hardlinks and detach others before `chmod`.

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
