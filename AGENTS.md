# npm-reflink

npm-reflink is an npm accelerator for production use, on developer machines and in CI. A hook loaded through `NODE_OPTIONS` makes `npm ci` and `npm install` build `node_modules` from a machine-wide Package Store with copy-on-write clones or hardlinks, instead of unpacking every package again. Users keep npm, their lockfile and their commands.

## Product invariants

These outrank speed and convenience. A change that breaks one is wrong, however fast it is.

- **Parity with npm:** an install with npm-reflink ends in the same state as plain npm: the same `node_modules` tree and file contents, `.bin` links, `package-lock.json`, Hidden Lockfile, scripts run, output, exit code and errors. The only exceptions are the differences the user docs state, such as the read-only modes of hardlinked files and the install summary on a terminal. When npm-reflink can't guarantee parity, it falls back to npm before it changes `node_modules`.
- **No slowdowns:** no change may make an install slower than plain npm, or slower than the previous npm-reflink release, in any scenario: cold or warm, with or without a lockfile, on every supported filesystem, including installs that fall back to npm. This covers checks added for Git dependencies or missing integrities too. Measure against the last release with `scripts/bench-ab.sh` (see `docs/agents/performance.md`).
- **Warm means Fast-Path:** with a warm Package Store or npm cache, every install takes the Fast-Path Install. When a case falls back, make its check cheap or support the case; adding a cap or a new fallback is the user's call.
- **A miss beats a wrong hit:** Git Memo and Build Cache keys keep every input a script can observe. Trading correctness for hit rate is the user's call.

## Rust engineering standards

Apply these invariants to every Rust change; read `docs/agents/rust.md` when adding crates, writing filesystem/FFI code, configuring Cargo/Clippy, or optimizing hot paths.

- **No panics in production code:** Propagate typed errors (`thiserror` in library crates, `miette`/`anyhow` at CLI boundaries). `unwrap()` and `expect()` are denied outside `#[cfg(test)]` via workspace Clippy lints.
- **Deterministic hashing & ordering:** Use explicit cryptographic/deterministic hashes (SHA-512 for npm SRI, BLAKE3/SHAKE256 for store/tree keys) and `BTreeMap`/`BTreeSet` wherever order affects disk layout or output; never use `DefaultHasher` for persisted keys.
- **Atomic store writes & isolated `unsafe`:** Extract/write into a sibling temp path and atomically `rename` into the global store. Confine OS syscalls (`clonefile`, `FICLONE`, `FSCTL_DUPLICATE_EXTENTS`) to a `sys/` platform module with a `// SAFETY:` comment on every `unsafe` block.
- **Size and comments:** Production files have at most 500 lines and test files at most 800. Nothing under `crates/` has comments except a `// SAFETY:` block on each `unsafe` ([ADR 0010](docs/adr/0010-no-comments-in-crates.md)). Put explanations in names, types, `docs/`, ADRs and commit messages: `docs/how-it-works.md` maps the modules ("Where the code lives"), and `docs/adr/` records the decisions. `cargo repo-lint` enforces both; `docs/agents/rust.md` lists its rules.
- **Verification gate:** Before finishing any Rust change, run `cargo +nightly-2026-11-20 fmt --check` (the import rules in `.rustfmt.toml` are nightly-only), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo repo-lint`, and `cargo test --workspace`.

## Working here

Before proposing or benchmarking an optimization, check [.out-of-scope/](.out-of-scope/) and skip approaches already ruled out there.

- Read [the testing guide](docs/agents/testing.md) before adding, changing or removing any test, running real npm tests, or calling a failure pre-existing. Identify the regression a test catches, control races and justify extra npm runs.
- Read `docs/agents/performance.md` before benchmarking or claiming a speedup.
- Read `docs/agents/pull-requests.md` before filing an issue, opening, babysitting or merging a PR.
- **zsh traps:** when the shell is zsh (the macOS default), quote globs (`--include='*.rs'`), since an unmatched one aborts the command. Write `${var}` before a colon, since `$var:r` is a modifier. Use an array or `bash -c` when a variable must split into words.
- **Clean up large artifacts:** before handing back, delete what you built or downloaded: `target/` (`cargo clean`, 1 to 3 GB per worktree, unless another task in the worktree still needs it), `install-npm.sh` prefixes, bench work directories (`scripts/bench.sh --clean`), the Lima VM (`scripts/sandbox.sh down`). Report the space freed.

## Agent skills

### Issue tracker

GitHub Issues on `akshat-OwO/npm-reflink` via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context (`GLOSSARY.md` + `docs/adr/` at the repo root). See `docs/agents/domain.md`.
