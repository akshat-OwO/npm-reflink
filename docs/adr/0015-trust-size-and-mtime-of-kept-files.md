# Trust the size and mtime of a kept file

A saved build is only right beside the dependencies it was made from. `npm install` keeps packages that are already in `node_modules`, and someone may have edited them ([#310](https://github.com/akshat-OwO/npm-reflink/issues/310)). So before the Build Cache restores or saves a build, it compares each kept package the build depends on with its Store Entry. A hardlinked file needs no comparison, because it is the store's file. A private file had to be read, together with the store's.

## Decision

A kept file with the size and the exact mtime of the Store Entry's file counts as unedited and isn't read. Any other file of the same size is read and compared, as before.

- **Known and accepted.** An edit that keeps the size and puts the old mtime back, as `touch -r` or `cp -p` can, goes unnoticed. The Build Cache then restores a build made with the unedited file. The user decided this on 2026-12-24. "A miss beats a wrong hit" stays the rule for everything else in the key.
- **An mtime on a whole second proves nothing.** Archives and container images cut mtimes to seconds or set all of them to one date, and an edited file then has the same mtime as the store's. Such a file is read.
- **Paths, symlink targets and execute bits** are compared either way.
- **The Entry Record stands in for the Store Entry.** A filed record ([ADR 0012](0012-check-store-entries-against-a-record.md)) already lists each path of the entry with its type, size, mode and mtime. So the kept folder is compared with the record first, and the entry isn't listed. Only a full match counts. On any difference, for a package that came inside another one's tarball, and without a readable record, the kept package is compared with the Store Entry itself as described here. The record says what was unpacked: a kept package that matches it counts as unedited even if its Store Entry was damaged since.
- **A differing mtime isn't an edit.** It only means that the file is read. That covers files npm unpacked itself, files the hook copied and Store Entries that were repaired.

## Why

One package with a saved build was added to 80 kept packages with 4,000 private files. On a machine with 16 cores and Btrfs, the check took 58 ms. The threads together spent 687 ms on reading files and 84 ms on listing folders and `stat`. With hardlinks, where nothing is read, the check took 15 ms.

Once the mtimes matched, listing folders and `stat` was all that was left, half of it for the Store Entries. With the records in their place, the check went from 12 to 4 ms with private files and from 17 to 5 ms with hardlinks on that machine. Reading and decoding the 80 records took 4 ms, summed over the threads.

macOS clones a package with one `clonefile`, which keeps the mtimes, so nearly all of its files are covered.

On Linux, `FICLONE` and copies make new files with new mtimes, so an install sets the store file's mtime on each private file it makes. So does the step that gives a hardlinked package private files before its scripts run. If that fails, the file is only read later. To pay for the extra system call, a file is created with its final mode, without write access for others while it is being written, and `fchmod` runs only if the mode came out different, as with a umask of 002 or a default ACL. That check runs once per package for each file mode, and once for its folders: they are all made by one process below one new folder, so a mode that came out right once comes out right again. While it comes out wrong, every file and folder is checked and corrected. A copy is one `copy_file_range` over the length `fstat` gave for the open source. If it stops early or isn't supported, `io::copy` goes on from there, and a source that turns out shorter fails the copy instead of leaving a short file with the store's time. Hardlinks and files copied into the store are left alone.

## Rejected

- **Time from the install.** The Hidden Lockfile's mtime isn't enough: an edit made before a later install that rewrites it looks old. Neither is a folder's ctime, because a later change in the folder moves it past an earlier edit.
- **Starting the check while npm unpacks.** It hides at most the time until npm asks for the build. A script that runs in between can still edit a file, so the check would have to run again.
