# npm-reflink verification map

This directory is the maintained source for verifying what a user of npm-reflink sees: npm installs that finish faster and share disk through the Package Store, with the same `node_modules` vanilla npm would write. Read this index, then use the matching feature file as the recipe.

## Baseline preconditions

- `V=.agents/skills/verify-npm-reflink/scripts/verify.sh`, run from the repo root.
- A run directory from `$V launch` (kept as `$RUN`), on the filesystem under test.
- `$V doctor "$RUN"` reports every line `ok`.
- Fixture projects come from `scripts/e2e/fixtures/` through `$V fixture "$RUN" <fixture> <name>`; each copy is used by one journey.
- Network access to `registry.npmjs.org` (fixtures pin real packages).
- Use only a run directory and Lima instance this run created.

## Driving conventions

- Every npm or `npm-reflink` command goes through `$V drive "$RUN" <label> [--vanilla] [--cwd <dir>] -- <command>`. `--vanilla` is plain npm; without it the hook is loaded with `NPM_REFLINK_DEBUG=1`.
- Labels are unique per run and name the feature, as in `fp-wt1` or `gc-dry`.
- A hooked result is proven against a vanilla result of the same command on a fresh copy of the same fixture with the same npm cache.
- Commands are literal; keep the flags.

## Proof and skip reporting

- Proof of an install is `fast_path=` in the drive line, the hook debug line in `<label>.stderr`, and `$V compare` against the vanilla tree with `differences=0`.
- Proof of disk sharing is `du_kb` beside `df_delta_kb` for the hooked install.
- Proof of a CLI command is its stdout and exit status plus a second read-only view of the side effect (a file, a store count, a new shell).
- Record the feature ID with each artifact label.
- Report a journey that cannot run with the attempted command and the unmet precondition, for example a binary without `enable`. A skipped journey stays unverified; another journey does not stand in for it.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior, then exactly four H2 sections in this order: `Sub-features`, `How to get to it (user POV)`, `Driving it with verify.sh` (starting with `Preconditions:`, then labeled bullets pairing each action with an exact command and observable result), and `Gotchas`.

## Features

- [Fast-Path `npm ci` on a fresh worktree](./fast-path-ci.md) covers Materialization from the store into new git worktrees and disk sharing.
- [No-op `npm install`](./noop-install.md) covers the up-to-date tree check.
- [Lifecycle scripts](./lifecycle-scripts.md) covers root and dependency install scripts, their order, and Script Policy.
- [Extract Hook](./extract-hook.md) covers `npm install <pkg>` through full Arborist, store hits, and Ingestion.
- [`enable` / `disable`](./enable-disable.md) covers shell profile edits and the hook loading in a new shell.
- [`gc`](./gc.md) covers dry runs and deleting unused Store Entries.
