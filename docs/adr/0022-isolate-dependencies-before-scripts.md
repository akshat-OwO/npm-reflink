# Isolate dependencies before lifecycle scripts

On Linux with hardlinks enabled, npm-reflink gave only the script-owning package private files before running its dependency lifecycle scripts. Other packages remained hardlinked to read-only Store Entries. A dependency script that edited a file in another package either failed with `EACCES` as an ordinary user, or changed the shared Store Entry after `chmod` or when running as `root` with `CAP_DAC_OVERRIDE` ([#392](https://github.com/akshat-OwO/npm-reflink/issues/392)).

## Decision

Defer cross-package isolation until after Build Cache restoration and choose its scope from process privileges whenever at least one dependency lifecycle script will execute (during Fast-Path installs, Extract Hook installs and `npm rebuild`):

1. **No isolation on cache hits or skipped scripts.** When `--ignore-scripts`, Script Policy or the Build Cache leaves zero pending dependency scripts, hardlinks stay untouched. The Extract Hook also checks Build Cache hits before triggering isolation.
2. **Whole tree under `CAP_DAC_OVERRIDE`.** On Linux, check `CapEff` bit 1 in `/proc/self/status` (falling back to `geteuid() == 0`). Because `0444` modes do not stop writes under `CAP_DAC_OVERRIDE`, any unisolated file allows silent Package Store corruption. npm-reflink isolates the whole `node_modules` tree with `OwnFiles::give_before_scripts` before the first pending script starts and renews `user.npm_reflink.own_files` after `node_modules/.package-lock.json` settles.
3. **Script owners and direct dependencies for ordinary users.** Without `CAP_DAC_OVERRIDE`, npm-reflink isolates each pending script's package directory and every installed direct dependency declared in its `dependencies`, `optionalDependencies`, `peerDependencies` and `peerDependenciesMeta` (following `install-strategy=linked` `.store` symlinks). Isolation runs in one batched barrier under a single project lock before parallel scripts start.
4. **Hardened detection and Build Cache checks.**
   - When `build_cache/unchanged.rs` sees a file sharing an inode with its Store Entry, it checks the file's mode, size and mtime against the Entry Record (`v2/records` or `v2/new-records`) instead of trusting inode equality alone.
   - `isolate-for-scripts` and `isolate-package` register remaining hardlinked entries with `note_entries_in_use` so background `check-entries` also runs after standalone `npm rebuild`.
   - The worker records each non-mutable `extract` and `git-extract` destination's integrity in memory so xattr-less filesystems such as `tmpfs` can isolate extracted packages before Arborist writes `node_modules/.package-lock.json`.
   - If isolation fails, npm-reflink rolls back or aborts rather than running scripts against shared store files.

## Considered options

- **Whole-tree isolation on every install with scripts, including non-root Btrfs and ext4.** On Linux Btrfs, running `isolate-tree` (`FICLONE` per file) took about 400 ms for 400 packages (8,000 files) and 1.26 s for 1,500 packages (30,000 files); on ext4 it copies hundreds of megabytes on every cold install or fresh worktree with an uncacheable script such as `bun` or `opencode-ai`. A scan of 300 real projects showed 68.7% declare Linux-compatible dependency scripts while real cross-package writes target direct dependencies (`opencode-ai`, `esbuild`, `bun`, `spectron`).
- **Whole-tree isolation only on Btrfs/XFS plus `CAP_DAC_OVERRIDE`.** Still adds 400 ms to over a second on Btrfs cold installs and uncacheable-script installs, and makes behavior differ between Btrfs and ext4.
- **Detection only.** Leaves ordinary users with `EACCES` on direct-dependency writes and leaves `root` containers able to corrupt Store Entries shared with concurrent installs and already-installed projects.
- **OS-level write interception (`LD_PRELOAD`, `seccomp`, `overlayfs`).** Static binaries bypass `LD_PRELOAD`, and container seccomp/AppArmor profiles restrict `ptrace`, `SECCOMP_RET_USER_NOTIF` and nested `overlayfs`.

## Residual limits

As an ordinary user, transitive dependencies and undeclared hoisted siblings remain hardlinked. Direct writes to them fail closed with `EACCES`. A script that runs `chmod` first can still mutate an unisolated file; the Build Cache check rejects saving or restoring affected builds and `check-entries` repairs the store in the background. Set `NPM_REFLINK_HARDLINKS=0` to isolate every package.
