# Check Store Entries against a record

`Store::lookup` accepted any real directory at a Store Entry's path. A file that was emptied, deleted or edited in an entry was installed into every later project, and nothing noticed ([#224](https://github.com/akshat-OwO/npm-reflink/issues/224)). npm checks a tarball's hash each time it reads its cache, so plain npm recovers from the same kind of damage.

Ingestion now writes an Entry Record for each Store Entry. After an install, the entries it used are checked against it, and a damaged one is set aside and built again.

## The record

- **Place.** `v2/records/<packages or writable-packages>/<shard>/<rest of the SHA-512>.record`. Older builds don't read that folder. Inside the entry the record would be cloned into `node_modules`. [Why not beside the entry](#where-records-are-written) is below.
- **Contents.** A magic number and format version, the entry's SHA-512, a provenance, then each path in the order a sorted directory walk finds it: directories with their mode, files with mode, size, mtime and, for some entries, a BLAKE3 hash, symlinks with their target. A BLAKE3 checksum ends the file. The format is binary because a path can hold any byte.
- **Provenance.** `Built` marks a Built Store Entry, whose contents only its scripts can reproduce. `Ingested` means the record describes what npm-reflink unpacked or copied, or was compared with the tarball. `Adopted` means they were read from an entry an older build left, whose tarball npm's cache no longer had. An `Adopted` record finds later damage. It can't say the entry was sound to begin with.
- **An install that unpacks a tarball doesn't hash it.** [Why](#why-an-install-doesnt-hash) is below. When the check unpacks a tarball itself, to compare or rebuild an entry, it hashes each file's bytes as it writes them, not what it reads back from the disk. An entry copied from a folder, because npm's cache had no tarball, is hashed after the copy.
- **A Built Store Entry is hashed by its first check.** [Why](#why-saving-a-build-doesnt-hash) is below.
- **A migrated entry takes over the source entry's record**, sizes and mtimes included, so copying a damaged entry never makes it look sound. Only macOS migrates entries. `clonefile` keeps the mtimes. If it falls back to a plain copy, the mtimes differ and the check compares contents. If the source's record isn't filed yet when the entry is copied, the check takes it over before it compares.
- **Order.** The record is written before the entry is renamed into place. An entry with no record comes from an older build, or its record was lost, for example because the disk was full. Both are treated the same. A filed record that is torn, empty or fails its checksum makes its entry count as damaged. A record of a newer format counts as missing.
- **Two saves at once.** Both write a record, but only one entry stays, and the record must be that one's. Otherwise its mtimes differ from the files, and a build, which has no tarball to compare with, counts as damaged. A build's record and rename therefore happen under a lock on its shard folder. The second save finds the first one's entry there and writes nothing. If the process dies, the system releases the lock, and the next save replaces the record. A save waits for the lock at most 2 seconds. If it's still taken then and no entry is there, the build isn't saved: the install goes on, and a later one saves it. On a filesystem without locks, saves go on without one. Entries from a tarball take no lock, because an install saves many of them. The check sorts them out when it files the records: a filed record whose mtimes match the entry isn't replaced.

Work that needs to know what an entry must contain builds on this: distrusting entries that were never synced before a reboot ([ADR 0014](0014-distrust-unsynced-entries-after-a-reboot.md)), and `npm-reflink verify` ([#226](https://github.com/akshat-OwO/npm-reflink/issues/226)), which reports the two provenances and missing records apart ([below](#npm-reflink-verify)).

## Where records are written

Ingestion appends each record to one file, `v2/new-records`. The next Entry Check, which runs while no install uses the store, files them in `v2/records`. A process that only syncs the store ([ADR 0014](0014-distrust-unsynced-entries-after-a-reboot.md)) leaves them there, because one file per package slows down the next install.

The first version renamed one file per record into place next to its entry, during Ingestion. That made cold installs from a warm store slower on Btrfs. Every cold `vscode` install read about 118 more blocks of 16 KB, all of them filesystem metadata. Btrfs keeps inodes, directory entries and small files in one tree in the order they were created, so the records lay between the packages and spread the packages' metadata over more blocks.

Run [51205593613](https://github.com/akshat-OwO/npm-reflink/actions/runs/51205593613) built each kind of store twice and installed `vscode` from each with cold caches, 80 rounds. Medians of the paired differences to stores main made, with the 95% interval:

| Records | Extra disk reads | ms |
| --- | --- | --- |
| Beside the entries, written with them | 118 | +2.4 (-0.2 to 3.7) |
| Beside the entries, written after all of them | 44 | +0.8 (-0.9 to 3.2) |
| In their own folder, written after all entries | -16 | -2.7 (-4.5 to -0.7) |
| None | 10 | -2.2 (-3.8 to -1.1) |

- The time the reads cost depends on the disk. An earlier run on a slower machine, [51171647942](https://github.com/akshat-OwO/npm-reflink/actions/runs/51171647942), measured +11 ms on 1039 ms for this version.
- A folder of their own is not enough. Records written there during Ingestion caused 124 extra reads in that earlier run.
- Deleting records later doesn't undo it: the blocks stay as sparse as they were (run [51194736342](https://github.com/akshat-OwO/npm-reflink/actions/runs/51194736342)).

What follows from the single file:

- Several processes append to it at once, each with one write under a shared lock. The check renames the file, then waits for the exclusive lock before it reads, so it doesn't miss a record that is being written. An install never waits for the check: when it finds the file locked or deleted, it opens the new one.
- A process killed inside its write, or a full disk, leaves part of a record. Each record has a checksum and its length in front, so the check skips to the next whole one. The entry whose record was cut off counts as having none.
- A filed record's mtime is 1970, because nothing has compared the entry with it yet. So the check never takes filing for checking.
- The record of a Built Store Entry goes straight to `v2/records`, because dropping builds must find all of them. There are few.
- An install that can't append its record still succeeds. Its entry is then compared with the tarball, like one from an older build.
- If no check ever gets to run, as in containers that end with their install, the file grows only when an install adds a Store Entry, by less than 2.6 KB each on `vscode`. Past 64 MiB installs stop adding to it. `gc` files the records too, then deletes those of entries that are gone.
- v0.6.0 ignores both paths. Its `gc` leaves the records of the entries it deletes. When such an entry is added again, the new files' mtimes differ from the old record, so the check compares contents and refreshes the record. If the tarball is gone, the entry is fetched again.

## Why an install doesn't hash

The first versions hashed every file while unpacking it. In run [51217407033](https://github.com/akshat-OwO/npm-reflink/actions/runs/51217407033) the first install into an empty store used about 1 s more CPU time than main in every round, on `vscode` and on `gutenberg`. It took 155 ms longer on `vscode` (9 to 222, 2.3%) and 132 ms longer on `gutenberg` (57 to 284, 1.3%). Timed per thread on 465 packages, 314 of 373 ms of the extra CPU time went into hashing the files, storing the hashes and looking them up.

A check only needs a hash when a file's mtime differs from the record. That is rare, and the tarball in npm's cache answers the same question. So the record of an unpacked entry has no hashes, and:

- If nothing differs, the entry is sound. Nothing is read or unpacked.
- If an mtime differs, the check unpacks the tarball and compares contents, as for an entry from an older build. It then files a record with hashes and the new mtimes, so this happens once.
- If the tarball is gone, the entry counts as damaged and is fetched again. Recording what is on the disk could turn damage into the truth. The warning says that the contents can't be verified, not that they changed.

Run [51259369432](https://github.com/akshat-OwO/npm-reflink/actions/runs/51259369432) timed the version without hashes (`1b3f39f`) the same way, against main (`d0180e5`). The first install into an empty store wasn't measurably slower: `vscode` −71 ms (−181 to 38, 49 rounds), `gutenberg` +35 ms (−53 to 91, 33 rounds). It used no more CPU time on `vscode` and 95 ms more on `gutenberg` (55 to 125, 0.5%).

What this can't do:

- It doesn't see contents that changed while size and mtime stayed the same. With hashes the check didn't either, because it doesn't read a file whose mtime matches.
- A store copied without its mtimes, for example with `cp -r` or `zip -X`, is unpacked once in the background if npm's cache is there, and fetched again if it isn't.
- Work that wants to read every file of an entry (#225, #226) needs the tarball for entries without hashes.

### Why saving a build doesn't hash

npm waits until a build is saved, so that a container or CI job that ends with npm keeps it. The first version read each file of the saved copy again to hash it. On APFS that made the first install of a project with one small script package 12.0 ms slower (8.8 to 18.5, 547 rounds, run [51432516811](https://github.com/akshat-OwO/npm-reflink/actions/runs/51432516811), 24f3676 against 2dc8b27).

The record written at the save has every size, mode and mtime. The first check compares those, hashes the files, compares again and adds the hashes only if nothing differed. Saving a build owes that check, as using one does. So damage between the save and the hash doesn't become the truth: a file whose size or mtime changed makes the check drop the build. Damage that keeps both stays unseen, as it does with hashes, because a check doesn't read a file whose mtime matches.

A build whose mtimes are lost before its first check, for example because a container ended with npm and its store was then copied with `cp -r`, is dropped, and its scripts run once more. With hashes from the start, the check would have kept it. Archives that keep whole seconds don't do that: GNU `tar`, in its default and pax formats, `bsdtar` and `zip` all restored such a build so that the check kept and hashed it. `zip -X` leaves out the exact times and keeps only even seconds, so its builds are dropped as with `cp -r`.

A crash can leave zeros in a file whose size and mtime are right. If npm-reflink can tell that the machine restarted, a build that was neither synced nor hashed is set aside before its first check can read it ([ADR 0014](0014-distrust-unsynced-entries-after-a-reboot.md)). Where a reboot can't be told, as in a container's own filesystem, on a network drive or without a boot id, the first check can record such damage as good. With hashes from the save, the check wouldn't normally have found it either, because the mtime matches. But the right hash would have been there for a later comparison. v0.6.0 has no record at all.

## The check

- It lists the entry and compares type, size, mode, mtime and symlink target with the record. It looks at contents only when the mtime or mode of a file differs. If they match, it writes the new mtime to the record. An mtime cut to whole seconds, as some archives store it, counts as unchanged.
- `ctime` isn't used: each hardlink into a project changes it.
- A changed mode alone isn't damage. A package's script or a tool can change it through a hardlink: `postinstall` of `opencode-ai` links the program of another package and makes it 0755. The first version counted that as damage, threw the sound entry away and told an unrelated project's user to run `npm ci`. Now the check compares the contents and corrects the mode without a warning. If npm's cache no longer has the tarball, an unchanged size and mtime is enough, as for every file whose mode is right.
  - **It sets the mode in place.** Projects that share the file get the store's mode back too, which is the mode an install gives them.
  - **It never takes away an execute bit.** An added one stays in the store, and the check writes it to the record. When the check compares with the tarball, it takes the execute bits of the old record over into the new one, so a bit a script added stays when npm's cache has the tarball again. `electron-builder` makes `7za` from `7zip-bin@5.2.0` executable, which is 0644 in the tarball, and runs it. Putting 0444 back would make that fail with `Permission denied`, seconds after an install or in the middle of a build.
  - An earlier version gave the store its own copy of such a file with the tarball's mode, and left the projects theirs. That broke later projects. When a package's script makes a dependency's file executable, the Build Cache restores the package and the script doesn't run again, so nothing made the store's copy executable. Before the check existed, the shared file kept the bit.
  - The price is that a file one project made executable is executable in later projects that share the store's file, where npm gives 0644. That is how it was before the check existed.
  - A script that changes a mode in every install causes at most one comparison per install, in the check. The first one unpacks the tarball and adds hashes to the record: about 3.6 s of CPU time for the 216 MB program `opencode-ai` links. Later ones only read the file whose mode is wrong: 0.14 s.
- Setting aside renames the entry to a staging name and deletes it. If the renamed directory isn't the one that was checked, another process has replaced it, and it is put back.
- Finding damage also drops every Built Store Entry, because a build made from the damaged files has a sound record of its own and the build key can't tell. A check drops them too when `v2/repairs` shows that another check repaired an entry its install used while that install ran. The scripts then run once more: a miss beats a wrong hit.
- When a damaged writable entry was migrated from a read-only one, both are checked, or the next install would copy the damage again.
- An unreadable tarball in one npm cache doesn't stop the check from trying the other caches. If none of them has the tarball and one couldn't be read, or unpacking fails, the entry stays as it is. Only a missing or corrupt tarball makes the entry `Adopted`. The tarball is also looked up under the lockfile's SHA-1.
- The check doesn't hold the Store Lock, so it blocks neither `gc` nor an install. It takes the lock for an instant to see whether an install holds it, so a `gc` that starts in that instant can report the store as busy. A concurrent install that loses an entry to it falls back to npm before `node_modules` changes.

## When it runs: once no install uses the store

### Not before Materialization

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

- A Fast-Path Install writes the list of entries it used to `v2/pending-checks/`, also when the run falls back or fails, and starts `npm-reflink check-entries`. It does both on another thread while Materialization runs, so npm doesn't wait for them. The Extract Hook's worker does the same once npm closes its stdin.
- An install that downloads has such a worker too. Its Fast-Path Install writes the list and leaves the start to the worker, because the new process competed with the install for the CPU: from the last downloaded byte to npm's exit, an install of 4 packages took 1.3 ms longer than with v0.6.0 (95% interval 0.9 to 1.7, 142 rounds), and 0.1 ms longer (-0.3 to 0.6) without the start. A worker that is killed first, as by Ctrl-C in a terminal, leaves the list to the next install, as a killed check does.
- The process has its own process group and inherits no descriptor, so nothing that waits for npm's group, output or terminal waits for the check. That includes pipes a CI runner leaves open in npm, because Node only stops low-numbered descriptors from reaching its children. Its working directory is the store. It lowers its own priority: `nice` 19 on Linux, the background policy on macOS.
- A sound entry's record gets the time its check began as its mtime, and a check skips entries that another check covered after its own install used them, so checks of quick successive installs don't add up.
- Entries the same process ingested are skipped.
- Saved builds are dropped before the first damaged entry is touched, so a check killed in between still finds the damage next time. A damaged entry is renamed aside, then logged and noted for the next install, then deleted and built again from npm's cache. A check killed at any of these steps leaves the entry missing, not damaged, and the notice in place. If the tarball is gone, or the entry is a Built Store Entry or a prepared Git dependency, the next install fetches, builds or prepares it.

### Not right after npm exits

The second version started the check as soon as npm had exited. Run [51046053480](https://github.com/akshat-OwO/npm-reflink/actions/runs/51046053480) timed it (`cfae209`) on Btrfs with five warm `vscode` installs in a row, each in a new worktree. Medians in ms, over six rounds, or four for the store 0.6.0 made:

| Case | Install | v0.6.0 | main | check right after npm |
| --- | --- | --- | --- | --- |
| Caches warm | 1st | 554 | 555 | 560 |
| | 2nd | 568 | 542 | 618 |
| | 3rd to 5th | 563 | 553 | 614 |
| Caches dropped before the 1st | 1st | 772 | 759 | 797 |
| | 2nd | 564 | 555 | 651 |
| | 3rd to 5th | 554 | 551 | 615 |
| Store made by 0.6.0, caches dropped | 1st | 820 | not measured | 822 |
| | 2nd | 568 | not measured | 768 |
| | 3rd to 5th | 560 | not measured | 747 |

The check itself took 0.25 to 0.3 s, and 15 s after the first install on a store 0.6.0 made, where it unpacks every tarball. An install that overlapped it was 9 to 17% slower, and about 35% slower during the 15 s, despite the check's low priority. Which resource they compete for wasn't isolated. Reading every file of `node_modules` right after an install took the same time with all builds.

So the check stays out of the way of installs:

- **It waits for a quiet store.** It starts once every npm that owes a check has exited, nothing holds the Store Lock, and no install has used the store for 5 s. The 5 s are chosen, not measured: long enough for a script that runs `npm ci` in one folder after another.
- **It gives way.** An install that takes the Store Lock sets the mtime of `store.lock`, at most once a second. That write is best effort, so a read-only store installs as before. A running check looks at the mtime at least every 5 ms of work: between files, and between chunks of a file it hashes or unpacks. When it changed, the check stops where it is until the store is quiet again. It doesn't stop while it replaces a damaged entry, because an install would find that entry missing.
- **One process waits.** It holds `v2/check.lock`. A process that finds the lock taken exits, and the holder works off every list in `v2/pending-checks/`. A Fast-Path Install and the worker look at the lock themselves after they have written their list, and start no process while the lock is taken, because starting one takes about 0.3 ms. The holder looks for lists again after it lets go of the lock, so a list written just before that is still worked off. `gc` and `verify` also take the lock, for the moment in which they file the records, and an install can write its list then: the thread that writes it can outlast the install's Store Lock. So both start `check-entries` at their end if lists are left and nothing holds the lock. The kernel frees the lock of a process that was killed. It exits when the store is deleted ([below](#deleting-the-store-during-a-check)).
- **It leaves the lists alone while npm runs.** The process starts while the install still works, and it used to merge the lists right away. In a repeated `npm ci` of `vscode` (1,469 packages) that took 18 million of the 385 million user instructions that npm-reflink needed, and one lookup per entry, on cores the install could use. Only 16 or more lists are merged sooner.
- **The lists stay small.** Before a check, and while it waits once there are 16 lists, the process merges them into one that names every entry once, with the last install that used it and the npm caches of the earlier ones, and drops entries `gc` has removed. So the merged list is never longer than the store has entries. If no check process lives long enough to merge, as on a machine that only runs short containers on a shared store, an install that finds 100 files there deletes the oldest until 50 are left. What those owed is forgotten until an install uses the entries again.
- **Containers that share a store** see their own process ids, so a list names npm's PID namespace too. The check doesn't wait for an npm of another namespace to exit, only for the store to be quiet.
- **Nothing owed is forgotten.** A pending file is removed only after its last entry was checked. If the machine shuts down or a container ends first, the next install that uses a Store Entry starts a check that finishes it, and entries already checked are skipped. Entries checked longest ago come first, so checks that are always cut short still get through all of them. A list that can't be read is deleted.
- **A store that is never quiet is checked too.** Once a check has been owed for 10 minutes, it works for one slice of 50 ms after each install, once the store has been unused for 0.1 s. An install that starts at that moment can overlap the slice. That is the one case where checking eventually can cost an install time.

What this costs:

- A container or CI job that ends with its install, or within 5 s of it, is not checked. If its store is kept, the next install owes the check. If npm's exit also ends the container, the Extract Hook's worker may be killed before it writes its list, and nothing is owed.
- More installs can use a damaged entry before it is replaced: every install until the store has been quiet for 5 s, or for 10 minutes in a row of installs without a pause.

**This leaves the first install uncovered.** An install that uses a damaged entry installs the damage, where plain npm would have recovered. Only the installs after its check get a sound copy. [Checking Store Entries](../how-it-works.md#checking-store-entries) lists this and the other gaps.

### Deleting the store during a check

A user or a script can delete the store at any time, without a lock. `rm` lists a folder, deletes what it listed and then removes the folder, so a name added in between makes it fail with `Directory not empty`. The `Benchmark` workflow found this: it deletes the store of its recording run right after the install. A check also sealed the entries it looked up, which undid the user's `chmod` and made `rm` fail with `Permission denied`.

So a check looks for signs of a deletion before every write, and at least every 5 ms of work. It ends at the first one and leaves its list for the next check:

- `check.lock` or `store.lock` is gone, or a folder in `v2`, a shard folder of the entries or a shard folder of the records. npm-reflink never removes any of these.
- The entry it works on was sealed and became writable within the last minute. That is the `chmod` a user needs before `rm`.
- A damaged entry loses more paths within 0.1 s. A half-deleted entry looks damaged, so a check looks twice before it replaces one. An entry it can't read at all, twice for the same reason, is only that entry's error, and the check goes on with the others.

It also adds as few names as it can:

- It creates only the last missing folder of a path, so it can't bring back a deleted store.
- It creates the folders under `v2/records` when it starts, before it waits, and moves the record log into `v2/records`. During a deletion, `v2` itself is the folder with the longest time between listing and removal.
- It looks at the Store Lock without creating the file.
- When it sees a deletion, it takes back the records and folders it added within the last second. `rm` is usually still busy with other folders then, so it finds them gone.

Only the first sign proves a deletion. The other two can have another cause, such as a `chmod` of one entry. The check still ends, but it takes nothing back unless a lock or folder also goes missing within that second. Otherwise the records it had just filed would be lost, and an entry damaged since could be taken as sound.

A store of 479 packages, deleted at evenly spread moments of a check. "Records in the log" is the state after a normal install. "No records" is a store from an older release, where the check compares every entry with its tarball. Each cell has the failed deletions. The Btrfs `rm` rows are from run [51319296657](https://github.com/akshat-OwO/npm-reflink/actions/runs/51319296657). The other rows add up several versions of the fix:

| Filesystem | Deletion | Records in the log: before | after | No records: before | after |
| --- | --- | --- | --- | --- | --- |
| Btrfs | `rm -rf` as root | 141 of 150 | 0 of 150 | 111 of 150 | 0 of 150 |
| Btrfs | `chmod -R u+w`, then `rm -rf` | 134 of 150 | 0 of 150 | 143 of 150 | 0 of 150 |
| APFS | `rm -rf` as root | 9 of 60 | 1 of 210 | 48 of 60 | 0 of 210 |
| APFS | `rm -rf` | 14 of 60 | 0 of 210 | 25 of 60 | 1 of 210 |
| both | `npm-reflink gc --older-than 0s` | 0 of 120 | 0 of 210 | 0 of 120 | 0 of 120 |

**A small window is left.** `rm` can list a folder just after the check looked for signs and just before it writes there. Both failures with the fix are of this kind, each on a shard folder of the records. Closing it would take a lock that `rm` doesn't know about. `rm` then fails once, and a second `rm` succeeds, because the check has ended. The user docs say so, and the scripts here that delete a store retry.

`gc` is safe: it deletes only entries it has renamed, and a check adds nothing to those. `disable` doesn't touch the store, and `reap-trash` deletes only from `v2/trash`, where a check writes nothing.

## `npm-reflink verify`

The Entry Check covers what installs used and trusts unchanged times. `verify` covers the whole store and reads every file ([#226](https://github.com/akshat-OwO/npm-reflink/issues/226)).

- **It checks without a lock,** and pauses while an install holds the Store Lock or used the store within the last second. With the lock held for the whole run, an install that starts meanwhile would wait until every package is read. An entry can be replaced while `verify` reads it, so it reports a finding only if the folder is still the same, and otherwise looks again.
- **A repair takes the Store Lock as `gc` does,** for one entry at a time and only to rename folders. It unpacks the fresh copy and looks for saved builds before, and deletes what it set aside after. Under the lock it lists the entries again. If one was saved meanwhile, it unlocks and looks at that one too, because an install could have built it from the damaged entry. If a saved build can't be moved away, the damaged entry stays as it is, so that a later repair still finds it.
- **It doesn't need `v2/check.lock`.** The Entry Check's process holds it for a minute after an install. Records that aren't filed yet are read from `v2/new-records`.
- **It saves the hashes of an entry that matched its tarball only if `v2/sync/confirmed` lists the entry.** After a power loss, an install compares an unconfirmed entry that has hashes, and unpacks one that has none ([ADR 0014](0014-distrust-unsynced-entries-after-a-reboot.md)). Saving hashes for it could slow that install down.
- **A replaced entry is announced and synced like a new one.** Otherwise the next boot would trust it although it may never have reached the disk.

## Entries from older builds

They have no record and keep taking the Fast-Path. The check after the first install that uses one unpacks its tarball from npm's cache into a staging directory and compares the two by content. If they match, the entry gets an `Ingested` record. If they differ, the fresh copy replaces the entry. With no tarball, the entry gets an `Adopted` record. This costs one unpack per entry, once, in the background.

## Considered options

- **Check during Materialization.** On Linux the hardlink walk already reads each directory, so a prototype added only a `stat` per file and one record read per package. On `typescript` on Btrfs it added 4 to 6 ms at the median to installs of 121 to 153 ms, over 40 interleaved runs whose means did not separate. Rejected because APFS, where the check costs most, clones whole directories and has no walk to join.
- **Check only in the Extract Hook before use**, because npm's own install takes longer. Rejected: the check costs the same per entry there, and seconds on APFS are not hidden by npm's work.
- **Hash contents on every install.** Rejected: it reads every file of every package.
- **Hash files while unpacking them.** Dropped after the measurements [above](#why-an-install-doesnt-hash).
- **One record file for the whole store**, as for `v2/install-scripts`. Rejected: a check updates single records, and the file would have to be rewritten for each. One file only holds the records until they are filed.
- **Hash in the background after Ingestion.** Rejected for entries with a tarball, which don't need hashes. A Built Store Entry is hashed that way, but only while its files' sizes and mtimes are as recorded.
- **Take the whole record from the tarball at check time.** Rejected: the check would unpack every new entry again, about 15 s after a first `vscode` install, npm's cache can be cleaned by then, and Built Store Entries have no tarball.
