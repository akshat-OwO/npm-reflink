## Rust engineering standards

Apply these invariants to every Rust change; read `docs/agents/rust.md` when adding crates, writing filesystem/FFI code, configuring Cargo/Clippy, or optimizing hot paths.

- **No panics in production code:** Propagate typed errors (`thiserror` in library crates, `miette`/`anyhow` at CLI boundaries). `unwrap()` and `expect()` are denied outside `#[cfg(test)]` via workspace Clippy lints.
- **Deterministic hashing & ordering:** Use explicit cryptographic/deterministic hashes (SHA-512 for npm SRI, BLAKE3/SHAKE256 for store/tree keys) and `BTreeMap`/`BTreeSet` wherever order affects disk layout or output; never use `DefaultHasher` for persisted keys.
- **Atomic store writes & isolated `unsafe`:** Extract/write into a sibling temp path and atomically `rename` into the global store. Confine OS syscalls (`clonefile`, `FICLONE`, `FSCTL_DUPLICATE_EXTENTS`) to a dedicated platform module with a `// SAFETY:` comment on every `unsafe` block.
- **Verification gate:** Before finishing any Rust change, run `cargo +nightly-2026-11-20 fmt --check` (the import rules in `.rustfmt.toml` are nightly-only), `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.

## Agent skills

### Issue tracker

GitHub Issues on `akshat-OwO/npm-reflink` via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context (`GLOSSARY.md` + `docs/adr/` at the repo root). See `docs/agents/domain.md`.
