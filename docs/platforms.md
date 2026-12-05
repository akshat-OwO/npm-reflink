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
- The Fast-Path Install accepts registry packages with a SHA-512 integrity, and Git dependencies pinned to a commit, which it prepares through npm's own pacote when the Package Store has no prepared build of them yet. A lockfile with file or remote tarball dependencies falls back to npm, and the Extract Hook still serves the registry packages.
- On Linux and on filesystems without copy-on-write clones, hardlinked regular packages keep the Store Entry's read-only modes instead of the `0644` and `0755` that npm writes. Packages with install scripts and installs that run root or workspace lifecycle scripts stay writable with private inodes (via `FICLONE` on Btrfs/XFS or a copy on ext4). Set `NPM_REFLINK_HARDLINKS=0` to always materialize private writable inodes.
- Don't expect a cold install, with empty caches, to be faster. npm still fetches every tarball, and npm-reflink also writes each package into the store. The [latest benchmark](../benchmarks/benchmark_2026-12-03_0833.md) ran each cold case once, so a consistent speedup remains unestablished; in those single observations, `npm ci + npm-reflink` measured slightly faster than `npm ci` on `microsoft/TypeScript` across all four filesystems and 47.3 s against 47.0 s on `microsoft/vscode`.
