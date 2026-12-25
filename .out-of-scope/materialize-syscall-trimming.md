# Trimming per-package checks in the Materialization batch

Skip proposals to speed up warm Materialization by removing or caching the work around each package's kernel calls. That covers the metadata reads and overlap check in `materialize_masked`, the mode check after an APFS `clonefile`, repeated clone capability cache writes, the directory `chmod`s, the hardlink marker, the sort of each directory listing, and the `fchmod` after each Linux `FICLONE`. It also covers resolving paths relative to directory descriptors instead of from the root for every `link`.

On btrfs, XFS and ext4, removing all of the checks at once, unsafe ones included, did not change warm install time beyond noise. A separate trial of `linkat` relative to directory descriptors didn't either. On APFS only a standalone batch outside an install was measured: removing all checks, unsafe ones included, cut its mean from 834 to 809 ms. The effect on a whole APFS install was not measured.

## Why this is out of scope

[Issue #171](https://github.com/akshat-OwO/npm-reflink/issues/171) counted and timed every filesystem call of the package batch with temporary timers, then removed one source of work at a time.

### Which backend each package uses

Linux Package Stores hold only read-only Store Entries: `supports_writable_entries` is false outside macOS. A package uses `Mode::Mutable` when its lockfile entry has `hasInstallScript`, or every package does when a root or workspace install script will run. Otherwise it uses `Mode::Shared`.

The instrumented warm installs below confirmed this on each Linux filesystem. Of the 2,116 packages Gutenberg installs:

- 2,109 were read-only entries in `Mode::Shared`, hardlinked file by file (74,371 `link` calls) on btrfs, XFS and ext4 alike.
- 7 were mutable, because they have `hasInstallScript` even under `--ignore-scripts` (`core-js`, `core-js-pure`, `esbuild`, `nx`, `unrs-resolver`, `@parcel/watcher`, `fs-ext-extra-prebuilt`). Their 9,078 files were cloned with `FICLONE` on btrfs and XFS and copied byte by byte on ext4.

A first scratch harness for this issue did not match that mix. It materialized every entry of a warm store outside an install, and it used copies of APFS writable entries on btrfs and XFS. So it timed `FICLONE` for all 90,667 files there, a path a warm `--ignore-scripts` install takes for only 7 packages. Its Linux numbers are not used here. Its APFS numbers are kept below, labeled as that harness.

### Real warm installs on Linux

The Lima sandbox (4 vCPUs, 5 GiB) ran `npm install --ignore-scripts --no-audit --no-fund` on Gutenberg `b57a0d1` without a lockfile, with the hook, a warm Package Store and npm cache on the filesystem under test, npm 12.2.3, Node 24.24.0, and `install-strategy=linked`. These are the `warm-nolock` conditions of the [#166 probes](https://github.com/akshat-OwO/npm-reflink/issues/166#issuecomment-7688492706). Packuments came from a replay of `scripts/bench-registry.mjs` with no link emulation. Every run logged `post-resolve fast-path: status=done`.

One instrumented install per filesystem. Times are summed across the rayon workers, so they add up to more than the batch's wall time and can't be converted to it: calls on different workers overlap, and they may wait on each other inside the kernel. The package batch's wall time comes from the `packages=` field of the debug log.

| Call | Calls | btrfs | XFS | ext4 |
| --- | ---: | ---: | ---: | ---: |
| Package batch, wall | 1 | 717 ms | 212 ms | 558 ms |
| Package work, summed | 2,116 | 2,855 ms | 630 ms | 1,476 ms |
| `link` | 74,371 | 1,868 ms | 285 ms | 549 ms |
| `mkdir` inside packages | 7,514 | 239 ms | 73 ms | 195 ms |
| `mkdir` of package roots | 2,116 | 53 ms | 16 ms | 45 ms |
| `chmod` of directories (inside + roots) | 9,630 | 35 ms | 13 ms | 95 ms |
| `read_dir` | 9,630 | 61 ms | 30 ms | 71 ms |
| Sort of each listing | 9,630 | 2 ms | 2 ms | 3 ms |
| Hardlink marker (`lsetxattr`) | 2,109 | 31 ms | 3 ms | 3 ms |
| `stat`, `lstat` and two `canonicalize`s before each package | 2,116 | 28 ms | 21 ms | 30 ms |
| Mutable files: open and `fstat` the source | 9,078 | 17 ms | 13 ms | — |
| Mutable files: create the destination | 9,078 | 232 ms | 52 ms | — |
| Mutable files: `FICLONE` | 9,078 | 234 ms | 78 ms | — |
| Mutable files: `fchmod` | 9,078 | 6 ms | 10 ms | — |
| Mutable files: copy (open, create, copy, `fchmod`) | 9,078 | — | — | 450 ms |

`link`, `mkdir` and the mutable files' create, clone or copy take 80 to 92% of the summed time. The calls a proposal could remove (directory `chmod`, sort, marker, checks before each package and `fchmod`) take 4 to 9%.

### What removing the checks measured

Each variant ran with one or more of these removed. Variants ran in random order in each of 10 rounds per filesystem. Times are mean ± sample standard deviation in ms.

| Variant | btrfs batch | XFS batch | ext4 batch | btrfs install | XFS install | ext4 install |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Unchanged | 722 ± 69 | 273 ± 49 | 298 ± 30 | 4,678 ± 155 | 4,726 ± 576 | 4,561 ± 441 |
| No directory `chmod` (unsafe) | 723 ± 96 | 253 ± 57 | 296 ± 36 | 4,596 ± 155 | 4,531 ± 443 | 4,430 ± 264 |
| No hardlink marker (unsafe) | 718 ± 94 | 273 ± 48 | 319 ± 41 | 4,660 ± 200 | 4,534 ± 392 | 4,683 ± 386 |
| All of the above, no sort, no `lstat` or `canonicalize` (unsafe) | 682 ± 31 | 267 ± 48 | 291 ± 24 | 4,589 ± 159 | 4,687 ± 388 | 4,539 ± 404 |

Every difference is inside the spread, even with every check gone.

A separate trial, run apart from the rounds above, resolved each `link` relative to open source and destination directory descriptors (`linkat`) instead of from full paths. That cut the summed `link` time by about 15 to 30% on XFS and ext4, and not at all on btrfs. Interleaved with the unchanged build, the batch took 225 ± 45 against 232 ± 63 ms on XFS (12 rounds) and 851 ± 186 against 825 ± 134 ms on btrfs (12 rounds). On ext4 the paired difference was −22 ± 47 ms in 12 rounds and −28 ± 101 ms in 20 more, with the variant faster in 18 of 32 rounds. Whole installs did not change beyond their spread. At most this is about 25 ms of a 4.6 s install, which no benchmark here can separate from noise.

### APFS, from the scratch harness

On APFS every package is one `clonefile` of a writable entry, so the scratch harness above runs the same calls per package as an install, though not inside one. It materialized all 2,184 entries (90,667 files) of a warm Gutenberg store in parallel through `Materializer::materialize_package` on an Apple M5 with 10 workers. The warm lockfile Fast-Path probe on the same store reported `packages=814ms`.

| Call | Calls | Summed |
| --- | ---: | ---: |
| `clonefile` | 2,184 | 8.2 s (98.7%) |
| Two `canonicalize` calls for the overlap check | 2,184 pairs | 51 ms |
| `stat` source, `stat` parent, `lstat` destination | 6,552 | 16 ms |
| Mode check of the clone (2 `lstat`s) | 4,368 | 37 ms |
| Clone capability cache write after a success | 2,184 | 0.2 ms |

The batch took 821 to 867 ms with 2, 4, 6, 10 or 16 workers, and the same when the destinations were spread over 16 parent directories. So `clonefile` did not scale with workers on one volume, as [replacing-arborist.md](replacing-arborist.md) also observed. Where it serializes was not established.

Batch wall time over 12 interleaved rounds, mean ± SD: unchanged 834 ± 15 ms, no repeated cache write 838 ± 27, no `canonicalize` 852 ± 46, no destination `lstat` 839 ± 22, no mode check (unsafe) 821 ± 21, no checks at all (unsafe) 809 ± 24. Only this standalone batch was timed, so the about 25 ms lower mean with every check removed is not an install result. No whole APFS install ran with the checks removed, and its end-to-end effect is unmeasured.

### Why the unsafe removals stay

- The mode check of an APFS clone is how a writable entry whose modes a store restore reset still gets the full walk.
- The overlap check is what stops a destination inside its own source.
- `fchmod` gives a cloned or copied file npm's exact mode under npm's `umask` config, which can be stricter than the process umask, and under a default ACL on the parent, which replaces the umask at create time. Until then the file stays owner-only (`0o600`).
- A directory `chmod` does the same for directories: `mkdir` applies only the process umask, or the parent's default ACL instead, and keeps a setgid bit inherited from the parent.
- The hardlink marker lets a later install with scripts find Store-backed read-only files after `gc` has dropped their link count to 1.

The safe ones, skipping a repeated cache write or the destination `lstat` that duplicates the `EEXIST` from `clonefile` and `mkdir`, saved nothing measurable.

What remains is `link`, `clonefile`, `FICLONE`, `mkdir` and create work in the kernel, one call per file, directory or package. Cutting it means materializing fewer inodes, which changes the `node_modules` tree npm would produce. Parallel parent directory and symlink creation is tracked separately in #172.

### Limits of this evidence

- Gutenberg only, with `--ignore-scripts` and npm 12.2.3. VS Code was not instrumented on Linux. An install that runs a root install script materializes every package as mutable, so it clones every file on btrfs and XFS and copies every file on ext4. That mix was not measured, and npm 12 falls back for root install scripts anyway.
- The Linux filesystems were virtio disks of a VM on a Mac, not native disks. The VM's load rose during long runs, and batch times of the same build moved by 100 ms or more between sessions.
- The APFS numbers come from the scratch harness on one Apple M5. No APFS install ran with the checks removed.
- The per-call timers add two clock reads per call. The rounds ran with them off.
- One instrumented install per filesystem gave the call table. The batch times there differ from the rounds and from #166 (1,102 ms on btrfs, 213 ms on XFS and 449 ms on ext4 there).

A future proposal should start from a kernel-level profile of a real install that shows a call other than `link`, clone, `mkdir` or create taking more than a few percent of the package batch.

## Allowed since #354: checking once per package instead of always setting the mode

Skipping the mode check stays ruled out. What changed is how private files and folders get their mode:

- A private file is created with its final mode, without write access for others. `fstat` then checks the mode, and `fchmod` runs when it differs.
- Within one package, a file mode that came out right once isn't checked again, and folders skip their `chmod` once one of them came out right. The package's own folder always gets its `chmod`, which also clears an inherited setgid bit. While a mode comes out wrong, as with a stricter npm `umask`, a process umask of 002 or some default ACLs, every file and folder is still checked and corrected.

This was measured in a case the limits above list as not measured: every package gets private files. With `NPM_REFLINK_HARDLINKS=0`, a warm `npm ci` of 522 packages (12,788 files) on btrfs took 3.4 ms less of about 467 ms with one check per package than with one per file (95 % interval 1.5 to 5.7 ms, 5 GitHub runners, npm 12.2.3). That made up for setting each file's mtime ([ADR 0015](../docs/adr/0015-trust-size-and-mtime-of-kept-files.md)). Hardlinked installs weren't timed with it, and the finding above that they gain nothing measurable stands.

## Prior requests

- [#171](https://github.com/akshat-OwO/npm-reflink/issues/171): "Reduce redundant filesystem operations during package materialization"
