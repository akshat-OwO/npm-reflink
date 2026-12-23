# Distrust Store Entries that weren't synced before a reboot

npm-reflink writes a Store Entry, renames it into place and doesn't wait for the disk. After a power loss, the entry can be there while its files are empty or hold zeros. `Store::lookup` accepted it, so every later project got the damage ([#225](https://github.com/akshat-OwO/npm-reflink/issues/225)). The Entry Check ([ADR 0012](0012-check-store-entries-against-a-record.md)) only finds it after the first install used it, and only if a size or mtime differs.

## Decisions

- **Sync after npm exits, and late.** `check-entries` syncs the store's filesystem once no install has used the store for 60 seconds. Installs never wait for it. The first version synced after 5 seconds, together with the check. A second `gutenberg` install that started at that moment took 0.29 s longer than on main (1.94 s against 1.65 s, [33 rounds on Btrfs](https://github.com/akshat-OwO/npm-reflink/actions/runs/51393270710)). Linux writes new data out by itself after about 30 seconds, so a later sync finds little left to do. The price is a longer time in which a power loss makes the next install check its entries.
- **A shutdown doesn't wait for the 60 seconds.** On Linux, `check-entries` reacts to SIGTERM and SIGHUP: it asks `systemctl is-system-running`, and if the answer is `stopping`, it ends its wait or its check, syncs and confirms. systemd then gives it 5 to 90 seconds, depending on the system and the service. If it's killed before it finishes, the mark stays. SIGTERM alone doesn't mean a shutdown: systemd also sends it when a service ends, and a sync there would make `systemd-run --wait npm ci` wait for the disk. So on any other answer, without systemd, or without an answer within a second, the process ends as it would without this. macOS isn't covered, because we couldn't test a shutdown there.
- **Nothing new, nothing to do.** Without a mark, the check neither lists the entries nor syncs.
- **One mark per boot instead of a note per entry.** Before the first new entry is renamed into place, the install creates `v2/sync/boot-<boot id>`. The name carries the information, because a name can survive a power loss when contents don't. The contents only help to recognize a copy, see below. A mark without them counts. Later installs in the same boot find the mark, until a sync removes it. An install that adds nothing doesn't create it.
- **The list says what is safe, not what is missing.** After a sync, `v2/sync/confirmed` lists every entry that was there when the sync began. A list of unsynced entries could lose its end in the same power loss, and nobody would know. The confirmed list has a checksum and is synced before it replaces the old one, and only then the mark goes. A damaged list confirms nothing.
- **An entry is identified by its inode number and creation time.** An entry that was deleted and added again is a new one, although its path is the same. The mtime can't tell, because installs set it to note the last use.
- **After a reboot, check before use.** The user decided this on 2026-12-23: an install checks entries whose sync was never confirmed before it uses them, and that one install may be slower than v0.6.0. It covers only entries without a confirmed sync, only the ones the install needs, and only until they are confirmed once.
- **Checking means unpacking again.** Records of unpacked entries have no content hashes, so a comparison would read the tarball anyway, and the entry from a cold disk on top. Setting the entry aside and unpacking it is less work, and it is the path an install already takes for a missing package. File sizes alone prove nothing: a file can have the right size and hold zeros. An entry whose record has hashes, such as a Built Store Entry, is compared with them, because running its scripts again costs more.
- **The rest is settled in the background.** The next Entry Check compares the unconfirmed entries no install needed with npm's cache. It keeps the sound ones, replaces the others and drops those it can't compare. After its sync, the old mark goes.

## The order of events

1. The install creates the mark, then renames the entry into place.
2. Later, `check-entries` renames the mark to `boot-<boot id>.syncing` and then looks whether an install holds the Store Lock. If one does, it could have seen the mark under its old name, so the renamed mark stays and the sync tries again later. If none does, every install that starts from now on creates a new mark.
3. It lists the entries, syncs, writes the confirmed list and deletes `boot-<boot id>.syncing`.

A crash between any two steps leaves a mark. The next boot has another id, so the mark says that entries may be missing from the list. If an install starts while the sync is being prepared, the sync stops and waits for the next quiet time. If a folder can't be read, the mark stays.

While a mark of another boot is left, each entry added in the new boot is noted in `v2/sync/vouched-<boot id>` before it is renamed into place. Otherwise the next process would distrust it too. This file needs no protection against a power loss: the boot after that ignores it. Setting aside happens under a lock on this file, so two installs can't take away each other's new entries. When two installs replace the same entry at once, both note theirs and one of them wins the rename, so every noted identity of a package counts, not only the last.

## Nothing waits without an end

- **An install never waits for the check.** The check looks at the Store Lock without holding it for any work.
- **An install waits at most 2 seconds, once, for the lock on `vouched-<boot id>`.** Holders keep it for a few file operations and never while they compare contents. If it still isn't free, for example because the holder was suspended, the install uses the store as v0.6.0 did until it ends. It still compares an entry whose record has hashes, which needs no lock, and doesn't use one that differs. It doesn't set that entry aside either, because another process may be replacing it.
- **Nothing waits for `check-entries`**, which now lives for at least 60 seconds after an install that adds packages. It has its own process group and none of npm's open files. If something ends it early, such as the end of a container or a CI job, the mark stays.

## What it relies on

If the rename of an entry survives a power loss, so does the mark created before it.

- **ext4, XFS and Btrfs** write metadata changes in order: ext4 through its journal, XFS through its log, Btrfs in whole transactions. ext4 without a journal gives no such promise.
- **Btrfs** has one exception. `fsync` of a single file saves that file and its names ahead of the transaction. Nothing calls `fsync` on a file in a Store Entry, and projects on Btrfs could only do it through a hardlink.
- **APFS** isn't documented in this detail. That it keeps the order is an assumption.
- The disk must keep what it reported as written.

## Which boot is it

- **Linux:** `/proc/sys/kernel/random/boot_id`. A Docker container sees the id of the host's kernel. systemd-nspawn and LXC mount a file with an id of their own over it, which changes with every start of the container. That file isn't on procfs, so npm-reflink recognizes it and treats the boot as unknown.
- **macOS:** `kern.bootsessionuuid`.
- **Unknown**, in such a container or on Linux without `/proc`: installs use every entry, as before this change. They can't tell a reboot from the next install, so any check would slow every install, not only the first one after a reboot. The mark is then `boot-unknown`, and entries are still synced. If the host uses the same store, it can't tell a reboot from the container's marks either, so the store counts as shared, see below.

## When a mark of another boot doesn't count

A check that isn't after a reboot of this machine would only make installs slower, again and again. So a mark counts only where npm-reflink can tell a reboot. Everywhere else installs use the store as v0.6.0 did.

- **A copied store.** A CI cache saves the store when the job ends, often before the sync, so the restored store holds a mark. The archive was read from memory, not from a disk that lost data. The mark therefore contains its own inode number and creation time, and on Btrfs the id of its subvolume, so that a snapshot counts as a copy too. If they don't match the file, it's a copy. Comparing the creation time with the mtime isn't enough: macOS moves the creation time back when a tool restores an older mtime. A mark whose contents were lost can't be told from a copy of one, so it counts.
- **A store that another machine may use**, on a network drive or in a folder shared with a virtual machine, or that a process with an unknown boot uses. The other machine has another boot id although nothing rebooted, and setting an entry aside could take it from an install there. A store counts as shared if it's on any filesystem but ext4, XFS, Btrfs, tmpfs or APFS. A process that sees such a filesystem, or no boot id, leaves `v2/sync/maybe-shared`, because the machine that has the disk sees nothing unusual. That file counts whatever it contains: the other machine can see different inode numbers and creation times, so a file it wrote would look like a copy. It stays until someone deletes it, so one install in such a container turns the check off for good, and a copied store keeps it off too. That is the safe side: the store then works as in v0.6.0.
- **A container's own filesystem** (overlayfs). `RUN npm ci` ends before the sync, so the image keeps the mark. On the machine that built the image, the layer is the original and not a copy, and what a container confirms is gone with the container. After a reboot, every new container would check again. npm-reflink can't tell that layer from the container's own files, so it doesn't distrust entries on overlayfs. It still syncs them. A store in a volume is on the volume's filesystem and is protected.
- **A filesystem without creation times.** Entries can't be identified, so `confirmed` could never name one.
- **A store this user can't write to.** Nothing could be set aside or confirmed, so the check would come back with every install.

Docker's old `btrfs` storage driver is covered by the subvolume id. A machine that always stops before the sync does pay the check each time it starts, unless it runs Linux with systemd and shuts down normally. Its entries really were never synced. So does one that restarts after a logout that ended the background process, if no install ran in between: at the logout, the system isn't stopping.

## Other state an install trusts

| State | After a power loss |
| --- | --- |
| Built Store Entries, prepared Git dependencies | Store Entries like the others. The mark covers them. |
| `v2/records`, `v2/new-records` | Checksum per record. A record that was lost or cut off leaves an entry without a record, which is compared with the tarball. |
| `v2/git`, `v2/integrity`, `v2/manifest-bins` | Each file repeats its key and ends with a newline. A file that is empty, cut off or has zeros is a miss. A Git Memo record whose entry is gone is a miss too. Before this change, a Git Memo record cut off right before its warnings still counted, without them. |
| `v2/git` secret | Synced before it gets its name. |
| Packument Index | The hook checks its key and every field, and builds it again if anything is off. Each part it reads from npm's cached packument has a hash in the index. |
| `v2/install-scripts` | A line counts only if it is whole. What it says about a tarball doesn't depend on the entry on the disk. |
| `v2/pending-checks` | A list that can't be read is deleted. The next install that uses the entries owes the check again. |
| `v2/repairs`, `v2/repair-notices` | Only messages. A line that can't be read is skipped. |
| npm's cache | npm-reflink checks the hash of each tarball it reads there, as npm does. |

## What it costs

The worst case is an install that trusts no entry at all and unpacks every package from npm's cache. Measured as `npm ci --ignore-scripts` of `gutenberg` with an empty store and a cold disk cache, medians of paired rounds:

| System | No entry trusted | Plain npm, full npm cache | v0.6.0, full store |
| --- | ---: | ---: | ---: |
| [Linux, Btrfs](https://github.com/akshat-OwO/npm-reflink/actions/runs/51386038424), 29 rounds | 10.35 s | 34.5 s | 2.85 s |
| [macOS, APFS](https://github.com/akshat-OwO/npm-reflink/actions/runs/51387523391), 15 rounds | 21.0 s | 45.7 s | 6.0 s |

A repeat install that adds nothing creates no file and needs about 3,600 more instructions. The first install of a boot that adds packages creates one empty file and starts the check process: 3.3 million more instructions on 162 million with 400 packages.

## Considered options

- **Sync during the install.** Rejected: it makes every cold install wait for the disk.
- **Use the entry first and check it afterwards.** The first install after a power loss would be as fast as any other, but could install damaged files. The user chose the check.
- **Set aside every unconfirmed entry at the first install.** Simpler, because no install has to look at single entries. Rejected: entries other projects need would be unpacked again although a background comparison can save them.
- **Compare times instead of keeping a list**, so that entries changed after the mark was created are suspect. Rejected: the clock can jump back, for example right after a boot.
- **`fsync` each new file.** Rejected for now: a `gutenberg` install adds tens of thousands.
