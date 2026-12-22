# Check Store Entries against a record

`Store::lookup` accepted any real directory at a Store Entry's path. A file that was emptied, deleted or edited in an entry was installed into every later project, and nothing noticed ([#224](https://github.com/akshat-OwO/npm-reflink/issues/224)). npm checks a tarball's hash each time it reads its cache, so plain npm recovers from the same kind of damage.

Ingestion now writes an Entry Record beside each Store Entry. After an install, the entries it used are checked against it, and a damaged one is set aside and built again.

## The record

- **Place.** `<shard>/<rest of the SHA-512>.record`, next to the entry. Older builds, their `gc` included, read only directories there, so they skip it. Inside the entry it would be cloned into `node_modules`.
- **Contents.** A magic number and format version, the entry's SHA-512, a provenance, then each path in the order a sorted directory walk finds it: directories with their mode, files with mode, size, mtime and BLAKE3 hash, symlinks with their target. A BLAKE3 checksum ends the file. The format is binary because a path can hold any byte.
- **Provenance.** `Built` marks a Built Store Entry, whose contents only its scripts can reproduce. `Ingested` means the hashes come from what npm-reflink wrote, or from a comparison with the tarball. `Adopted` means they were read from an entry an older build left, whose tarball npm's cache no longer had. An `Adopted` record finds later damage. It can't say the entry was sound to begin with.
- **Hashes come from the source, not from the disk.** Unpacking a tarball hashes each file's bytes as it writes them. An entry that is copied from a folder is hashed after the copy. A migrated entry takes over the source entry's record, sizes and mtimes included, so copying a damaged entry never makes it look sound.
- **Order.** The record is renamed into place before the entry. An entry with no record therefore comes from an older build. A record that is torn, empty or fails its checksum makes its entry count as damaged. A record of a newer format counts as missing.

Work that needs to know what an entry must contain can build on this: distrusting entries that were never synced before a reboot ([#225](https://github.com/akshat-OwO/npm-reflink/issues/225)), and `npm-reflink verify` ([#226](https://github.com/akshat-OwO/npm-reflink/issues/226)), which can report the two provenances and missing records apart.

## The check

- It lists the entry and compares type, size, mode, mtime and symlink target with the record. It reads a file only when its mtime differs. If the contents match, it writes the new mtime to the record. An mtime cut to whole seconds, as some archives store it, counts as unchanged.
- `ctime` isn't used: each hardlink into a project changes it.
- Wrong modes are put back when nothing else links to the file. If a project shares the inode, putting them back would change that project's file, so the entry counts as damaged and is replaced.
- Setting aside renames the entry to a staging name and deletes it. If the renamed directory isn't the one that was checked, another process has replaced it, and it is put back.
- Finding damage also drops every Built Store Entry, because a build made from the damaged files has a sound record of its own and the build key can't tell. A check drops them too when `v2/repairs` shows that another check repaired an entry its install used while that install ran. The scripts then run once more: a miss beats a wrong hit.
- When a damaged writable entry was migrated from a read-only one, both are checked, or the next install would copy the damage again.
- An error while reading or unpacking the tarball in npm's cache leaves an entry without a record as it is. Only a missing or corrupt tarball makes the entry `Adopted`. The tarball is also looked up under the lockfile's SHA-1.
- The check doesn't take the Store Lock, so `gc` never reports the store as busy because of it. A concurrent install that loses an entry to it falls back to npm before `node_modules` changes.

## When it runs: after npm exits

The first version checked every entry before Materialization. The `Benchmark` workflow timed it (`f689e7f`) against v0.6.0 in run [50976990972](https://github.com/akshat-OwO/npm-reflink/actions/runs/50976990972). Warm `npm ci` in a new worktree, median of the five runs of each job, new build / v0.6.0 in ms:

| Filesystem | `t3` | `typescript` | `vscode` | `gutenberg` |
| --- | --- | --- | --- | --- |
| APFS | 637/574 | 606/478, 541/428 | 5800/2246, 5415/1866 | not finished |
| Btrfs | 243/220, 357/323, 239/219 | 182/176, 194/180, 248/226 | 601/567, 639/557, 685/614 | 1867/1722, 1919/1725, 1975/1687 |
| XFS | 316/274, 323/301, 260/228 | 95/87, 168/140, 109/95 | 227/208, 426/412, 484/371 | 1296/1395, 1536/1488, 1602/1368 |
| ext4 | 251/222, 247/297, 256/392 | 85/87, 146/143, 157/235 | 467/468, 594/512, 448/422 | 2356/2152, 902/831, 2315/2182 |

- On APFS `vscode`, the first run of each job was as fast as v0.6.0 (0.8 to 1.5 s). The 16 later runs took 4.3 to 6.8 s, against 1.6 to 2.8 s with v0.6.0. APFS clones each package with one call, so a `stat` per file is new work there. It is probably cheap only while the store's file metadata is still cached, which is not the case for a worktree installed later. The workflow's judge calls these rows "same", because it needs ranges that don't overlap and the fast first run overlaps.
- The judge confirmed `t3` as slower on Btrfs (`npm ci`, +10.9%), XFS (`npm install`, +16.6%) and ext4 (`update`, +9.5%). Most other Linux jobs lean the same way without being confirmed. Two ext4 jobs lean the other way by more than 30%, which is noise.
- The debug probe's `cacache` phase, which holds the check, went from 1 to 106 ms with v0.6.0 to 0.8 to 4.1 s on APFS, and from 0.5 to 14 ms to 7 to 320 ms on Linux.
- The run was cancelled once these samples were in, because it held the macOS runners. Five of the 12 APFS jobs had finished, none of them for `gutenberg`.

So no path waits for the check:

- A Fast-Path Install starts `npm-reflink check-entries` with the list of entries it used, also when the run falls back or fails. The Extract Hook's worker does the same once npm closes its stdin.
- The process has its own process group and no descriptor of npm's, so nothing that waits for npm's group, output or terminal waits for the check. It waits for npm to exit and lowers its own priority: `nice` 19 on Linux, the background policy on macOS.
- One check runs at a time, on one thread. A sound entry's record gets the time its check began as its mtime, and a check skips entries that another check covered after its own install used them, so checks of quick successive installs don't add up.
- Entries the same process ingested are skipped.
- Saved builds are dropped before the first damaged entry is touched, so a check killed in between still finds the damage next time. A damaged entry is renamed aside, then logged and noted for the next install, then deleted and built again from npm's cache. A check killed at any of these steps leaves the entry missing, not damaged, and the notice in place. If the tarball is gone, or the entry is a Built Store Entry or a prepared Git dependency, the next install fetches, builds or prepares it.

**This leaves the first install uncovered.** An install that uses a damaged entry installs the damage, where plain npm would have recovered. Only the installs after its check get a sound copy. [Checking Store Entries](../how-it-works.md#checking-store-entries) lists this and the other gaps.

## Entries from older builds

They have no record and keep taking the Fast-Path. The check after the first install that uses one unpacks its tarball from npm's cache into a staging directory and compares the two by content. If they match, the entry gets an `Ingested` record. If they differ, the fresh copy replaces the entry. With no tarball, the entry gets an `Adopted` record. This costs one unpack per entry, once, in the background.

## Considered options

- **Check during Materialization.** On Linux the hardlink walk already reads each directory, so a prototype added only a `stat` per file and one record read per package. On `typescript` on Btrfs it added 4 to 6 ms at the median to installs of 121 to 153 ms, over 40 interleaved runs whose means did not separate. Rejected because APFS, where the check costs most, clones whole directories and has no walk to join.
- **Check only in the Extract Hook before use**, because npm's own install takes longer. Rejected: the check costs the same per entry there, and seconds on APFS are not hidden by npm's work.
- **Hash contents on every install.** Rejected: it reads every file of every package.
- **One record file for the whole store**, as for `v2/install-scripts`. Rejected: Ingestion runs in several processes at once, and each entry needs its record to appear with it.
- **Hash in the background after Ingestion.** Rejected: damage between the write and the hash would become the truth.
- **Take the record from the tarball at check time.** Rejected: npm's cache can be cleaned, and Built Store Entries have no tarball.
