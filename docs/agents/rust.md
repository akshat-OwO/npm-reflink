# Rust Engineering Standards

Adapted from production Rust CLI architecture patterns (including `vercel/turborepo`) for `npm-reflink`.

## Workspace & Crate Structure

- **Single source of truth for versions and lints:** Declare shared crates in `[workspace.dependencies]` and shared lints in `[workspace.lints]` in the root `Cargo.toml`; inherit both (`workspace = true`) in member crates.
- **Keep core logic in library crates:** Separate lockfile parsing, store management, and filesystem materialization into pure library crates that unit-test without spawning the CLI or `node`. Keep binary / N-API entrypoints thin.
- **Pure-Rust TLS:** Default to `rustls` (never `native-tls` / OpenSSL) for any HTTP client so cross-compilation and static builds stay portable.
- **Release profile:** Use `lto = "thin"`, `codegen-units = 1`, and `strip = true` for fast execution with small binary size.

## Lint & Formatting Baseline

Enforce in root `Cargo.toml` (`[workspace.lints]`), `clippy.toml`, and `.rustfmt.toml`:

- **Clippy lints (`Cargo.toml`):**
  - `clippy::unwrap_used = "deny"`
  - `clippy::expect_used = "deny"`
  - `rust::unexpected_cfgs = "warn"`
- **`clippy.toml`:**
  - `allow-unwrap-in-tests = true` and `allow-expect-in-tests = true` so tests stay concise while production code stays panic-free.
  - `disallowed-types = ["std::collections::hash_map::DefaultHasher"]` to prevent non-deterministic cache/store keys.
- **Formatting (`.rustfmt.toml`):** `max_width = 100`, `imports_granularity = "Crate"`, `group_imports = "StdExternalCrate"`. The two import options are nightly-only, so format with the nightly pinned in `.github/workflows/ci.yml` (`RUSTFMT_TOOLCHAIN`): `cargo +nightly-2026-11-20 fmt`. Stable `cargo fmt` silently skips them.
- **Cargo alias (`.cargo/config.toml`):** Define `lint = "clippy --workspace --all-targets -- -D warnings"` and keep all warnings fixed rather than suppressed; any `#[allow(...)]` requires a `reason = "..."` explaining the invariant.

## Error Handling

- **Library crates:** Define structured error enums with `thiserror` that preserve source errors and include the offending path, package name, or integrity hash.
- **CLI / hook boundary:** Render actionable diagnostics with `miette` (or `anyhow`), and ensure `NODE_OPTIONS` hook failures **degrade safely to vanilla `npm`** rather than breaking a developer's install.

## Filesystem, Concurrency & Safety

- **Atomic store publication:** Always unpack or assemble into a sibling temporary directory (`.tmp-<hash>-<pid>`) on the same filesystem, then rename into the final content-addressed path. Handle `AlreadyExists` races gracefully when parallel worktrees populate the same package concurrently.
- **Keep managed directories writable through `rename(2)`:** macOS <= 15 (Sequoia and earlier) and classic BSD kernels check `VWRITE` on a moved directory during `rename(2)` even when source and destination share the same parent directory, failing with `EACCES` on `0o555` directories (while Linux and macOS 27 relax the check). Always keep `npm-reflink`-managed directories owner-writable (`0o700`/`0o755`) across any `rename(2)` — seal read-only Store Entries to `0o555` only *after* publication, and restore owner write permission (`0o700`) before `gc` retirement renames (restoring the published root mode, `0o555` or `0o755`, if put back). Route all managed directory renames through `npm_reflink_core::fs_ops::rename_managed` (or call `assert_dir_writable_for_rename` before platform-specific rename syscalls) so Unix debug builds catch violations immediately. Do not assert on pre-existing user-owned directories (e.g. a user's `node_modules`).
- **Platform abstraction for CoW / linking:** Route all materialization through a small cross-platform backend trait:
  - macOS APFS: directory `clonefile(src, dst, 0)` (depth-ordered so parent packages clone before nested `node_modules`). APFS stores publish writable Store Entries in `v2/writable-entries` (npm's modes under umask `0o022`, ADR 0004) so clones through `Materializer::materialize_entry` under that umask skip the `chmod` walk; `v2/entries` stays read-only, raw-path `Materializer::materialize` always walks, writable entries are never hardlinked into `node_modules`, and Ingestion keeps every safety check Materialization relies on (symlink containment, special-file rejection).
  - Linux Btrfs/XFS: per-file `FICLONE`
  - Windows ReFS / Dev Drive: `FSCTL_DUPLICATE_EXTENTS`
  - Fallback (ext4 / NTFS): per-file hardlink for read-only packages, real copy for packages with `hasInstallScript: true` so install scripts never mutate shared store files
- **Minimal `unsafe`:** Keep `unsafe` strictly inside FFI wrappers for OS syscalls; every `unsafe` block must document its safety preconditions with `// SAFETY:`.
- **Path hygiene:** Validate tar entry paths against traversal (`..`, absolute paths, prefixes) before extraction. Never follow symlinks outside the destination directory.

## Performance & Testing

- **Pre-allocate on hot paths:** Use `with_capacity` for lockfile package maps, path collections, and buffers; avoid redundant clones inside `rayon` parallel iterators.
- **Measure before optimizing:** Verify optimizations against real lockfiles (`microsoft/TypeScript`, `WordPress/gutenberg`) and track parse, plan, materialize, bin-link, and hidden-lockfile timings separately.
- **Focused verification:** Run targeted tests (`cargo test -p <crate>`) while iterating; run the full gate (`cargo +nightly-2026-11-20 fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`) before completion.
