# `gc`

A user reclaims disk with `npm-reflink gc`, which deletes Store Entries not used for a given age (`--older-than`, default `30d`) and lists them first with `--dry-run`. Installs keep working afterwards, re-ingesting what they need.

## Sub-features

- `gc-dry` lists the entries that would go and deletes nothing.
- `gc-keep` keeps entries used more recently than `--older-than`.
- `gc-delete` deletes unused entries and reports the bytes reclaimed.
- `gc-recover` lets the next hooked install refill the store and produce the same tree.

## How to get to it (user POV)

- `npm-reflink gc`, `npm-reflink gc --older-than 12h`, `npm-reflink gc --dry-run`.

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- `$V drive "$RUN" gc-help --vanilla -- npm-reflink gc --help` exits `0`. If it does not, the binary predates the management commands (PR #26): report the journey as unreachable.
- A filled store: a vanilla and a hooked `npm ci` of the `hoisted` fixture (for example from [Fast-Path `npm ci`](./fast-path-ci.md)).

- **Count entries.** Run `$V drive "$RUN" gc-count-before --vanilla -- sh -c 'find "$NPM_REFLINK_DIR/v2/packages" -mindepth 2 -maxdepth 2 -type d | wc -l'`. stdout is the entry count, `7` after one hoisted install.
- **Recent entries survive.** Run `$V drive "$RUN" gc-keep --vanilla -- npm-reflink gc --older-than 30d`. stdout reads `Removed 0 entries unused for 30d … kept 7.`
- **Dry run.** Run `$V drive "$RUN" gc-dry --vanilla -- npm-reflink gc --dry-run --older-than 0s`. stdout lists each package (`<name>@<version> (last used …)`) and `Would remove 7 entries`; a repeated count drive returns the same number.
- **Delete.** Run `$V drive "$RUN" gc-delete --vanilla -- npm-reflink gc --older-than 0s`. stdout reads `Removed 7 entries … kept 0.`; `$V drive "$RUN" gc-count-after --vanilla -- sh -c '…same find…'` prints `0`.
- **Recover.** Run `P="$($V fixture "$RUN" hoisted gc-app)"`, `$V drive "$RUN" gc-recover --cwd "$P" -- npm ci --no-audit --no-fund`, `$V tree "$RUN" "$P/node_modules" gc-recover`, and compare with a vanilla `node_modules` manifest of the same fixture. `fast_path=done` (refilled from `_cacache`) and `differences=0`.
- **Proof.** Keep `gc-*` stdout files and both counts.

## Gotchas

- Worktrees materialized by hardlink (ext4) keep their files after `gc`; only the store's links go. Reflink and clonefile copies are independent of the store either way.
- `gc` exits non-zero with `in use by an install` when a hooked install holds the Store Lock; wait for the install to finish rather than retrying in a loop.
- `--older-than` needs a unit (`0s`, `12h`, `30d`); a bare number is rejected.
