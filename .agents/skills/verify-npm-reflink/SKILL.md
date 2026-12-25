---
name: verify-npm-reflink
description: "Drive the real npm-reflink binary and hook through npm in an isolated sandbox and capture evidence. Use to prove a change to the hook, Fast-Path Install, Extract Hook, Script Policy, Package Store, or the enable/disable/gc/doctor commands works; to check vanilla-vs-hook parity on macOS APFS or Linux btrfs/xfs/ext4; or when asked to verify npm-reflink end to end."
---

# Verify npm-reflink

npm-reflink has no server and no UI: the user surface is plain `npm ci` / `npm install` with `hook.cjs` preloaded through `NODE_OPTIONS`, plus the `npm-reflink` CLI. A verification run builds the release binary, creates a disposable **run directory** that owns every piece of state (HOME, npm cache, npm config, Package Store), drives npm in it with and without the hook, and compares what lands on disk with what vanilla npm produces.

The helper is `.agents/skills/verify-npm-reflink/scripts/verify.sh` (below: `verify.sh`; `--help` lists every command). Run it from the repo root. The parity sweep is `scripts/e2e/parity.sh`, the same script CI runs (`.github/workflows/e2e.yml`).

## Isolation

The user's real `~/.npm-reflink`, `~/.npmrc`, npm cache, and shell profiles stay untouched. Every command goes through `verify.sh drive`, which sources `<run>/env.sh` in a subshell (isolated `HOME`, `npm_config_cache`, `npm_config_userconfig`, `npm_config_globalconfig`, `NPM_REFLINK_DIR`; `NODE_OPTIONS`, `ZDOTDIR`, `XDG_CONFIG_HOME` unset) and adds `NODE_OPTIONS=--require <run>/home/.npm-reflink/hook.cjs` to that one command unless `--vanilla` is given. A run directory belongs to one run; start a new one with `launch` rather than sharing.

## 1. Launch

```bash
V=.agents/skills/verify-npm-reflink/scripts/verify.sh
$V launch                                  # macOS host, release binary (default), npm on PATH
$V launch --profile e2e                    # fast functional build (target/e2e/npm-reflink, skips LTO)
$V launch --npm-bin "$(scripts/e2e/install-npm.sh 10 /tmp/npm-reflink-npm-10)"   # a specific npm
```

Ready is the last stdout line, `READY run=<dir> evidence=<dir> hook=<path> bin=<path> npm=<version> fs=<type>`. Keep `run=` as `$RUN`. Every driven command runs under umask `022` (`--umask` overrides it; npm and Materialization both apply it, so trees match under any umask). `launch` defaults to `--profile release` (`cargo build --release -p npm-reflink-cli`) for timing and release-parity evidence; pass `--profile e2e` (`cargo build --profile e2e -p npm-reflink-cli`, `lto = false`, `debug = 0`) for fast local functional runs without LTO rebuilds. It writes the hook into the isolated HOME (`npm-reflink hook path`), and records `launch.txt` in the evidence directory (default `.verify/<os>-<fs>/`). `--run-dir` must sit on the filesystem under test, since Materialization picks clonefile, reflink, or hardlink from the filesystem shared by the store and the project. If `scripts/verify-pr.sh --npm ...` already provisioned npm prefixes, you can point `--npm-bin` at `${NPM_REFLINK_NPM_CACHE:-$HOME/.cache/npm-reflink-dev/npm}/npm-<spec>/bin` instead of downloading a fresh prefix.

## 2. Doctor

```bash
$V doctor "$RUN"
```

It checks the binary version and git revision, that the hook exists with the same version and records this binary, that the store is writable, that npm resolves the isolated cache and userconfig, and clone support. It then runs `npm-reflink doctor` with the hook loaded. On a binary without that subcommand (before the management commands landed) it runs the `npm-reflink-fs` probe suite (`cargo test -p npm-reflink-fs --lib fs_matrix_expected_backend`) on the run's filesystem and expects the backend that a plain `cp -c` / `cp --reflink=always` / `ln` check found. Every line must be `ok`, with one expected warning: `npm-reflink doctor` reports `warn filesystem` on a hardlink filesystem such as ext4 (no copy-on-write clones). Output lands in `doctor.txt`. Run doctor again whenever a drive looks wrong.

## 3. Drive

Pick journeys from the feature map, [`features/README.md`](features/README.md): it lists each feature file, the baseline, and the proof rules. The primitives:

```bash
P="$($V fixture "$RUN" hoisted app)"                                     # copy scripts/e2e/fixtures/hoisted
$V drive "$RUN" app-vanilla --vanilla --cwd "$P" -- npm ci --no-audit --no-fund
$V drive "$RUN" app-hook --cwd "$P" -- npm ci --no-audit --no-fund       # hook loaded, NPM_REFLINK_DEBUG=1
$V tree "$RUN" "$P" app-hook                                              # manifest -> <evidence>/app-hook.tree
$V compare "$RUN" app-vanilla app-hook                                    # exits 1 on any difference
```

`drive` prints `<label> mode=… exit=… ms=… df_delta_kb=… du_kb=… fast_path=…` and writes `<label>.{cmd,stdout,stderr,metrics}`. The hook's debug lines (`[npm-reflink] fast-path status=…`, `hook dispatch …`, `extract hook: hits=… misses=…`) are in `<label>.stderr`.

For a full parity sweep over every fixture (hoisted, workspaces, scripts, nested, linked) in one go:

```bash
umask 022    # or 0002 (Ubuntu's default); CI runs both
scripts/e2e/parity.sh --npm-bin <dir> --work-dir <dir on fs under test> --evidence .verify/<platform>/parity-npm-<v>
```

### Platforms

- **macOS host (APFS):** run as above; `$TMPDIR` is APFS.
- **Linux (btrfs, xfs, ext4):** use the Lima VM from `scripts/sandbox.sh` (`docs/benchmarks.md`). Start it with `$V lima-up`, which refuses an instance or disks it did not create. In the guest the repo is mounted read-only at `/workspace`, so both the run directory and the evidence go on the mount under test, and are copied back afterwards:

  ```bash
  S="scripts/sandbox.sh shell --"
  $S $V launch --run-dir /mnt/btrfs/verify/run --evidence /mnt/btrfs/verify/evidence --npm-bin /opt/npm-reflink/npm-11/bin
  $S $V doctor /mnt/btrfs/verify/run
  $S $V drive /mnt/btrfs/verify/run …
  $V lima-collect /mnt/btrfs/verify/evidence .verify/lima-btrfs
  ```

  npm 10, 11, and latest are at `/opt/npm-reflink/npm-{10,11,latest}/bin`. Expected backends: btrfs and xfs `reflink`, ext4 `hardlink`.

## 4. Evidence

Evidence lives under `.verify/` (gitignored) and must survive cleanup. A proof drives the real user path (npm with the hook preloaded, or the `npm-reflink` CLI), never internal subcommands such as `fast-path` or `worker`, and captures both the action and the resulting state:

- the command, exit status, stdout, stderr (with hook debug lines);
- timings (`ms` in `<label>.metrics` or `results.tsv`);
- the tree comparison against vanilla npm and `npm ls --all --json` when the journey installs packages;
- `du_kb` (logical size) next to `df_delta_kb` (blocks actually allocated) for installs, to show clone or hardlink sharing;
- side effects outside `node_modules`: `package.json`, `package-lock.json`, shell profiles, store entry counts.

Finish with `.verify/SUMMARY.md`: platforms and npm versions covered, which doctor path ran, a timing table, tree-diff results, `du`/`df` deltas, and every parity difference with its cause.

## 5. Cleanup

```bash
$V cleanup "$RUN"                                   # host run directory
$S $V cleanup /mnt/btrfs/verify/run                 # each guest run directory
$V lima-down                                        # deletes the VM and disks only if this lima-up created them
                                                    # (also after a failed lima-up, which then refuses to retry until you run it)
```

`cleanup` delegates to `scripts/clean-scratch.sh` to delete only a directory that `launch` marked, restoring write bits on read-only Store Entry directories without mutating hardlinked file modes or following symlinks. Use `scripts/clean-scratch.sh <path>...` directly for any other scratch directories (such as custom `install-npm.sh` prefixes or parity work dirs). Afterwards confirm `.verify/` still holds the evidence, `limactl list` shows no instance this run started, and no `npm`/`node` processes from the run remain. Run cleanup after a failed attempt too.

## Known parity differences

- **Hardlink backend:** on ext4, files hardlinked from the store keep the Store Entry's read-only mode: npm's mode without write bits (`0444`/`0555` where npm writes `0644`/`0755` under umask `022`, or `0664`/`0775` under `0002`). `compare-trees.cjs` counts these as `hardlink-readonly` and fails on anything else.
- **npm 12 and root lifecycle scripts:** npm 12 has no private lifecycle API the hook can call, so a project with root install scripts falls back before touching `node_modules` (`fast-path status=fallback reason="root-preinstall"`), and the install goes through the Extract Hook instead.
