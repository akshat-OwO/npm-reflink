# Speculative APFS clones during warm resolution

Avoid cloning a whole warm Package Store working set during Arborist resolution and synchronously deleting it if the post-resolve Fast-Path declines. A late decline leaves npm with the same tree to install and adds several seconds of cleanup.

In the APFS Gutenberg probe, package work took 946 ms of the 1,408 ms spent in Materialization. Creating parent directories took 208 ms and symlinks took 232 ms. Even hiding all package work would recover less time than a late decline spent deleting the clones.

## What the experiment measured

For [issue #166](https://github.com/akshat-OwO/npm-reflink/issues/166), a disposable hook on `ecc3f08` timed the first `buildIdealTree` with Resolution Prefetch active. The project was Gutenberg at `b57a0d1` on APFS with Node 26.15.0, npm 12.2.3, no lockfile, a warm cache and a recorded mirror (50 ms RTT, 200 Mbit/s). Each run started with a clean checkout and used `npm install --ignore-scripts --no-audit --no-fund`.

Four pairs of runs alternated which went first. Both runs forced a decline after resolution and let npm finish. In one run per pair, eight workers also cloned 2,187 writable Store Entries with `clonefile` into a disposable sibling directory during resolution. After the workers finished, the hook timed deleting that directory before returning control to npm.

| Time in seconds, mean ± sample standard deviation | Without staging | With staging |
| --- | ---: | ---: |
| Resolution | 2.66 ± 0.12 | 3.27 ± 0.16 |
| Removing clones | — | 4.11 ± 0.10 |
| Entire install after a forced decline | 5.65 ± 0.24 | 10.35 ± 0.46 |

Interleaved reference installs on the same warm cache took 5.74 ± 0.46 s with v0.4.1 and 18.75 ± 1.20 s with plain npm. Every run reported 2,116 packages added. The staged decline exceeded the release time even though all cloning finished during resolution.

This stress test started the whole batch at once. It measures contention during resolution and the cost of discarding a full batch. It cannot isolate cache reads from other resolution work or predict how much a selective implementation would stage. Revisit if a design can avoid that cleanup on decline and demonstrate that overlapping work leaves resolution and fallback times intact.
