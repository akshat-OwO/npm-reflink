# Record that a tree shares no files

With `NPM_REFLINK_HARDLINKS=0`, no file in `node_modules` may be a hardlink into the Package Store, or an edit changes every project that uses the package. An existing tree can hold such files anywhere: in a `node_modules` folder deep inside a package, or in a package whose script linked to another package's file. Releases up to 0.7.0 looked only in the packages they knew and only at paths their Store Entries have, and removed the hardlink marker afterwards. They missed both cases, and later installs couldn't tell.

With hardlinks on, the same holds before the project's own scripts run, such as `patch-package` in a `postinstall`. They edit any file of the tree, and an earlier install without scripts may have hardlinked it.

Only a look at every file of the tree is sure to find them. For 385 packages with 8,036 files that takes 10 to 30 ms on Linux, too much for every install.

## Decision

After a look at the whole tree finds no shared file, npm-reflink sets the extended attribute `user.npm_reflink.own_files` on the root's `node_modules`. It holds the Hidden Lockfile's device, inode, size, modification time and change time, and a hash of the names of the `node_modules` folders that were looked at. A later install skips the look when all of these still match and no package has the hardlink marker.

- **It goes stale by itself.** Every npm, every older npm-reflink and every install with hardlinks writes the Hidden Lockfile when it changes the tree. An install killed before that leaves the marker on the packages it hardlinked. A new tree is a new folder without the attribute.
- **Our own installs renew it.** With hardlinks off, npm-reflink and npm write only private files. So when the tree was done before an install, it is done after it. The Fast-Path renews the attribute after its last write. After an install npm finishes, the hook does it through the worker. A `node_modules` folder that was there before and wasn't looked at blocks the renewal.
- **Own scripts use it too.** With hardlinks on, installs that run the project's own scripts make only private files. So the tree is looked at once, before the first such install, and the attribute answers from then on.
- **When in doubt, look again.** No attribute, a filesystem without attributes, or a folder of another user costs time, never correctness. Setting the attribute can't fail an install and doesn't change the folder's modification time, which npm compares with the Hidden Lockfile's.

A file that something else hardlinks into the tree later isn't found until the next look. That can be a tool of the user's, or a package's install script that links a file from its own cache. Plain npm leaves such a link too. Dropping the record after every install with scripts would make the next install look at every file, only to undo what the script did.

## Considered options

- **Trust a missing hardlink marker.** Rejected: 0.6.0 and 0.7.0 removed the marker and left files shared.
- **A file in `node_modules`, or an entry in the Hidden Lockfile.** Rejected: npm doesn't write it, so the tree or the lockfile would differ from npm's.
- **A record in the Package Store.** Rejected: it would have to follow a project that is moved, copied or deleted.
- **Compare each file with its Store Entry.** Rejected: that is how the two cases were missed. A link count needs no store and also finds files of a store that is gone.
