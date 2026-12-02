# Restructuring Cold Ingestion

On a cold install (empty Package Store and empty npm cache), the Extract Hook misses, npm extracts each package itself, and the worker then ingests the package by unpacking the tarball npm just wrote to `_cacache`. npm waits for that ingest before it moves on. This project keeps that design. It does not move Store Ingestion to a background step, and it does not clone npm's extracted folder in place of the cached tarball.

## Why this is out of scope

Measurements show nothing to win. A prototype tried three alternatives against the current code: cloning the extracted folder (npm still waits), unpacking the tarball without npm waiting, and cloning without npm waiting. Each round ran one cold `npm ci` of `microsoft/TypeScript` per version, in random order, with 8 rounds per filesystem:

| Filesystem | Current | Clone, npm waits | Unpack, no wait | Clone, no wait |
| --- | ---: | ---: | ---: | ---: |
| macOS APFS | 3.893 s | +1.1% | −0.3% | −0.9% |
| Linux Btrfs | 4.391 s | −4.7% | +0.3% | −0.7% |
| Linux XFS `reflink=1` | 4.460 s | −5.1% | +4.3% | +4.6% |
| Linux ext4 | 4.451 s | −5.2% | −3.1% | −3.7% |

The fastest and slowest runs of every version overlap, so none of these differences is real. The whole hook costs at most about 0.2–0.3 s over unhooked `npm ci` on a cold install, and the network sets the total. Single runs of 7–12 s show up with and without the hook. A one-run `cold` result, such as the 12.1 s ext4 figure in `benchmarks/benchmark_2026-11-29_1554.md`, is not evidence of ingestion cost.

Cloning the extracted folder is also worse for correctness. When ingestion runs, some extracted folders already hold a nested `node_modules` from concurrent dependency extraction, so the clone has to skip them. On TypeScript, 13 of 310 packages never reached the store. The next warm-worktree install then bridged them itself and ran slower (0.190 s against 0.130 s on APFS). The tarball in `_cacache` has no such race, and it gives the same Store Entry a Fast-Path Install would.

Not waiting for ingestion adds work at npm's exit (the worker has to finish or abandon in-flight entries) and, for packages with install scripts, a race between the snapshot and the scripts. That cost buys no measurable speedup.

A future proposal should start from an interleaved, multi-run cold benchmark that shows the current ingest on the critical path.

## Prior requests

- #57: "Avoid blocking extraction and double unpacking during Cold Ingestion"
