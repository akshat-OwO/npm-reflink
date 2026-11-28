# Fast-Path `npm ci` on a fresh worktree

A developer checks out a new git worktree of a project whose lockfile is in sync and runs `npm ci`. With the hook loaded, `node_modules` is materialized straight from the Package Store before npm's Arborist loads, matches what vanilla npm writes, and takes almost no new disk blocks.

## Sub-features

- `fp-cold-store` fills an empty Package Store from npm's `_cacache` (Cacache Bridge) on the first hooked `npm ci`.
- `fp-warm-store` materializes a second worktree from the filled store.
- `fp-parity` produces the same `node_modules` tree and `npm ls --all --json` as vanilla `npm ci`.
- `fp-disk` shares blocks with the store (clonefile, reflink, or hardlink).

## How to get to it (user POV)

- `git worktree add ../wt && cd ../wt && npm ci` in a shell where `NODE_OPTIONS` loads the hook.
- The same `npm ci` from a script, IDE, or CI step that inherits `NODE_OPTIONS`.

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- No project named `repo`, `wt1`, or `wt2` in `$RUN/projects`.

- **Create the repo.** Copy the hoisted fixture and commit it. Run `P="$($V fixture "$RUN" hoisted repo)"` and `git -C "$P" init -q && git -C "$P" add -A && git -C "$P" -c user.name=verify -c user.email=verify@localhost commit -qm fixture`. `git -C "$P" log --oneline` shows one commit.
- **Vanilla reference.** Install with plain npm, which also fills the isolated npm cache. Run `$V drive "$RUN" fp-vanilla --vanilla --cwd "$P" -- npm ci --no-audit --no-fund` and `$V tree "$RUN" "$P/node_modules" fp-vanilla`. The drive line shows `exit=0 fast_path=-`.
- **First worktree.** Add a worktree and install with the hook. Run `git -C "$P" worktree add -q --detach ../wt1`, then `$V drive "$RUN" fp-wt1 --cwd "$RUN/projects/wt1" -- npm ci --no-audit --no-fund`. The drive line shows `fast_path=done`; `fp-wt1.stderr` has `hook dispatch version=… status=done added=7`.
- **Second worktree.** Repeat on a new worktree with the store now warm. Run `git -C "$P" worktree add -q --detach ../wt2` and `$V drive "$RUN" fp-wt2 --cwd "$RUN/projects/wt2" -- npm ci --no-audit --no-fund`. `fast_path=done`, and `df_delta_kb` is a small fraction of `du_kb`.
- **Parity.** Compare each worktree's `node_modules` with the vanilla tree. Run `$V tree "$RUN" "$RUN/projects/wt2/node_modules" fp-wt2` and `$V compare "$RUN" fp-vanilla fp-wt2`. The summary line has `differences=0` (ext4 also reports `hardlink-readonly=<n>`).
- **Lockfile untouched.** Run `git -C "$RUN/projects/wt2" status --porcelain --untracked-files=no`. The output is empty (the fixture has no `.gitignore`, so `node_modules/` itself shows as untracked without the flag).
- **Proof.** Keep `fp-vanilla.*`, `fp-wt1.*`, `fp-wt2.*`, and `fp-wt2.compare.txt`. For `npm ls` parity on all fixtures, run `scripts/e2e/parity.sh` (see `SKILL.md`), which compares `npm ls --all --json` for every step.

## Gotchas

- The first hooked `npm ci` against an empty npm cache reports `fast_path=fallback`: Fast-Path reads tarballs from `_cacache` and leaves network fetches to npm. Run the vanilla reference first.
- Compare `node_modules`, not the worktree root: a worktree has a `.git` file where the main checkout has a `.git` directory.
- `df_delta_kb` is noisy on APFS because other processes write to the same volume; repeat the drive before reading a large delta as a regression.
- `fixture` copies refuse to overwrite; use new names for a second attempt.
