# Further tarball deduplication on cold lockfile installs

Skip proposals to reach 2× npm by deduplicating Fast-Path Prefetch downloads again. With an empty npm cache and Package Store, the Fast-Path already fetches each distinct SHA-512 tarball once for the selected platform. Several install paths can share that download. A matching optional platform binary still belongs in the tree when npm installs it.

## Why this is out of scope

[Issue #155](https://github.com/akshat-OwO/npm-reflink/issues/155) audited the [VS Code Linux x64 glibc timeline](https://github.com/akshat-OwO/npm-reflink/actions/runs/48813552389). Plain npm made 1,369 requests. The Fast-Path installed all 1,369 packages with 1,175 requests, avoiding 194 duplicate downloads and saving 6,085,825 bytes. The remaining responses matched the unique platform-selected tarballs. Three required binaries alone accounted for 376 MB.

At 200 Mbit/s, the remaining 581,472,674 bytes take at least 23.26 s to transfer. Half of npm’s mean wall time was 12.92 s. Even eliminating all startup, extraction and publication time cannot close that gap.

A separate check on Apple Silicon at `9660a3b` found the same 194 duplicate downloads already eliminated. Across three alternating cold rounds on APFS, npm took 23.36 ± 0.02 s and npm-reflink took 22.17 ± 0.01 s. The 545,734,938 required bytes take at least 21.83 s. This check used the lockfile’s root dependencies to reconstruct the manifest and disabled scripts.

Keep reporting time above the transfer floor alongside the comparison with npm. Restoring a cache makes the install warm. Omitting dependencies changes the tree. A different registry or delta service changes how packages reach the machine. None of those measures a cold install under the same conditions.
