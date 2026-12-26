# Rust Engineering Standards

Adapted from production Rust CLI architecture patterns (including `vercel/turborepo`) for `npm-reflink`.

## Workspace & Crate Structure

- **Single source of truth for versions and lints:** Declare shared crates in `[workspace.dependencies]` and shared lints in `[workspace.lints]` in the root `Cargo.toml`; inherit both (`workspace = true`) in member crates.
- **Keep core logic in library crates:** Separate lockfile parsing, store management, and filesystem materialization into pure library crates that unit-test without spawning the CLI or `node`. Keep binary / N-API entrypoints thin.
- **Pure-Rust TLS:** Default to `rustls` (never `native-tls` / OpenSSL) for any HTTP client so cross-compilation and static builds stay portable.
- **Release profile:** Use `lto = "thin"`, `codegen-units = 1`, and `strip = true` for fast execution with small binary size.
- **E2E build profile (`[profile.e2e]`):** Inherits `release` with `lto = false`, `codegen-units = 16`, `debug = 0`, and `strip = false` (`target/e2e/npm-reflink`). Use `--profile e2e` for fast local functional and parity checks without paying thin-LTO link time or bloating per-worktree `target/`; keep `--release` for benchmarks and release-parity timing evidence.

## Lint & Formatting Baseline

Enforce in root `Cargo.toml` (`[workspace.lints]`), `clippy.toml`, and `.rustfmt.toml`:

- **Clippy lints (`Cargo.toml`):**
  - `clippy::unwrap_used = "deny"`
  - `clippy::expect_used = "deny"`
  - `clippy::self_named_module_files = "deny"`
  - `rust::unexpected_cfgs = "warn"`
- **`clippy.toml`:**
  - `allow-unwrap-in-tests = true` and `allow-expect-in-tests = true` so tests stay concise while production code stays panic-free.
  - `disallowed-types = ["std::collections::hash_map::DefaultHasher"]` to prevent non-deterministic cache/store keys.
  - `disallowed-methods` rejects `tempfile::tempdir()` and `tempfile::TempDir::new()`: tests use `npm_reflink_testing::TempDir` ([why](testing.md#leave-nothing-behind)).
- **Formatting (`.rustfmt.toml`):** `max_width = 100`, `imports_granularity = "Crate"`, `group_imports = "StdExternalCrate"`. The two import options are nightly-only, so format with the nightly pinned in `.github/workflows/ci.yml` (`RUSTFMT_TOOLCHAIN`): `cargo +nightly-2026-11-20 fmt`. Stable `cargo fmt` silently skips them.
- **Cargo aliases (`.cargo/config.toml`):** `lint = "clippy --workspace --all-targets -- -D warnings"` and `repo-lint = "run --quiet --locked -p npm-reflink-lint --"`. Keep all warnings fixed rather than suppressed; any `#[allow(...)]` requires a `reason = "..."` explaining the invariant.

## Module layout and the repo linter

`cargo repo-lint` (the `npm-reflink-lint` crate) checks every `.rs`, `.cjs` and `.js` file under `crates/`. It runs in `cargo test --workspace` and in the `repo-lint` CI job.

A test file is one of `crates/*/tests/**/*.rs`, `src/**/tests.rs`, `src/**/tests/**/*.rs` or `src/**/*_tests.rs`. Every other file is production code, including `build.rs` and the hook fragments. Line counts include blank lines.

| Rule | Checks |
| --- | --- |
| L1 `max-lines` | At most 500 lines in a production file, 800 in a test file. |
| L2 `js-line-width` | At most 100 characters per JavaScript line. rustfmt covers Rust. |
| L3 `no-comments` | No comments, doc comments included. Allowed: a `// SAFETY:` block (L4), a `#!` shebang on line 1, and the version header on line 1 of `hook/loader.cjs`. |
| L4 `safety-comment` | Each `unsafe` keyword has a `// SAFETY:` block directly before it, and each such block precedes an `unsafe`. |
| L5 `test-file-legitimacy` | A test file under `src/` is reachable only through a `#[cfg(test)] mod` declaration. |
| L6 `unsafe-location` | `unsafe` appears only in a file under a `sys/` directory or named `sys.rs`. |
| L7 `no-inline-test-module` | No `#[cfg(test)] mod name { ... }` in a production file. |
| L8 `no-path-attr` | No `#[path = ...]`, except `#[path = "../common/mod.rs"] mod common;` in `tests/<name>/main.rs`. |
| L9 `no-doc-attr` | No `#[doc = ...]` or `#![doc = ...]`. `#[doc(hidden)]` is allowed. |
| L10 `hook-manifest` | `hook/main.order` lists every fragment under `hook/main/` exactly once and nothing else. Fragments are kebab-case `.cjs` files. |
| L11 `hook-header` | `loader.cjs` keeps its line-1 header. `'__NPM_REFLINK_VERSION__'`, `'__NPM_REFLINK_BIN__'`, `'__NPM_REFLINK_BIN_SIZE__'`, `'__NPM_REFLINK_SUPPORTED_NPM_MAJORS__'` and `'__NPM_REFLINK_MINIMUM_NPM_VERSION__'` occur once each, in `prelude.cjs`. |
| L12 `silent-error-drop` | No `let _ = ..` without `?` discarding the result of critical filesystem write, link, store ingest/repair, swap/rollback, lock, or Hidden Lockfile persistence calls in production Rust files. |
| L13 `hook-literal` | No string or template literal in `hook/main/` spans lines, because `build.rs` drops the bundle's indentation. A `${...}` may. |
| L14 `hook-parts` | Code in the first part of the hook names a function, class or constant of the later part only as `laterPart().name`, and that name exists. The later part uses no top-level `let` of the first part, and no `exports`, `__dirname` or `__filename`. Each top-level declaration names one thing. See [ADR 0020](../adr/0020-compile-the-hook-in-two-parts.md). |

- **Module roots are `foo/mod.rs`.** Never put `foo.rs` beside a `foo/` directory. `clippy::self_named_module_files` denies it.
- **Tests sit beside the module, never inline.** Write `#[cfg(test)] mod tests;` in `foo/mod.rs` and put the tests in `foo/tests.rs`, or in `foo/tests/mod.rs` and its children past 800 lines. `use super::*` works unchanged. An integration test that outgrows one file becomes a directory target ([testing guide](testing.md#where-tests-live)).
- **`unsafe` only in `sys/`.** Other modules call the safe wrappers `sys/` exports.
- **clap help comes from attributes.** clap derive turns doc comments into `--help` text, so the comment ban would change the help. Write `#[command(about = "...")]` on commands, `#[arg(help = "...")]` on arguments and `#[value(help = "...")]` on `ValueEnum` variants. A one-paragraph doc comment rendered with no trailing period and no `long_about` or `long_help`, so write it the same way. Diff `--help` for every command, hidden ones included, before and after a change: help text is user-visible output.
- **No comments.** Put the reason in a name, a type, `docs/how-it-works.md`, an ADR or the commit message. A protocol or an on-disk format goes in `docs/`, as the worker protocol does in `docs/worker-protocol.md`. Text inside string literals is data: npm source in ADR 0008 patches and Node scripts embedded in tests keep their `//` lines.

### Split a file that outgrows its limit

1. Cut along `GLOSSARY.md` concepts, one module per concept a reader looks up, such as `store/ingest.rs` for Ingestion or `integrity_lookup/memo.rs` for the Integrity Memo. Never cut by item kind into `types.rs`, `helpers.rs` or `utils.rs`.
2. Turn `foo.rs` into `foo/mod.rs` and move items into child modules without editing their bodies. Only visibility and `use` lines change in a move.
3. Siblings share items through `pub(super)` or `pub(crate)`, never `pub`.
4. Keep every existing path. `foo/mod.rs` re-exports with `pub use` whatever other modules, crates and tests already import.
5. Split a function that passes about 450 lines by extracting named helpers with explicit parameters, or a context struct when the helpers share state. Don't add a trait or generic that has a single implementation.

### Fix a violation

The linter prints `path:line: [L3 no-comments] message`, sorted by path and line. It exits 0 when clean, 1 on violations and 2 on a usage or I/O error. Pass paths to lint part of the tree, as in `cargo repo-lint crates/npm-reflink-fs`.

`cargo repo-lint strip <path>...` removes banned comments and keeps SAFETY blocks, shebangs and the loader header. It refuses any file whose non-comment tokens would change. Never strip comments with `sed` or a regex: string literals in the hook and the tests contain `//` and `/*`. Before stripping, move anything a comment alone records, such as a protocol, a file format or a cross-file invariant, into `docs/`. Run `cargo +nightly-2026-11-20 fmt` after stripping Rust.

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
  - Fallback (ext4 / NTFS): per-file hardlink for read-only packages, real copy for packages whose install scripts run in this install, so scripts never mutate shared store files
- **Minimal `unsafe`:** Keep `unsafe` inside the FFI wrappers in `sys/` modules: `npm-reflink-fs/src/sys/` and `npm-reflink-core/src/store/sys/`. The crate root has `#![deny(unsafe_code)]`, and only `mod sys` carries `#[allow(unsafe_code, reason = "...")]`. A `// SAFETY:` block directly before each `unsafe` states its preconditions.
- **Path hygiene:** Validate tar entry paths against traversal (`..`, absolute paths, prefixes) before extraction. Never follow symlinks outside the destination directory.

## Performance & Testing

- **Pre-allocate on hot paths:** Use `with_capacity` for lockfile package maps, path collections, and buffers; avoid redundant clones inside `rayon` parallel iterators.
- **Measure before optimizing:** Verify optimizations against real lockfiles (`microsoft/TypeScript`, `WordPress/gutenberg`) and track parse, plan, materialize, bin-link, and hidden-lockfile timings separately.
- **Focused verification:** Run targeted tests (`cargo test -p <crate>`) while iterating; lint only the files you touched with `cargo repo-lint <path>`. Run `scripts/verify-pr.sh` before pushing (which runs the full gate: `cargo +nightly-2026-11-20 fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo repo-lint`, and workspace tests under a symlinked `TMPDIR`).

## Shared Build Cache (`sccache`) & Worktree Disk Budget

- **Optional `sccache` across concurrent worktrees:** Every git worktree has its own `target/` directory. On hosts with `sccache` installed, opt in via environment variables so concurrent agent worktrees share compiled crates without changing committed Cargo config (machines without `sccache` stay unaffected):

  ```bash
  export RUSTC_WRAPPER=sccache
  export SCCACHE_CACHE_SIZE="20G"   # adjust to available disk
  ```

  Do not hardcode `rustc-wrapper = "sccache"` in `.cargo/config.toml`. `scripts/verify-pr.sh` and `cargo` inherit `RUSTC_WRAPPER` automatically. Inspect hit rates with `sccache --show-stats`. Prefer `[profile.e2e]` (`lto = false`, `debug = 0`) over `--release` for functional verification: it skips LTO rebuilds, maximizes `sccache` reuse, and keeps per-worktree `target/` much smaller.
- **Worktree disk-budget hygiene:** Uncleaned `target/` directories (debug tests + release/e2e binaries + `target/node-compile-cache`) plus scratch stores easily grow to several GB per worktree and can pile up to 16–56 GB across concurrent agent worktrees. Before handback, check `du -sh target`, remove stale scratch trees with `scripts/clean-scratch.sh <path>...` (safe for read-only `0555`/`0444` hardlink trees), run `cargo clean` unless another task in the same worktree still needs `target/`, and report the space freed.
