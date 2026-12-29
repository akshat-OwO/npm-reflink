# Delegate registry network fetches to npm

[ADR 0018](0018-download-plain-registry-tarballs-in-rust.md) later allowed direct tarball downloads when the binary can reproduce npm's request.

Originally, a store miss meant checking `_cacache` through the Cacache Bridge, then asking pacote to fetch any missing package. npm-reflink saved the unpacked result.

Repeat installs usually have local tarballs. Building a second registry client would have duplicated npm's rules for scoped credentials, proxies, custom CAs, mutual TLS, Git and remote URLs, and `min-release-age`.
