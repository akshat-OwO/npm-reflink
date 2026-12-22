# `enable` / `disable`

A user turns npm-reflink on with `npm-reflink enable`, which writes the hook and adds a fenced block to their shell profiles so new shells load it through `NODE_OPTIONS`, and turns it off with `npm-reflink disable`, which removes the block and restores each profile.

## Sub-features

- `enable-print` prints the profile snippet without writing anything.
- `enable-write` writes `~/.npm-reflink/hook.cjs` and adds the `# >>> npm-reflink >>>` block to the chosen shell's profile.
- `enable-shell` makes a new shell export `NODE_OPTIONS` containing `--require <hook>`, and npm installs in it are hooked.
- `enable-missing-hook` leaves `NODE_OPTIONS` alone in a new shell when the hook file is gone, so Node still starts.
- `status-active` reports the hook as active when `NODE_OPTIONS` loads it.
- `disable-restore` removes the block, deletes a profile that `enable` created, and new shells no longer load the hook.

## How to get to it (user POV)

- `npm-reflink enable`, `npm-reflink enable --shell zsh|bash|fish`, `npm-reflink enable --print`.
- `npm-reflink status`, then `npm-reflink disable`.

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- `$V drive "$RUN" enable-help --vanilla -- npm-reflink enable --help` exits `0`. If it does not, the binary predates the management commands (PR #26): report the journey as unreachable.
- `$RUN/home` has no `.bashrc`.

- **Print only.** Run `$V drive "$RUN" enable-print --vanilla -- npm-reflink enable --print --shell bash`. stdout starts with `# >>> npm-reflink >>>` and contains `--require` and the isolated hook path; no profile was written (`$RUN/home/.bashrc`, `.zshrc`, and `.config/fish` do not exist).
- **Enable.** Run `$V drive "$RUN" enable-bash --vanilla -- npm-reflink enable --shell bash`. stdout names `~/.bashrc` and ends with `Open a new shell to load the hook.`; `$RUN/home/.bashrc` contains the block.
- **New shell.** Run `$V drive "$RUN" enable-shell --vanilla -- bash -ic 'printf "%s\n" "$NODE_OPTIONS"'`. stdout contains `--require` followed by `$RUN/home/.npm-reflink/hook.cjs`.
- **Hooked install in that shell.** Run `P="$($V fixture "$RUN" hoisted en-app)"` and `$V drive "$RUN" enable-install --vanilla --cwd "$P" -- bash -ic 'NPM_REFLINK_DEBUG=1 npm ci --no-audit --no-fund'`. `enable-install.stderr` has `[npm-reflink]` lines, which the vanilla drive would not produce without the profile.
- **Missing hook.** Move `$RUN/home/.npm-reflink/hook.cjs` aside and repeat the new-shell drive as `enable-missing-hook`. stdout is an empty line, and `$V drive "$RUN" enable-missing-node --vanilla -- bash -ic 'node -e 0'` exits `0`. Move the file back.
- **Status.** Run `$V drive "$RUN" status -- npm-reflink status`. stdout has a line `active (NODE_OPTIONS loads …hook.cjs)` and the store entry count.
- **Disable.** Run `$V drive "$RUN" disable --vanilla -- npm-reflink disable`, then `$V drive "$RUN" disable-shell --vanilla -- bash -ic 'printf "[%s]\n" "$NODE_OPTIONS"'`. `$RUN/home/.bashrc` no longer exists (enable created it) and stdout is `[]`.
- **Proof.** Keep `enable-*` and `disable*` artifacts and a copy of the block: `$V drive "$RUN" enable-block --vanilla -- cat "$RUN/home/.bashrc"` before disabling.

## Gotchas

- `enable` and `disable` edit the profiles under `$HOME`. Run them only through `$V drive`, whose `env.sh` points `HOME` at the run directory and unsets `ZDOTDIR` and `XDG_CONFIG_HOME`; run any other way, they edit the user's real profiles.
- Pass `--shell` explicitly: without it `enable` follows `$SHELL` plus every shell that already has a profile, which differs between machines.
- `bash -ic` may print `no job control in this shell` on stderr; it does not affect the result.
- On macOS, `enable --shell bash` also edits an existing `~/.bash_profile` that does not source `~/.bashrc`; the isolated HOME has none.
