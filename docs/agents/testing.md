# Testing against real npm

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
