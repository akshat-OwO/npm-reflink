# No-op `npm install`

A developer runs `npm install` in a project whose `node_modules` already matches the lockfile. With the hook loaded, npm-reflink sees the tree is up to date and finishes before npm's Arborist loads, without changing a file.

## Sub-features

- `noop-detect` reports the tree as up to date (`fast-path status=noop`).
- `noop-unchanged` leaves `node_modules`, `package.json`, and `package-lock.json` byte-identical.
- `noop-speed` finishes faster than vanilla `npm install` on the same tree.

## How to get to it (user POV)

- `npm install` (or `npm i`) in an installed project with the hook loaded.
- A tool that runs `npm install` before every build or test.

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- An installed project, for example `wt2` from [Fast-Path `npm ci`](./fast-path-ci.md), or a fresh copy installed with `$V drive "$RUN" noop-setup --cwd "$P" -- npm ci --no-audit --no-fund` after a vanilla install filled the npm cache.

- **Snapshot before.** Run `$V tree "$RUN" "$P" noop-before`. The manifest path prints.
- **Vanilla timing.** Install with plain npm on a second installed copy of the same fixture. Run `$V drive "$RUN" noop-vanilla --vanilla --cwd "$Q" -- npm install --no-audit --no-fund`. `exit=0`; note `ms`.
- **Hooked no-op.** Run `$V drive "$RUN" noop-hook --cwd "$P" -- npm install --no-audit --no-fund`. The drive line shows `fast_path=noop` with `ms` below `noop-vanilla`; `noop-hook.stderr` has `hook dispatch … status=noop`.
- **Nothing changed.** Run `$V tree "$RUN" "$P" noop-after` and `$V compare "$RUN" noop-before noop-after`. The summary has `differences=0`.
- **Proof.** Keep `noop-before.tree`, `noop-after.compare.txt`, and both drives' metrics.

## Gotchas

- A project with root install scripts is not a no-op for npm, which still runs `preinstall`/`install`/`postinstall`/`prepare`; use a fixture without root scripts (`hoisted`, `workspaces`) for the timing claim.
- With `install-strategy=linked` (fixture `linked`) Fast-Path falls back to npm, so `fast_path=fallback` is expected there.
- `npm install` with any package argument is not this feature; see [Extract Hook](./extract-hook.md).
