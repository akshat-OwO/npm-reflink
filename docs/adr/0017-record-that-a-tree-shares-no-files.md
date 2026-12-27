# Record that a tree shares no files

With `NPM_REFLINK_HARDLINKS=0`, edits must stay local. Root scripts such as `patch-package` also need private files even if an earlier install skipped scripts.

Through 0.7.0, the check covered only known packages and recorded paths. It cleared the marker despite missing nested trees and script-created links to dependencies.

A full scan finds both. On Linux it took 10–30 ms for 385 packages with 8,036 files. Record the result so unchanged trees can skip that cost.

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
