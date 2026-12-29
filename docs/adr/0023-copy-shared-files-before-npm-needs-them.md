# Copy shared files before npm needs them

npm 10 runs the `prepare` script of a workspace or `file:` folder even with `--ignore-scripts`. When npm does such an install on a tree with hardlinks, every shared file needs its own copy before that script starts. The first install paid for all copies while npm waited, which made it slower than plain npm ([#413](https://github.com/akshat-OwO/npm-reflink/issues/413)).

On ext4 most of that time went into renames. ext4 writes a file to disk when a rename replaces another one (`auto_da_alloc`). Replacing 8,400 files took 720–1,400 ms, against 255–357 ms without that write.

## Decision

1. **Exchange names on ext4.** `renameat2(RENAME_EXCHANGE)` swaps the copy and the shared file, then npm-reflink removes the old name. This replaces the file atomically without forcing a write. If the exchange fails, a plain rename follows.
2. **Copy while npm loads.** Once npm has read its config, the hook sends `copy-ahead` for an npm 10 `install` or `rebuild` with `--ignore-scripts`. The worker does nothing unless the lockfile links a folder that has a `prepare` script. It changes nothing in the project and takes no project lock.
3. **Exchange whole folders.** The early copy repeats each folder that holds only shared files, with its modes and modification times. Before `prepare`, `isolate-tree` looks at the tree again and exchanges each folder whose files and folders all have the same inode and change time as before. Other files are replaced one by one. A file is copied again inside the project if it changed, or if its early copy can't be moved, as between two mounts. It then checks the folder it took out, and puts it back if something changed in the meantime. If that fails, it moves the changed folder to `<store>/v2/kept/`, and the hook prints a warning with the path. If that move fails too, the folder stays in the trash, and the warning says to copy it elsewhere before `gc` deletes it. About 470 exchanges stand in for 10,291 renames.

The copies live in `<store>/v2/trash/`. After the exchange the old folders are already there, and a detached `reap-trash` deletes them. If npm never needs the copies, the worker deletes them when npm ends. `gc` removes what a killed worker leaves, once it is an hour old. The worker refuses copies older than 30 minutes, so `gc` can't be deleting a folder it is about to exchange.

A folder is copied ahead only if its user and group match the store's. It must have no setuid, setgid or sticky bit, and no extended attribute except our marker. A copy made in the store wouldn't inherit those from the project. macOS doesn't copy ahead, because APFS clones are private already.

## Consequences

After a power loss within seconds of the install, a replaced file on ext4 can be empty, like any file a package manager has just written without a sync. Plain npm wouldn't have rewritten these files. Syncing them would bring back the cost this decision removes.

Copying competes with npm for processor time and disk, so the first install or `npm rebuild` of such a tree can still take longer than with plain npm. The maintainer accepted this as an exception to the rule against slowdowns, on ext4, Btrfs and XFS, because it happens once per shared tree. The [platform limits](../platforms.md#limitations) give the times.

## Considered options

- **Stage beside `node_modules`.** Rejected: a workspace pattern such as `**` could match a `package.json` in the copies while npm looks for workspaces.
- **Replace files while npm still loads.** Rejected: npm 10 compares folder times with the Hidden Lockfile, and Arborist would read a changing tree.
- **Copy every tree ahead, whatever its scripts.** Rejected: most installs never need private files.
- **More threads or a lower priority for the early copy.** On ext4 with 4 cores, neither one, two or eight threads nor a nice value of 15 was consistently faster than four threads.
- **One thread on Btrfs.** Rejected: a benchmark with only copies and renames was faster with one thread, but `isolate-tree` took about 1.2 s with one thread and 1.0 s with four.
- **Start copying before npm reads its config.** Rejected: in three of four cases it changed nothing measurable, and the gain for `npm rebuild` on Btrfs (226 ms, 95% interval -8 to 364) could be noise. The hook would also have to guess npm's cache folder and umask.
- **Delete the old folders after npm ends.** Rejected: no measurable difference on ext4 or Btrfs.
- **Read and write files under 16 KiB on Btrfs instead of cloning them.** Rejected: about 0.5 s slower.
