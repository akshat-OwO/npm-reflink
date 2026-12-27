# No comments in `crates/`

Use names and types to explain code. Put design rationale in an ADR, the commit message or [architecture guide](../how-it-works.md). Keep wire formats in the [worker protocol](../worker-protocol.md).

`cargo repo-lint` rules L3, L4 and L9 reject Rust and JavaScript comments under `crates/`, including Rust doc comments and `#[doc = ...]`. Workspace tests and CI enforce three exceptions:

- Each `unsafe` requires a preceding `// SAFETY:` block explaining the unchecked preconditions. Every such block must precede `unsafe`.
- A first-line shebang is syntax.
- The loader's first line, `// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__`, identifies the installed hook.

The old code had about 10,700 comment lines. The worker's only specification missed `isolate-tree`. The progress display contract lived on one side of a two-file implementation. A mechanical rule prevents contributors and agents from copying stale explanations.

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
