# Single Rust binary with persistent stdio worker instead of N-API

`hook.cjs` communicates with Rust via a single standalone `npm-reflink` binary—invoked once via `spawnSync` for a Fast-Path Install, and kept alive as a single persistent stdio NDJSON worker process for the duration of an Extract Hook run—rather than compiling and shipping a native N-API (`.node`) addon.

## Considered Options

- **Native N-API addon (`napi-rs` `.node`)**: Lower per-call overhead (~0.05 ms vs ~0.1–0.3 ms over stdio), but requires building and distributing ABI/libc-specific native addons alongside the CLI and couples native panics directly to npm's Node.js process.
- **Single Rust binary + persistent stdio worker (chosen)**: One binary to build, test, and distribute (Cargo / Homebrew / npm), immune to Node/libc `.node` loader mismatches across `nvm`/`vp` switches, and crash-isolated so a worker error degrades cleanly to vanilla `pacote.extract`.
