# Check Store Entries against a record

`Store::lookup` accepted any real directory at a Store Entry's path. A file that was emptied, deleted or edited in an entry was installed into every later project, and nothing noticed ([#224](https://github.com/akshat-OwO/npm-reflink/issues/224)). npm checks a tarball's hash each time it reads its cache, so plain npm recovers from the same kind of damage.

Ingestion now writes an Entry Record beside each Store Entry. Entries are checked against it, and a damaged one is set aside and built again.

## The record

- **Place.** `<shard>/<rest of the SHA-512>.record`, next to the entry. Older builds, their `gc` included, read only directories there, so they skip it. Inside the entry it would be cloned into `node_modules`.
- **Contents.** A magic number and format version, the entry's SHA-512, a provenance, then each path in the order a sorted directory walk finds it: directories with their mode, files with mode, size, mtime and BLAKE3 hash, symlinks with their target. A BLAKE3 checksum ends the file. The format is binary because a path can hold any byte.
- **Provenance.** `Ingested` means the hashes come from what npm-reflink wrote, or from a comparison with the tarball. `Adopted` means they were read from an entry an older build left, whose tarball npm's cache no longer had. An `Adopted` record finds later damage. It can't say the entry was sound to begin with.
- **Hashes come from the source, not from the disk.** Unpacking a tarball hashes each file's bytes as it writes them. An entry that is copied from a folder is hashed after the copy. A migrated entry takes over the source entry's record, sizes and mtimes included, so copying a damaged entry never makes it look sound.
- **Order.** The record is renamed into place before the entry. An entry with no record therefore comes from an older build. A record that is torn, empty or fails its checksum makes its entry count as damaged. A record of a newer format counts as missing.

Work that needs to know what an entry must contain can build on this: distrusting entries that were never synced before a reboot ([#225](https://github.com/akshat-OwO/npm-reflink/issues/225)), and `npm-reflink verify` ([#226](https://github.com/akshat-OwO/npm-reflink/issues/226)), which can report the two provenances and missing records apart.

## The check

- It lists the entry and compares type, size, mode, mtime and symlink target with the record. It reads a file only when its mtime differs. If the contents match, it writes the new mtime to the record. An mtime cut to whole seconds, as some archives store it, counts as unchanged.
- `ctime` isn't used: each hardlink into a project changes it.
- Wrong modes are put back when nothing else links to the file. If a project shares the inode, putting them back would change that project's file, so the entry counts as damaged and is replaced.
- Setting aside renames the entry to a staging name and deletes it. If the renamed directory isn't the one that was checked, another process has replaced it, and it is put back.
- The check doesn't take the Store Lock, so `gc` never reports the store as busy because of it. A concurrent install that loses an entry to it falls back to npm before `node_modules` changes.

## When it runs

**Fast-Path Install: after npm exits.** Checking before Materialization was measurably slower:

<!-- numbers -->

So the binary starts `npm-reflink check-entries` in its own process group with the list of entries the install used. It waits for npm to exit, so it takes no CPU from install scripts. Damaged entries are set aside and built again from npm's cache. If the tarball is gone, the next install fetches it through the Fast-Path Prefetch. The next install also prints which package was damaged and which project used it.

**Extract Hook, restored builds and Git dependencies on npm's normal path: before use.** npm's own work dominates there, and the worker checks on its own threads.

What this leaves uncovered is listed in [Checking Store Entries](../how-it-works.md#checking-store-entries).

## Entries from older builds

They have no record and keep taking the Fast-Path. The check after the first install that uses one unpacks its tarball from npm's cache into a staging directory and compares the two by content. If they match, the entry gets an `Ingested` record. If they differ, the fresh copy replaces the entry. With no tarball, the entry gets an `Adopted` record. This costs one unpack per entry, once, in the background.

## Considered options

- **Check during Materialization.** The hardlink walk already reads each directory, so only a `stat` per file and one record read per package are new. That still cost 4 to 6 ms at the median (below), and APFS clones whole directories, so it has no walk to join.
- **Hash contents on every install.** Rejected: it reads every file of every package.
- **One record file for the whole store**, as for `v2/install-scripts`. Rejected: Ingestion runs in several processes at once, and each entry needs its record to appear with it.
- **Hash in the background after Ingestion.** Rejected: damage between the write and the hash would become the truth.
- **Take the record from the tarball at check time.** Rejected: npm's cache can be cleaned, and Built Store Entries have no tarball.
