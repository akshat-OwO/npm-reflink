# Platforms and limitations

## Supported platforms

| OS | Architectures | Notes |
| --- | --- | --- |
| macOS | arm64, x86_64 | |
| Linux | arm64, x86_64 | glibc 2.17 or later, or musl (static binary) |

CI tests npm 10, 11, and 12. The npm package needs Node.js 18 or later.

Windows doesn't work yet. Support is planned for v2.

## Limitations

- Projects with `install-strategy=linked`, in `.npmrc` or as a flag, never get the Fast-Path Install. npm builds the tree and the Extract Hook serves packages from the Package Store.
- The Fast-Path Install accepts registry packages with a SHA-512 integrity, and Git dependencies once the Package Store has npm's prepared build of them. A lockfile with file or remote tarball dependencies falls back to npm, and the Extract Hook still serves the registry packages.
- On Linux and on filesystems without copy-on-write clones, hardlinked regular packages keep the Store Entry's read-only modes instead of the `0644` and `0755` that npm writes. Packages with install scripts and installs that run root or workspace lifecycle scripts stay writable with private inodes (via `FICLONE` on Btrfs/XFS or a copy on ext4). Set `NPM_REFLINK_HARDLINKS=0` to always materialize private writable inodes.
- Don't expect a cold install, with empty caches, to be faster. npm still fetches every tarball, and npm-reflink also copies each package into the store. The [latest benchmark](../benchmarks/benchmark_2026-11-29_1554.md) ran each cold case once and found no consistent speedup over `npm ci`. npm-reflink was slightly faster on Btrfs and XFS, slightly slower on APFS, and 2.4 times slower on ext4.
