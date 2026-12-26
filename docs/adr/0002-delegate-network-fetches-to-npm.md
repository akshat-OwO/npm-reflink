# Delegate registry network fetches to npm

_Amended by [ADR 0018](0018-download-plain-registry-tarballs-in-rust.md): the binary downloads tarballs whose request it can make exactly as npm would._

`npm-reflink` does not implement an HTTP registry client in Rust; on a Package Store miss, it first checks npm's local `_cacache` via the Cacache Bridge and delegates true network misses to `npm` / `pacote`, ingesting the unpacked package afterward. Reimplementing npm's registry transport would require maintaining `.npmrc` auth scoping, corporate proxies, custom CAs, mTLS, git/remote URL policies, and `min-release-age` parity, while delivering little value for the primary worktree and repeat-install workflow where tarballs are already local.
