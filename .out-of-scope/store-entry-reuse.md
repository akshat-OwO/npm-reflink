# Reusing Package Store entries across Fast-Path phases

Skip proposals to save the second Package Store lookup in a warm Fast-Path Install by passing the `StoreEntry` values from the store check (`CacacheBridge::ensure_all_with_aliases`) to the end of `ensure_store_entries` instead of calling `Store::lookup` again for every integrity. The change was built, reviewed and benchmarked, and it measured the same as `main` on APFS and btrfs.

## Why this is out of scope

[Issue #174](https://github.com/akshat-OwO/npm-reflink/issues/174) proposed it after the triage of benchmark run [49964060138](https://github.com/akshat-OwO/npm-reflink/actions/runs/49964060138) (`main` at `41641bd`). That run showed a 457 ms `cacache` phase on APFS `gutenberg` `warm-worktree` and 100–230 ms outside every timed phase on APFS `gutenberg` and `vscode`. The serial second lookup loop had no timer, so it was a suspect for that untimed time.

[PR #215](https://github.com/akshat-OwO/npm-reflink/pull/215) implemented it: `Report` carried each hit's and bridged entry's `StoreEntry`, and the final loop took entries from the last round's report, falling back to `Store::lookup` for anything an earlier round ensured. It saved one `Store::lookup` per package, at least four `lstat` calls on Linux.

### What it measured

Head against `main` (`c1480c2`), hyperfine wall-clock seconds, mean ± standard deviation.

| Where | Scenario | Runs | head | main |
| --- | --- | ---: | ---: | ---: |
| Linux btrfs, 16 cores, local | `gutenberg` `warm-worktree` | 10 interleaved | 1.559 ± 0.091 | 1.563 ± 0.092 |
| Linux btrfs, 16 cores, local | `gutenberg` `cold` | 6 interleaved | 18.085 ± 0.031 | 18.090 ± 0.028 |
| macOS APFS, M1 runner, sample 1 | `gutenberg` `warm-worktree` | 5 | 9.241 ± 0.975 | 8.254 ± 1.355 |
| macOS APFS, M1 runner, sample 2 | `gutenberg` `warm-worktree` | 5 | 6.363 ± 0.822 | 7.122 ± 0.579 |
| macOS APFS, M1 runner, sample 1 | `vscode` `warm-worktree` | 5 | 2.220 ± 0.713 | 2.516 ± 0.956 |
| macOS APFS, M1 runner, sample 2 | `vscode` `warm-worktree` | 5 | 2.141 ± 0.480 | 2.270 ± 0.682 |

The local runs used `scripts/bench.sh --registry mirror --interleave --tool npm-reflink`. The APFS rows come from the `Benchmark` workflow, runs [50475302622](https://github.com/akshat-OwO/npm-reflink/actions/runs/50475302622) and [50475305071](https://github.com/akshat-OwO/npm-reflink/actions/runs/50475305071). Its verdict for the change against `main` and against v0.5.0 was 0 slower, 0 faster and 2 same in each project.

### Why the premise no longer holds

The debug probes of those APFS runs put `main`'s `cacache` phase at 32–59 ms on `gutenberg` and 7–8 ms on `vscode`. They put the time outside every timed phase at 24–66 ms, with one probe per row. Earlier changes removed most of what #174 was triaged on, and the second lookup is only part of what is left.

### Why the coupling isn't worth it

Reusing entries makes materialization depend on state that the second lookup used to refresh. Review of #215 found one case: a freshly bridged entry has no `last_used`, so reusing it made `Store::touch` rewrite the directory's mtime on the install that bridged it, skipping the ten-minute throttle. Later warm hits read the mtime again, and #215 fixed the bridged case before it closed. Writable migrations between rounds and concurrent GC on stores without lock support are the next places such a difference would hide. A saving no benchmark can see doesn't pay for that.

### Limits of this evidence

- Two APFS sample jobs per project on shared 3-core runners, whose spread (0.5–2 s) is far larger than the expected saving.
- `warm-worktree` only on APFS. `warm-nolock` and the cold rows were not run there.
- The loop was never timed on its own on APFS, so its exact cost there is unknown. It is bounded by the 24–66 ms of untimed time.

A future proposal should start from a probe that times the second lookup loop on its own on APFS and shows it taking a share of a warm install that a benchmark can separate from noise.

## Prior requests

- [#174](https://github.com/akshat-OwO/npm-reflink/issues/174): "Reuse resolved Package Store entries across Fast-Path phases"
