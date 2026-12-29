# Single Rust binary with persistent stdio worker instead of N-API

Ship one Rust binary through Cargo, Homebrew and npm. The original Fast-Path used one `spawnSync` call. The Extract Hook starts one worker per install and exchanges [newline-delimited JSON](../worker-protocol.md) over standard streams.

A worker failure lets npm return to `pacote.extract`. Switching Node versions with `nvm` or `vp` doesn't change how the binary loads.

## Considered options

An N-API addon would reduce each call from about 0.1–0.3 ms to 0.05 ms. It also requires separate `.node` builds for ABI and libc variants. A native crash could take down npm itself.
