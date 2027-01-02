# Testing npm-reflink

## Decide what would fail

Name the regression a user would see. Search for the behaviour, its fixture and its reason code (`IneligibleReason` or `FALLBACK_REASONS`). Extend an existing case if it has the right inputs. Skip a new test if the regression is already covered.

For a bug, reproduce the failure before fixing it. For new behaviour, temporarily remove it and check that the test fails for the right reason. Undo the experiment.

- A Fast-Path test must show which path ran and compare the result with plain npm. An exit code alone can hide a fallback.
- For failures, check the exit code, diagnostic and state left on disk. Missing fixtures and early skips must fail.
- Pair negative checks with positive evidence. For example, help must list public commands and hide internal ones. Exercise JavaScript entry guards with accepted and rejected inputs.
- Check an independent outcome such as a competing bin link's target. Avoid assertions on source text, mocks that supply the expected answer and copies of the implementation.

## Pay for real npm only where it adds evidence

Choose the first layer that can detect the regression. In the PR explain why the cheaper layer would miss it.

1. Add a table row in `tests.rs` for parsing, planning, cache keys or eligibility.
2. Use a temporary directory for filesystem behaviour.
3. [Load the hook bundle](#test-hook-code) in Node and call a test export.
4. Use real npm for resolution, environment, scripts, output or the resulting tree. Prefer a local registry and the smallest fixture.

Count probes, warm-ups, comparisons and loops. Two commands across four formats with a baseline can add 16 launches per matrix cell. CI already covers npm majors. Never loop over them in a test.

Reuse a baseline only when config, script-visible paths, umask and prior state match. Isolate mutable projects, caches and stores unless the test covers sharing.

### Report the cost

For each new or expanded end-to-end case, report extra npm launches and why they're necessary. Compare before and after on the same npm and runner. Run `cargo nextest run --workspace --no-fail-fast` for the CI workload. Record slow cases separately because tests overlap. Never assert a timing threshold.

## Keep the suite lean

- Name tests for visible behaviour. Combine input variants in one table and include a `case` label in assertion messages. Skip private helper tests when the caller already covers them.
- Check for duplicate setup around 600 lines. [Split by behaviour](#where-tests-live) before 800. Keep setup visible and look in `support.rs` and `tests/common/` before adding helpers. Helpers return values and leave behaviour assertions to callers.
- Remove superseded tests in the same PR. Map each removed test to surviving assertions for the tree, both lockfiles, links, scripts, output and exit status.
- For reductions, compare Rust line and branch coverage including the spawned CLI. Compare hook V8 line coverage with `NODE_DISABLE_COMPILE_CACHE=1`. Inspect individual files and branches even when totals match.

Copy this checklist into the description of a PR that adds tests:

```markdown
- [ ] Regression: <what a user would notice>
- [ ] Layer: <rung>, because <the cheaper rung misses it>
- [ ] npm launches added: <n>
- [ ] No setup copied from another test
- [ ] Every touched test file is at most 800 lines
- [ ] Replaced tests removed, or kept because <reason>
```

## Where tests live

- Unit tests sit beside their module: `#[cfg(test)] mod tests;` in `foo/mod.rs`, with the tests in `foo/tests.rs`, or in a `foo/tests/` directory once they pass 800 lines. Never write an inline `mod tests { ... }` block in a production file.
- An integration test that outgrows one file becomes a directory target. The binary keeps its name, so `--test hook_e2e` still works:

  ```text
  crates/npm-reflink-cli/tests/
    common/mod.rs        helpers shared by every test binary
    hook_e2e/
      main.rs            #[path = "../common/mod.rs"] mod common; then one #[cfg(test)] mod <topic>; per topic
      support.rs         helpers for this binary only
      activation.rs      one behaviour per topic module
  ```

- Don't split a target into several top-level files. Each one is another test binary that links the whole crate, and CI pays for it in `cargo test --no-run`.
- When you move tests, keep their function names, so PR history and issue links still find them. Compare `cargo test -p <crate> -- --list` before and after.

### Protocol models, property suites, and scale tests

These run inside `cargo test --workspace` (rung 1/2 — zero npm launches) and catch concurrency, parser, and scale regressions cheaply:

- **`stateright` protocol models:** `crates/npm-reflink-fs/src/swap/tests/model.rs` checks `node_modules` directory swap, dot-entry preservation, rollback, and crash recovery; `script_rollback_model.rs` beside it checks the rollback after a failed script; `crates/npm-reflink-core/src/maintenance/repair_model_tests.rs` checks store repair locking, concurrent build-cache taint eviction, and fault handling. Update them whenever you change locking, swap, or repair state transitions.
- **`proptest` suites:** cover tar/symlink containment (`crates/npm-reflink-core/src/cacache/path_props_tests.rs`), `nopt` argv scanning (`crates/npm-reflink-core/src/nopt/tests.rs`), CLI/config `.npmrc` parsing and interpolation (`crates/npm-reflink-core/src/eligibility/tests/cli_props.rs`, `config_props.rs`), and `umask` algebra (`crates/npm-reflink-core/src/umask/tests.rs`).
- **5k-package scale test:** `crates/npm-reflink-core/tests/eligibility/scale.rs` exercises lockfile parsing, planning, omit filtering, and Hidden Lockfile formatting at 5,000 packages.

## Test hook code

The hook's source is a set of fragments under `crates/npm-reflink-cli/hook/main/`, and `build.rs` bundles them into `$OUT_DIR/hook.bundle.cjs` ([Where the code lives](../how-it-works.md#where-the-code-lives)). A Node-level test `require`s that bundle and calls a name from its test-only `module.exports`. Requiring the bundle outside npm installs nothing.

- In `crates/npm-reflink-cli/tests/`, get the path from `common::hook_bundle_path()`. Tests under `src/` use `concat!(env!("OUT_DIR"), "/hook.bundle.cjs")`.
- To test a function the exports lack, add it to `module.exports` in the last fragment of `main.order`.
- Never read, slice or `eval` the hook's text. It has no comments to anchor on, and fragments move.

## Make the failure reproducible

- Wait for an observable event. Have the fixture signal that a script started, then release it after the competing operation completes. A sleep cannot establish that order. Bound waits and print the last observed state on timeout.
- Set mtimes explicitly on either side of npm's Hidden Lockfile freshness window. Two consecutive writes can land in the same window on a fast machine.
- Capture independent writers separately when order is unspecified. Keep exact bytes and ordering where users rely on them. Sorting all stderr or discarding warnings can hide a real regression.
- Give each test its own temporary paths and let the OS allocate ports. Reap children and release listeners on failure as well as success.
- Repeat a suspected flake alone and under normal parallel load on the affected runner and npm version. Record the failing observation and the cause. A green retry, a longer sleep or a weaker assertion does not fix a race.

## Leave nothing behind

A full test run leaves the temp directory as it found it, also when tests fail.

- **Use `npm_reflink_testing::TempDir`.** Store Entries are read-only, so `tempfile::TempDir` can't delete a folder that holds a Package Store, and it ignores the error. This one makes folders writable first, retries for up to 10 seconds if files are still being added, and then fails the test. Clippy rejects `tempfile::tempdir()` and `tempfile::TempDir::new()`.
- **Wait for a worker that outlives npm.** The worker writes Packument Indexes after npm exits, and would create a deleted store again. With `NPM_REFLINK_DEBUG=1` it inherits npm's stderr, so `Command::output()` returns only when it has exited. Without debug, wait for the index files before the test ends.
- **Give a Node script its own `TMPDIR`.** If the script calls `mkdtemp` in `os.tmpdir()`, start it with `TMPDIR` set to a `TempDir`, so its folders go even when it throws.
- **npm's compile cache is in `target/`.** npm writes compiled JavaScript to the temp directory unless `NODE_COMPILE_CACHE` is set. `.cargo/config.toml` sets it for `cargo test`, unless you set it yourself.
- **Protect the real home directory.** Cargo sets `NPM_REFLINK_TEST_SANDBOX=1`. With `cfg(debug_assertions)`, writes in `hook`, `admin`, `store`, `git_cache` and `packument_index` reject targets directly under the OS user's home before touching disk. This covers shell profiles and symlinks back to the real store. Temporary homes and nested runner directories remain available. Release builds omit this guard.
- **Safe scratch cleanup.** Use `scripts/clean-scratch.sh <path>...` (supports `--dry-run`) to delete scratch folders containing read-only `0555`/`0444` Store Entries. It restores directory write bits without changing modes on hardlinked files or following symlinks, and refuses dangerous paths (`/`, `$HOME`, `$HOME/.npm-reflink`, top-level system dirs, repo root).

- **Keep the `TempDir` alive.** In `Store::new(TempDir::new().unwrap().path())` the folder is deleted at the end of the statement, and the code under test creates it again. Bind the `TempDir` to a variable first.

CI runs the suite with `TMPDIR` set to an empty folder and fails if anything is left in it. To check a change yourself, do the same and list the folder afterwards.

## Local PR verification

Use `scripts/verify-pr.sh` as one command before pushing a pull request:

```bash
scripts/verify-pr.sh --quick                     # Rust gate + tests under symlinked TMPDIR
scripts/verify-pr.sh                             # + Linux /dev/shm non-CoW check + HARDLINKS=0
scripts/verify-pr.sh --full                      # + npm 10,11,latest + parity.sh (--profile e2e)
scripts/verify-pr.sh --npm 10,latest --test foo  # targeted filter across specific npm majors
scripts/verify-pr.sh --clean-prefixes            # delete shared npm prefix cache
```

- **Shared locked npm prefix cache:** `--npm` provisions and reuses prefixes under `${NPM_REFLINK_NPM_CACHE:-$HOME/.cache/npm-reflink-dev/npm}` with atomic lock directories so concurrent threads never clobber each other.
- **Symlinked `TMPDIR`:** sets `TMPDIR` through a symlink (`link-tmp -> real-tmp`) on both Linux and macOS to catch `/var/folders -> /private/var` canonicalization bugs locally, and fails if any test leaks files into it.
- **Non-CoW and private-file checks:** on Linux with a writable non-CoW `/dev/shm`, runs `npm-reflink-fs` (`NPM_REFLINK_TEST_EXPECT=hardlink`) and `fast_path_cli` on `tmpfs` to emulate ext4; also exercises `NPM_REFLINK_HARDLINKS=0` with `NPM_REFLINK_TEST_SANDBOX=1`.
- **Fast e2e builds (`[profile.e2e]`):** `cargo build --profile e2e -p npm-reflink-cli` builds `target/e2e/npm-reflink` with release optimizations (`lto = false`, `codegen-units = 16`, `debug = 0`, `strip = false`) so local parity runs stay fast without changing `[profile.release]`.
- **Optional `sccache` and disk-budget hygiene:** `scripts/verify-pr.sh` inherits `RUSTC_WRAPPER` (such as `RUSTC_WRAPPER=sccache`) without requiring `sccache` to be installed, and reports `target/` disk usage at the end of a run. On multi-agent hosts where stale worktree builds can accumulate to 16–56 GB, check `du -sh target`, remove scratch trees with `scripts/clean-scratch.sh`, and run `cargo clean` before handback (see [rust.md](rust.md#shared-build-cache-sccache--worktree-disk-budget)).

## Testing against real npm

The e2e tests in `crates/npm-reflink-cli/tests/` drive whichever `npm` is first on `PATH`. CI runs the suite with npm 10, npm 11 and npm@latest (`.github/workflows/ci.yml`): a pull request runs one npm per OS, and `main` runs all three on every OS.

## Run the npm versions CI runs

A local run proves only the npm on your `PATH`. Check which one that is (`command -v npm`, `npm --version`). npm majors differ in the environment variables they set and in which builds they run, so a change can pass on one major and fail on another.

Before pushing a change under `crates/npm-reflink-cli/hook/`, to Script Policy, eligibility, cache keys, config handling, or a test that drives npm, run the affected test binaries with npm 10 and npm@latest too. For full workspace coverage across those majors using the shared locked prefix cache, run `scripts/verify-pr.sh --npm 10,latest` (avoid passing a binary name to `--test`, which is a positional test-name filter rather than `cargo test --test <binary>`). To run a single test binary directly:

```bash
NPM10="$(scripts/e2e/install-npm.sh 10 "$TMPDIR/npm-10")"          # prints the bin directory
NPMLATEST="$(scripts/e2e/install-npm.sh latest "$TMPDIR/npm-latest")"
PATH="$NPM10:$PATH" cargo test -p npm-reflink-cli --test hook_e2e
PATH="$NPMLATEST:$PATH" cargo test -p npm-reflink-cli --test hook_e2e
```

Delete both prefixes when you are done.

The `npm` on `PATH` may be a toolchain shim (corepack, volta, a version manager) that adds `npm_config_*` variables to the environment. A test that checks which environment a script sees, or how npm orders environment variables, can then behave differently than under a plain npm. Check with a prefix from `install-npm.sh` before concluding the code is wrong.

`npm-reflink doctor --parity` applies the rules of `scripts/e2e/compare-trees.cjs` in Rust (`admin/parity/compare.rs`). Change both together: `verdicts_match_the_script_ci_compares_trees_with` compares their verdicts.

## Nightly project parity

`.github/workflows/nightly-parity.yml` installs about 300 public projects with plain npm and with npm-reflink every night and compares the results. `scripts/nightly-parity/corpus.json` pins each project to a commit and names the traits it is there for, such as `git-dependencies` or `peer-conflicts`. Reproduce a difference, or check a change against one project or one trait, with:

```bash
cargo build --release -p npm-reflink-cli
node scripts/nightly-parity/run.mjs --npm 10.9.11 --project markedjs/marked
```

- **What it runs:** `npm ci` with an empty and with a warm npm cache and Package Store, then `npm install` with and without the lockfile and `npm install --no-save` without the lockfile. After a successful locked install, `install-repeat` runs `npm install` again on the same tree. Every other scenario starts from a fresh checkout at the same path. Every shard uses one npm and moves to the next each day, so three nights cover npm 10, 11 and latest.
- **What it compares:** the whole checkout with contents, modes and links, both lockfiles, the exit code, and npm's output without times, cache paths and the hook's debug lines. On stderr, plain npm can interleave deprecation and `gitignore-fallback` warnings. The comparison ignores their order within each adjacent group and checks every message and its count. It compares neighbouring `EBADENGINE` warnings as whole blocks in any order. npm-reflink doesn't update `yarn.lock` ([Other limitations](../platforms.md#other-limitations)), so an unchanged one in the project's folder is no difference when npm-reflink printed its warning about it.
- **What counts as a difference:** when something differs, both sides run again. A difference plain npm doesn't reproduce itself is discarded. Its repeat asks the registry for fresh metadata, so a version published during the run is discarded too. One the second npm-reflink run doesn't show is reported as intermittent, since a race in the hook is a bug too. The first npm-reflink run sets `NPM_REFLINK_DEBUG` to learn the path, and the second doesn't, so debug output is never reported.
- **What is skipped:** a project it can't fetch, and an install that still ends in a registry failure, a network failure, a full disk or an npm crash after three tries. Skipped is never counted as passed.
- **Third-party code never runs.** `--ignore-scripts` isn't enough: npm 10 still runs a Git dependency's `prepare` script. The harness also points `script-shell` at a shell that does nothing and builds every process's environment from nothing. Keep both when you change `sandbox.mjs`.
- **The harness must not change stored files.** Checkouts hold hardlinks to the Package Store, so a recursive `chmod` on one changes what later installs start from. That once made a correct install look wrong. The run stops when a stored file's mode, owner, size or mtime changes between two installs.
- **It passes `--no-audit --no-fund`,** so it can't see differences in npm's audit and funding summary.

The run's summary shows which path every install took and why any fell back. A full run on `main` keeps one issue up to date with every open difference and closes it when none is left. A difference leaves the list only when the same project matches again on the same npm major. File each cause as its own issue, reduced to a minimal reproduction.

To add a project, append its repository, full commit SHA, path and traits to `corpus.json`. Pick one with something the corpus lacks.

## Parity on generated projects

`scripts/generated-parity/run.mjs` builds small random projects, runs the same steps in each with plain npm and with npm-reflink, and compares every step. It finds combinations nobody wrote a fixture for. `.github/workflows/generated-parity.yml` runs it on fresh seeds every night with a time limit.

```bash
cargo build --release -p npm-reflink-cli
node scripts/generated-parity/run.mjs --history --no-shrink             # replay the first 12 reports of #287
node scripts/generated-parity/run.mjs --ci                              # the fourteen PR projects
node scripts/generated-parity/run.mjs --ci --control                    # plain npm on both sides
node scripts/generated-parity/run.mjs --seed scripts-foreground --seed scripts-required
node scripts/generated-parity/run.mjs --npm 11 --seed 1797940000-12    # one project from a report
node scripts/generated-parity/run.mjs --case case.json                 # a shrunk project
node scripts/generated-parity/run.mjs --npm 10 --npm 11 --npm latest --minutes 10
node scripts/generated-parity/run.mjs --npm 10 --npm 11 --npm latest --known   # only the known differences
node scripts/generated-parity/run.mjs --baseline-bin /path/to/main-bin --cases 30  # differential triage
node scripts/generated-parity/run.mjs --seed 1797940000-12 --shrink-kind mode      # shrink a specific diff kind
node scripts/generated-parity/run.mjs --assert-no-hardlinks --cases 30             # verify NPM_REFLINK_HARDLINKS=0
node scripts/generated-parity/run.mjs --resolver --npm 11.11.0 --npm 11 --npm 12 --cases 60  # In-Process Resolver
```

- **Replay [#287](https://github.com/akshat-OwO/npm-reflink/issues/287).** `--history` runs all 89 original failing projects from the December 22–29 reports, each on the exact npm release that found it. Select a subset with repeated `--seed`, for example `--history --seed marked-repeat-52526957398.1-81`. A skip fails this run. Use `--no-shrink` for a first pass and inspect `results.json` for known differences. This is an on-demand investigation, outside the PR and nightly suites.
- **The seed is the project.** `generate.mjs` uses only the seed, so a seed gives the same project on every machine until someone changes the generator. `case.json` in the results keeps working after that.
- **No network.** Each job has its own registry on a loopback port, and requests to any other host go to a proxy that doesn't exist.
- **Steps.** Plain npm writes the first lockfile. Then come `npm ci` with an empty cache and Package Store, and edits followed by `npm install` or `npm ci` on the same checkout. The comparison stops at the first step that differs, because the projects are no longer the same after it.
- **The rules are the nightly run's.** `compare.mjs`, `sandbox.mjs` and `compare-trees.cjs` decide what is a difference and what is noise, and stop the run when the harness changes a stored file.
- **npm 10 repeats more often for nested bundles.** When a tarball bundles a package that has a bundle of its own, npm 10 doesn't always install the same packages. In one such project, a package was there after 3 of 40 plain installs. Before the harness reports a difference in such a project, plain npm runs up to 30 more times, and what differs in any of them is noise.
- **Failures shrink.** Path failures keep the original steps, and lifecycle projects stay intact so only the exact generated scripts can run. For other failures, the report has a smaller project whose differences are all of kinds the generated one also had. Two bugs in one project can shrink to either one, so run the seed again after a fix. Pass `--shrink-kind <kind>` (repeatable or comma-separated: `tree`, `mode`, `lockfile`, `package-lock`, `hidden-lockfile`, `bin`, `bin-links`, `node_modules`, `project-files`, `exit`, `output`, `stdout`, `stderr`, `hook`, `hardlinks`) to lock the shrinker onto specific difference kind(s) so shrinking never collapses onto an unrelated warning or output difference.
- **Differential baseline triage.** Pass `--baseline-bin <path>` (for example a release binary built from `main`) to replay differing seeds and seeds with a possible Fast-Path loss. A step that took `done`, `done-after-resolve` or `noop` on the baseline and none of them on head is a `new-regression`, even if the installed results match. Changes between those three paths are fine here.

  To replay a path regression, set `BASELINE_BIN` to the original baseline binary before running the printed command. For other differences the harness checks plain-npm stability.

  Each differing seed is classified as `new-regression`, `pre-existing`, `npm-flake`, or `known`, written to `triage.json` alongside `results.json` and summarized in a Markdown table. In differential mode, the script exits non-zero only on `new-regression`, a stopped `--known` case, or zero compared projects.
- **No-hardlinks check.** Pass `--assert-no-hardlinks` to run with `NPM_REFLINK_HARDLINKS=0` and fail if `node_modules` retains hardlinked files (`links > 1`). The check runs only on steps where plain npm exited 0, so npm-rejected installs that leave `node_modules` untouched produce no false positives.
- **Projects for the resolver.** Few generated projects can use the [In-Process Resolver](../how-it-works.md#in-process-resolver), because most have a bundle, an override or a workspace. `--resolver` leaves these out, adds dense peer graphs with conflicts, optional peers and several versions of a package, aliases, upper-case names and published `workspaces` fields, and installs while every packument is fresh.

  Run it after a change under `resolver/`. In its summary, `npm install` steps with `done` or `noop` never started npm's Arborist, and `done-after-resolve` steps did. On npm 11.11 and later the run fails when an install that needs the resolver never reaches it, because such installs match npm without testing anything.
- **Known differences.** A run fails only on new ones. `known-issues.mjs` has a narrow rule for each known one: an open issue, or a difference listed under "Small differences from npm" in `docs/platforms.md` or too small to list. `known-cases.mjs` has the smallest project that shows it. The nightly run installs those too, and fails when one no longer differs, so the list can't go stale.

  Cases marked `timing` don't always differ, so they never fail it. The case for several failed install scripts is the only one that runs scripts. It is made and guarded by `lifecycle.mjs`, and both of its scripts wait until the other one has started, so it needs at least three CPUs. A machine with fewer skips it and says so. Delete the rule and the case in the pull request that fixes the difference.
- **Fast-Path share.** Random seeds without a baseline have no path expectations. The summary shows the share by npm version and step, and says which fallback reasons `docs/platforms.md` covers. If the share drops, the run proves less. A reason the docs don't cover breaks "Warm means Fast-Path" or needs a line there.
- **Check the harness with `--control`.** It runs plain npm on both sides, skips hook path assertions and still requires lifecycle events. Any difference points to the harness or unstable plain npm behaviour.

A failing night opens or updates one issue. It never closes it: the next night has other seeds, so a clean night doesn't show that a bug is gone. Reproduce each cause by hand and add its rule and case.

File an issue only when npm-reflink installs something wrong or missing, fails where npm succeeds, or changes a file people commit. Then close the nightly one.

### What the PR checks protect

The `release scripts` job runs `--ci` with the existing release binary. [paths.mjs](../../scripts/generated-parity/paths.mjs) pins npm and the expected path of every step, including fallbacks. An explicit `--seed` for one of these projects on the pinned npm uses the same expectations. With `--baseline-bin`, the baseline supplies the expectations instead. A mismatch prints the seed, step number, expected and actual path, and reason.

When changing the generator or npm pin, inspect every changed path against the previous binary before updating the table. The four original seeds cover hoisted and linked installs, workspaces, bundles and aliases. Three more exercise lifecycle scripts. Two check inconsistent bundle metadata and the source of nested files. One covers a missing command file. Three more cover workspace pruning, command removal and repeated root scripts. One checks `--no-save` with and without a lockfile. Together they take 94 npm installs (14 lockfile setups and 40 steps on both sides), plus the same five npm setup and version calls.

- `no-save` checks that the Hidden Lockfile keeps the project name and version with an existing lockfile and omits both after deleting the lockfile and installed tree. A final install uses a `file:.` development dependency to check that the Fast-Path supports a link to the project itself and leaves the root flags unchanged.
- `bundle-workspace` keeps a workspace's dependency when a skipped optional package bundles a copy of the workspace. Scheduled runs also check redundant devOptional marks, optional peers and obsolete lockfile entries under kept bundles on the affected npm versions.
- Scheduled runs of `bundle-directories-bin`, `bundle-overrides`, `bundle-install-fields`, `bundle-lacks-listed` and `bundle-replaces-locked` install one unusual bundle each, with and without a lockfile, on every npm version. The first takes its commands from a folder. The second has root `overrides` for a bundled package. The third has fields that old npm versions wrote. In the fourth, npm must leave out two packages that the lockfile lists and the tarball lacks. In the last, the tarball's copy must replace the version in the lockfile.
- `linked-workspace-bin` checks which workspace files become executable and where the consumer’s links point when `./alpha` and `alpha` name different files. It lists `beta` before `beta/.` to check that npm resolves the dot segment. For `gamma`, npm keeps the trailing slash in the Hidden Lockfile and links to the same file as `alpha`. The next install removes all three commands and checks the links again. Scheduled seeds starting with `marked-repeat-` also remove workspace commands in linked projects or delete only the lockfile and reinstall twice for omit flags and platform restrictions.
- `scripts-linked-repeat` compares each root event, including repeated events, after `npm ci` and two installs. The last install uses npm's script runner.
- Scheduled runs of `scripts-blocked-repeat` check that npm 12 warns about four dependencies on both installs without running any scripts. The warnings for `first` (install) and `second` (postinstall) stay the same. Both `gyp-install` and `gyp-postinstall` ship `binding.gyp`. On the second install, npm reports only `install: node-gyp rebuild` for each. This replaces the install command for `gyp-install` and drops the postinstall command for `gyp-postinstall`.
- The scheduled `skipped-libc` case on npm 11.6.1 requires exact skipped entries in the Hidden Lockfile. Otherwise the known difference would stop comparison before a repeat install could leave an extra platform package.

- `missing-bin` declares a command whose file the package omits. After `npm ci`, both unchanged `npm install` runs must reinstall the package and leave an empty `node_modules/.bin`. Scheduled runs check this seed and its linked variant, `missing-bin-linked`, on every npm version.
- `shadowed-bundle` checks which copy npm installs when a tarball ships an extra package that shadows a skipped optional dependency. The warm reinstall disables audit to exercise the In-Process Resolver. The offline reinstall disables bundle rebuilds and checks that only the replacement gets a bin link. Scheduled seeds start with `marked-` so bundled copies have distinct `index.js` files and license metadata. Older seeds replay with their original contents.
- `undeclared-bundle` removes the parent's `bundleDependencies` from npm's lockfile and leaves the child's `inBundle` intact. The registry only serves the child inside its parent. Plain `npm ci` must report `E404` with and without `--no-rebuild-bundle`. Scheduled generated runs also check this seed on every npm version.
- `scripts-shadowed-bundle` runs the replacement’s failing optional install with `--no-rebuild-bundle`. npm handles the cold install under the existing post-resolution script policy. On the pinned npm version, two warm reinstalls run the script first natively and then with `NPM_REFLINK_NATIVE_SCRIPTS=0`. Both must record the install event and match npm’s cleanup and added count.
- `scripts-foreground` runs dependency and root preinstall, install and postinstall, workspace and root prepare, and an optional install that exits 17. Plain npm must succeed and stream dependency output under `--foreground-scripts`.
- `scripts-required` runs a required dependency install in the background. Plain npm must exit 17. All lifecycle projects compare output, exit, tree and lockfiles as usual. Each step's `lifecycle` in `results.json` also records event order, working directories, quoted arguments, and the script's full sandbox environment. The harness normalizes its work and cache paths and the inherited part of `PATH`.

  It checks the four hook inputs (`NODE_OPTIONS`, `NPM_REFLINK_DIR`, `NPM_REFLINK_DEBUG`, `NPM_REFLINK_UNTESTED_NPM`) and the hook's recursion guard (`NPM_REFLINK_ACTIVE_DIRS` must name the checkout) separately. Plain npm supplies the event order and the remaining environment keys, values and key order. Key order matters because node-gyp writes npm configuration into `config.gypi` in the order it encounters it. A missing reference event fails the run.
- Only an exact match for a project generated by [lifecycle.mjs](../../scripts/generated-parity/lifecycle.mjs) enables scripts. The runner rejects modified replays of these lifecycle seeds. The generated shell checks the directory and literal command before running the recorder. All packages come from the loopback registry. Lockfile setup, other generated projects and every public nightly checkout keep both `ignore-scripts` and the inert shell.
- The workspace tests check worker ping replies in `worker_cli` and pin the three Build Cache store addresses for fixed inputs in `saved_builds_keep_their_store_addresses`. Changing a domain or key format invalidates saved builds. Review compatibility before changing those expectations.

## The nightly run against npm releases

`.github/workflows/nightly-npm.yml` runs the workspace tests and `scripts/e2e/parity.sh` on Linux and macOS every night, so a new npm release fails there before a user finds it. `scripts/nightly-npm/nightly-npm.mjs` picks the versions and reports the result.

| Versions | When |
| --- | --- |
| `npm@latest`, and the newest release of the other supported majors | Every night |
| npm's `next-<major>` tags, when they are ahead of that major's newest release | Every night |
| Versions with an open issue from this workflow | Every night, until they pass |
| The oldest supported npm: the minimum version, 10.8.0, and the newest patch of each later major's first minor, such as 11.0.0 | Sundays |

- **Skipped versions.** A version that already passed at the same commit is skipped, unless it has an open issue.
- **Issues.** Each failing version has one open issue with the failing tests, the run and the commands to reproduce it. Later failures rewrite its description and add a comment only when the failing tests change. When the version passes, the workflow comments and closes the issue.
- **Prereleases.** A version ahead of `latest` has "(prerelease)" in the title and a note in the description. Its issue closes when npm replaces the prerelease.
- **Versions below the minimum.** npm-reflink leaves npm unchanged there, so a night never tests them, and the workflow closes their open issues. A run you start for one never opens an issue.
- **Inconclusive results.** When a job stops before the suites, for example because a build or a download failed, the run is red but no issue changes.
- **Permissions.** Only the `report` job can write issues. It runs nothing the test jobs produced.

Test specific versions, or the Sunday set, on demand:

```bash
gh workflow run nightly-npm.yml -f npm="11.1.0 12.0.0"
gh workflow run nightly-npm.yml -f oldest=true
```

On a branch other than `main` (`--ref <branch>`), the run prints the issue changes in its summary and makes none. `node --test scripts/nightly-npm/nightly-npm.test.mjs` tests the script against a local server. When npm-reflink supports a new major, add it to `SUPPORTED_MAJORS` in the script. When the minimum changes, update `MINIMUM_VERSION` there.

## Write tests that hold on every npm and every run

- Gate a test on the npm capability it needs, not on a major version number: npm 10.8 and 10.9 differ. Use or add a probe in `tests/common/`, such as `active_npm_has_lifecycle_api()`.
- Take expected counts and trees from a plain npm run with the same inputs, not from numbers written into the test. A hooked run must not set its own expectations.
- Assert outcomes, never durations or retry counts. npm retries a varying number of times after an integrity error, and script and worker timings vary under CI load, so a test that asserts either one flakes.

## When tests fail

- Run the full suite with `cargo test --workspace --no-fail-fast`. Without it, cargo stops at the first failing test binary and the later binaries never run.
- Before calling a failure pre-existing, reproduce it on an untouched `origin/main` worktree with the same npm. If it reproduces, search the open issues and file one (`needs-triage`) when none exists, then link it from the PR. An unfiled failure gets diagnosed again by every later task.
