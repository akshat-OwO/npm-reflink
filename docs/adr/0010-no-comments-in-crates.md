# No comments in `crates/`

Source files under `crates/` have no comments. Rust files have no `//`, `/* */`, doc comments or `#[doc = ...]` attributes, and the hook's JavaScript has no `//` or `/* */`. Three exceptions remain. A `// SAFETY:` block directly before each `unsafe` keyword states the preconditions the compiler can't check, and every such block must precede an `unsafe`, so it can't carry other prose. A `#!` shebang on line 1 is syntax. Line 1 of `hook/loader.cjs`, `// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__`, is data: `npm-reflink` reads it to tell which hook version is installed. What a comment used to say goes into a name, a type, `docs/how-it-works.md`, `docs/worker-protocol.md`, an ADR or the commit message. `cargo repo-lint` enforces the ban in `cargo test --workspace` and in CI, with rules L3, L4 and L9.

About 10,700 comment lines had built up. Many restated the code. Some described code that had since changed. The only spec of the worker protocol was a `//!` block that missed the `isolate-tree` request. Invariants that span files, such as keeping `src/progress.rs` in step with `createInstallProgress`, sat in a comment in one file that nobody reads from the other. Nothing tests a comment, so a wrong one stays wrong. Agents write most of the code here and copy what they see, so a judgment rule drifts. A ban is a rule a tool can check.

## Considered options

- **Comment the why, not the what.** Rejected: no tool can check it, and review didn't hold it.
- **Doc comments on public items, with `missing_docs`.** Rejected: no crate here is a library for outside users. Its readers are the maintainers, who read `docs/`, the ADRs and `GLOSSARY.md`, which describe behaviour across crates.
- **Ban only comments that restate code.** Rejected: telling those apart takes a person, and the rule would decay as the first one did.

## Consequences

- clap derive reads doc comments as `--help` text, so help is written with `#[command(about = ...)]`, `#[arg(help = ...)]` and `#[value(help = ...)]` attributes, and a change to it shows in the diff as text a user reads.
- Generators that write into `crates/`, such as `scripts/gen-nopt-tables.cjs`, emit no comments.
- Text inside string, template and regex literals is data. npm's source in the ADR 0008 patches and Node scripts embedded in Rust tests keep their `//` lines.
- Tests can't anchor on comments, and no test may read source text ([testing guide](../agents/testing.md#keep-the-suite-lean)).
- Files outside `crates/`, such as `scripts/`, `docs/` and the CI workflows, are unaffected.
