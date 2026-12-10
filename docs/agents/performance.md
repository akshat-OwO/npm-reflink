# Measuring performance

`docs/benchmarks.md` documents the harness (`scripts/bench.sh`, `scripts/bench-ab.sh`) and where each filesystem runs. This file covers how to make a speed claim that holds. Prefer extending the harness over writing a one-off driver: it already isolates caches, canonicalizes paths, and records tool versions and load.

## Cover every filesystem

Materialization uses `clonefile` on APFS, `FICLONE` on btrfs and xfs, and hardlinks on ext4, so a change that is flat on APFS can matter on Linux, and the reverse. A speed claim needs APFS and Linux btrfs, xfs and ext4.

- The Lima VM (`scripts/sandbox.sh`) is one per machine, `npm-reflink-dev`, bound to the checkout that created it. Run `limactl list` first. If another task's VM exists, wait for it or ask the user; deleting it destroys that task's run.
- The VM and its three 8 GiB disks use several GB. Check free space first (`df -h ~`) and tell the user if it is short.

## Measure cold every time

Every performance change reports the cold rows (`cold`, `cold-nolock`) next to the row it improves. Time cold installs with `scripts/bench.sh --registry mirror`: on the live registry, network stalls swing single cold runs by 3 to 4 times, which hides any real difference.

## Compare branch and main fairly

- For a before-and-after against a release, use `scripts/bench-ab.sh`. It times both builds in one interleaved pass (`bench.sh --build ... --interleave`).
- To compare a pull request with `main` and the latest release on every filesystem without a quiet machine of your own, run the `Benchmark` workflow with the PR's head commit as `commit` (`gh workflow run benchmark.yml -f commit=<sha>`). Trust its build-against-build verdicts, not its absolute times: hosted runners are shared. `docs/benchmarks.md` explains how it judges.
- For a smaller comparison you drive yourself, build both binaries in release mode, give each its own Package Store and npm cache on the same filesystem, and interleave runs of the two, alternating which goes first. Machine state drifts between sessions, so two sessions of the same binary can differ by more than the effect being measured.
- Report the spread (standard deviation or a confidence interval). A difference inside the spread is no change, not a win.
- Before trusting an npm-reflink row, read its path log: it must show `fast-path status=done` (or `noop` for `repeat`). A row that fell back measures npm's normal path.

## Keep the machine quiet

Nothing else heavy runs while timing: no `cargo build` or `cargo test`, no second benchmark, no subagent fetching web pages. Background load skews the timings, and the benchmark's own load can make a concurrent test run fail. `bench.sh` records the load average at the start and end; check it.

## Compare against current tools

- Use the latest published pnpm, bun and npm (`npm view pnpm version`), and record each version with the results. Use the same versions on every machine of a run.
- Check claims about other package managers, such as their implementation language or caching, against their current source, not memory. Both change between releases.
- Give every tool an isolated cache. pnpm without `--cache-dir` keeps registry data in `~/Library/Caches/pnpm`, and its cold runs then aren't cold.
- On macOS, pass canonical paths (`pwd -P`) for work directories and caches. `/tmp` is a symlink to `/private/tmp`, and npm's Arborist mishandles a cache reached through a symlink.
