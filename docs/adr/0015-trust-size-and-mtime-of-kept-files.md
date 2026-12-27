# Trust the size and mtime of a kept file

`npm install` can retain locally edited dependencies ([#310](https://github.com/akshat-OwO/npm-reflink/issues/310)). Before saving or restoring a build, compare each retained dependency with its Store Entry. Hardlinks already share the same file. Private copies previously required reading both files.

## Decision

A kept file with the size and the exact mtime of the Store Entry's file counts as unedited and isn't read. Any other file of the same size is read and compared, as before.

- **Known and accepted.** An edit that keeps the size and puts the old mtime back, as `touch -r` or `cp -p` can, goes unnoticed. The Build Cache then restores a build made with the unedited file. The user decided this on 2026-12-24. "A miss beats a wrong hit" stays the rule for everything else in the key.
- **An mtime on a whole second proves nothing.** Archives and container images cut mtimes to seconds or set all of them to one date, and an edited file then has the same mtime as the store's. Such a file is read.
- **Paths, symlink targets and execute bits** are compared either way.
- **`getattrlistbulk` may only answer "unchanged", and only on APFS.** On macOS it reads the names, sizes, modes and mtimes of a whole folder at once. If every file of a package matches by the rules above, the package is unchanged. Anything else, such as a symlink, a file flag, an error or a whole-second mtime, sends the package to the comparison with `lstat`. On HFS+, exFAT and NFS, `getattrlistbulk` sometimes returned an older mtime than `lstat` right after an edit, so it isn't used there. On APFS it matched `lstat` after each of 4,000 edits.
- **A differing mtime isn't an edit.** It only means that the file is read. That covers files npm unpacked itself, files the hook copied and Store Entries that were repaired.

## Why

One package with a saved build was added to 80 kept packages with 4,000 private files. On a machine with 16 cores and Btrfs, the check took 58 ms. The threads together spent 687 ms on reading files and 84 ms on listing folders and `stat`. With hardlinks, where nothing is read, the check took 15 ms.

macOS clones a package with one `clonefile`, which keeps the mtimes, so nearly all of its files are covered.

Linux `FICLONE` and regular copies create new timestamps. Restore the store file's mtime on private files, including packages made private before scripts. If setting it fails, a later comparison reads the file. Hardlinks and copies into the store need no adjustment.

Create files with their final mode and no temporary write access for others. Use `fchmod` only for differences caused by umask or default ACLs. Within a package, check each mode and the directory mode until each succeeds. One process creates them under the same fresh parent.

Copy the length returned by `fstat` with one `copy_file_range` call. If unsupported or partial, continue with `io::copy`. A shorter source fails the copy so a truncated file never inherits the store timestamp.

## Rejected

- **Time from the install.** The Hidden Lockfile's mtime isn't enough: an edit made before a later install that rewrites it looks old. Neither is a folder's ctime, because a later change in the folder moves it past an earlier edit.
- **Starting the check while npm unpacks.** It hides at most the time until npm asks for the build. A script that runs in between can still edit a file, so the check would have to run again.
- **Comparing with the Entry Record instead of the Store Entry.** The record already lists each path with its size, mode and mtime, so the Store Entry needn't be listed, but adding a package to 80 kept ones got only 0 to 4 ms faster on Linux, and 7 ms on APFS with an interval from −6 to 20.
