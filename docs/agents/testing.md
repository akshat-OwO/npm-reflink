# Testing npm-reflink

## Decide what would fail

Before adding a test, name the change a user would notice if the code broke. Search for that behaviour in the core tests, CLI tests and parity fixtures. If an existing case already sets up the same inputs, add the missing assertion there. If it already catches the failure, skip the new test.

For a bug, run the smallest reproducer against the broken code. Check that it fails for the expected reason and passes with the fix. For new behaviour, try removing the behaviour locally and confirm the test goes red. Undo the experiment. A test that still passes needs a better assertion.

- A successful exit alone misses a silent fallback. For a Fast-Path regression, check which path ran **and** compare the installed result with plain npm.
- A mock that returns the expected tree, a search for a line of source, or a second copy of the implementation in the assertion proves little. Assert an independent result, such as the target of a competing bin link.
- Check the failure path too when it matters. For a rejected install, compare the exit code, diagnostic and state left on disk. A missing fixture or an early skip must not satisfy the assertion.

Before keeping a negative assertion, check what happens with empty output. For example, verify that help lists public commands as well as hiding internal ones. Exercise JavaScript entry guards with accepted and rejected inputs. Counting occurrences of a condition in the source cannot tell whether it runs.

## Pay for real npm only where it adds evidence

Use a table of core cases for parsing, planning, eligibility and cache keys. Use a temporary directory for filesystem behaviour. Run real npm when its resolver, environment, lifecycle scripts, output or resulting tree determines the answer. Prefer the local registry and the smallest fixture that reproduces it.

Count the processes a change starts, including probes, warm-ups, both sides of a comparison and loops. One new loop over two commands and four formats can cost 16 npm launches per matrix cell. Reuse plain npm results only for identical inputs, including config, paths a script sees, umask and prior state. Keep mutable projects, caches and stores isolated unless sharing is the behaviour under test.

For a new or expanded end-to-end case, report the extra npm launches and why a cheaper check misses the regression. Compare affected tests before and after with the same npm and runner. Use `cargo nextest run --workspace --no-fail-fast` for the CI workload. Record slow cases separately from elapsed time because tests overlap. Never assert a speed threshold in a test.

When merging or removing cases, list each old test and its surviving assertions in the PR. Preserve the tree, both lockfiles, bin links, scripts, output and exit status wherever checked. For suite reductions, compare Rust line and branch coverage including the spawned CLI, plus V8 line coverage for the hook. Equal totals can hide a lost case. Inspect differences by file and branch even when CI is green. Run V8 coverage without `NODE_COMPILE_CACHE` so cached code cannot distort the report.

## Make the failure reproducible

- Wait for an observable event. Have the fixture signal that a script started, then release it after the competing operation completes. A sleep cannot establish that order. Bound waits and print the last observed state on timeout.
- Set mtimes explicitly on either side of npm's Hidden Lockfile freshness window. Two consecutive writes can land in the same window on a fast machine.
- Capture independent writers separately when order is unspecified. Keep exact bytes and ordering where users rely on them. Sorting all stderr or discarding warnings can hide a real regression.
- Give each test its own temporary paths and let the OS allocate ports. Reap children and release listeners on failure as well as success.
- Repeat a suspected flake alone and under normal parallel load on the affected runner and npm version. Record the failing observation and the cause. A green retry, a longer sleep or a weaker assertion does not fix a race.

## Testing against real npm

The e2e tests in `crates/npm-reflink-cli/tests/` drive whichever `npm` is first on `PATH`. CI runs the suite with npm 10, npm 11 and npm@latest (`.github/workflows/ci.yml`): a pull request runs one npm per OS, and `main` runs all three on every OS.

## Run the npm versions CI runs

A local run proves only the npm on your `PATH`. Check which one that is (`command -v npm`, `npm --version`). npm majors differ in the environment variables they set and in which builds they run, so a change can pass on one major and fail on another.

Before pushing a change to `hook.cjs`, Script Policy, eligibility, cache keys, config handling, or a test that drives npm, run the affected test binaries with npm 10 and npm@latest too:

```bash
NPM10="$(scripts/e2e/install-npm.sh 10 "$TMPDIR/npm-10")"          # prints the bin directory
NPMLATEST="$(scripts/e2e/install-npm.sh latest "$TMPDIR/npm-latest")"
PATH="$NPM10:$PATH" cargo test -p npm-reflink-cli --test hook_e2e
PATH="$NPMLATEST:$PATH" cargo test -p npm-reflink-cli --test hook_e2e
```

Delete both prefixes when you are done.

The `npm` on `PATH` may be a toolchain shim (corepack, volta, a version manager) that adds `npm_config_*` variables to the environment. A test that checks which environment a script sees, or how npm orders environment variables, can then behave differently than under a plain npm. Check with a prefix from `install-npm.sh` before concluding the code is wrong.

## Write tests that hold on every npm and every run

- Gate a test on the npm capability it needs, not on a major version number: npm 10.0 and 10.9 differ. Use or add a probe in `tests/common/mod.rs`, such as `active_npm_has_lifecycle_api()`.
- Take expected counts and trees from a plain npm run with the same inputs, not from numbers written into the test. A hooked run must not set its own expectations.
- Assert outcomes, never durations or retry counts. npm retries a varying number of times after an integrity error, and script and worker timings vary under CI load, so a test that asserts either one flakes.

## When tests fail

- Run the full suite with `cargo test --workspace --no-fail-fast`. Without it, cargo stops at the first failing test binary and the later binaries never run.
- Before calling a failure pre-existing, reproduce it on an untouched `origin/main` worktree with the same npm. If it reproduces, search the open issues and file one (`needs-triage`) when none exists, then link it from the PR. An unfiled failure gets diagnosed again by every later task.
