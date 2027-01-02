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
- **Size and comments:** Production files have at most 500 lines and test files at most 800. Nothing under `crates/` has comments except a `// SAFETY:` block on each `unsafe` ([ADR 0010](docs/adr/0010-no-comments-in-crates.md)). Put explanations in names, types, `docs/`, ADRs and commit messages: `docs/how-it-works.md` maps the modules ("Where the code lives"), and `docs/adr/` records the decisions. `cargo repo-lint` enforces rules `L1`–`L14` (including `L12 silent-error-drop` on critical filesystem writes, links, store ingest/repair, swap/rollback, locks, and Hidden Lockfile persistence); `docs/agents/rust.md` lists them.
- **Verification gate:** Before opening or updating a PR, run `scripts/verify-pr.sh` (`--quick` while iterating, default or `--full` before pushing). It runs `cargo +nightly-2026-11-20 fmt --check` (the import rules in `.rustfmt.toml` are nightly-only), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo repo-lint`, and workspace tests under an isolated symlinked `TMPDIR` with leak checks, a shared locked npm prefix cache (`--npm 10,11,latest`), Linux non-CoW `/dev/shm` `tmpfs` checks, `NPM_REFLINK_HARDLINKS=0`, and `--profile e2e` parity (`--parity` / `--full`).

## Working here

Before proposing or benchmarking an optimization, check [.out-of-scope/](.out-of-scope/) and skip approaches already ruled out there.

- Read [the testing guide](docs/agents/testing.md) before adding, changing or removing any test, running real npm tests, or calling a failure pre-existing. Identify the regression a test catches, control races and justify extra npm runs.
- **Differential parity triage:** use `node scripts/generated-parity/run.mjs --baseline-bin <path>` to classify failures against `main` (`new-regression`, `pre-existing`, `npm-flake`, `known`), `--shrink-kind <kind>` to lock shrinking to a diff kind, and `--assert-no-hardlinks` to check `NPM_REFLINK_HARDLINKS=0`.
- **Protocol, property & scale checks:** when changing locking, `node_modules` swap, store repair, parsers (`nopt`, `.npmrc`, tar paths, `umask`), or planning, update and run the `stateright` protocol models (`npm-reflink-fs` `swap::tests::model` and `swap::tests::script_rollback_model`, `npm-reflink-core` `maintenance::repair_model_tests`), `proptest` suites, and the 5k-package scale test (`crates/npm-reflink-core/tests/eligibility/scale.rs`), and keep `L12 silent-error-drop` clean.
- Read `docs/agents/performance.md` before benchmarking or claiming a speedup.
- **PR micro-benchmarks & work counters:** use `scripts/bench-pr.mjs` (or `.github/workflows/pr-bench.yml`) for offline interleaved `head` vs `base` micro-timings with an A/A control instead of throwaway scripts.
- Set `NPM_REFLINK_COUNTERS=1` outside timed rounds to emit deterministic syscall, materialization, hook, and helper-spawn counts on stderr (see `docs/agents/performance.md`).
- Read `docs/agents/pull-requests.md` before filing an issue, opening, babysitting or merging a PR.
- **zsh traps:** when the shell is zsh (the macOS default), quote globs (`--include='*.rs'`), since an unmatched one aborts the command. Write `${var}` before a colon, since `$var:r` is a modifier. Use an array or `bash -c` when a variable must split into words.
- **Clean up large artifacts:** before handing back, check `du -sh target` and delete what you built or downloaded: `target/` (`cargo clean`, unless another task in the worktree still needs it), read-only hardlink trees and worktree scratch dirs (`scripts/clean-scratch.sh <path>...`), one-off `install-npm.sh` prefixes, bench work directories (`scripts/bench.sh --clean`), and the Lima VM (`scripts/sandbox.sh down`). Reserve `scripts/verify-pr.sh --clean-prefixes` for when all worktrees using the shared npm prefix cache are idle. See `docs/agents/rust.md` for optional `sccache` and worktree disk-budget hygiene. Report the space freed.

## Agent skills

### Issue tracker

GitHub Issues on `akshat-OwO/npm-reflink` via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context (`GLOSSARY.md` + `docs/adr/` at the repo root). See `docs/agents/domain.md`.
