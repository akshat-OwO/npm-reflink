# Lifecycle scripts

A project with root install scripts and a dependency with a `postinstall` installs through the hook and gets the same scripts run, in the same order, with the same results as vanilla npm, under npm's Script Policy for the active npm version.

## Sub-features

- `scripts-root-order` runs root `preinstall`, `install`, `postinstall`, `prepare` in npm's order.
- `scripts-dependency` runs an allowed dependency `postinstall` (esbuild replaces its JS shim with the native binary).
- `scripts-policy` skips an unreviewed dependency script on npm 12+ exactly as npm does.
- `scripts-nested` runs a root `postinstall` that does `cd sub && npm i`, with the inner npm hooked too.

## How to get to it (user POV)

- `npm ci` or `npm install` in a project with `scripts.preinstall`/`install`/`postinstall`/`prepare`.
- A dependency with install scripts, approved in `package.json` `allowScripts` on npm 11+.

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- Note the npm major from `launch.txt`; npm 12 changes the expected hook path (see Gotchas).

- **Vanilla reference.** Run `A="$($V fixture "$RUN" scripts s-vanilla)"`, `$V drive "$RUN" scripts-vanilla --vanilla --cwd "$A" -- npm ci --no-audit --no-fund`, and `$V tree "$RUN" "$A" scripts-vanilla`. `exit=0`.
- **Hooked install.** Run `B="$($V fixture "$RUN" scripts s-hook)"` and `$V drive "$RUN" scripts-hook --cwd "$B" -- npm ci --no-audit --no-fund`. On npm 10/11 the line shows `fast_path=done` and `scripts-hook.stderr` has `hook dispatch … scripts=1`.
- **Root order.** Run `cat "$B/lifecycle.log"`. The four lines are `preinstall`, `install`, `postinstall`, `prepare`.
- **Dependency script.** Run `$V tree "$RUN" "$B" scripts-hook` and `$V compare "$RUN" scripts-vanilla scripts-hook`. `differences=0`, and in `scripts-hook.tree` the `node_modules/esbuild/bin/esbuild` hash equals `node_modules/@esbuild/<platform>-<arch>/bin/esbuild`, which only the postinstall makes true.
- **Script Policy (npm 12+).** Drop the approval in two fresh copies and install both ways. Run `C="$($V fixture "$RUN" scripts s-unreviewed-vanilla)"`, `D="$($V fixture "$RUN" scripts s-unreviewed-hook)"`, and `for d in "$C" "$D"; do (cd "$d" && node -e "const p=require('./package.json');delete p.allowScripts;require('fs').writeFileSync('package.json',JSON.stringify(p,null,2)+'\n')"); done`. Then run `$V drive "$RUN" policy-vanilla --vanilla --cwd "$C" -- npm ci --no-audit --no-fund` and `$V drive "$RUN" policy-hook --cwd "$D" -- npm ci --no-audit --no-fund`, tree both, and compare. `differences=0`, both stderr files name `esbuild` as a skipped unreviewed script, and `node_modules/esbuild/bin/esbuild` differs from the native binary.
- **Nested install.** Install the vanilla reference first so both projects' tarballs are in the npm cache: run `M="$($V fixture "$RUN" nested n-vanilla)"` and `$V drive "$RUN" nested-vanilla --vanilla --cwd "$M" -- npm ci --no-audit --no-fund`. Then run `N="$($V fixture "$RUN" nested n-hook)"` and `$V drive "$RUN" nested-hook --cwd "$N" -- npm ci --no-audit --no-fund`. `nested-hook.stderr` has two `fast-path status=done` lines (outer project and `sub`), and `$V tree` plus `$V compare` of `$M` and `$N` report `differences=0`.
- **Proof.** Keep all `scripts-*`, `policy-*`, and `nested-*` artifacts, plus `lifecycle.log` contents in the summary.

## Gotchas

- npm 12 exposes no lifecycle API the hook can call, so any project with root install scripts falls back before `node_modules` is touched: `fast-path status=fallback reason="root-preinstall"`, and the install runs through the [Extract Hook](./extract-hook.md). Parity still holds; report the fallback, and do not count the run as Fast-Path coverage.
- npm 10 ignores `allowScripts` and always runs dependency scripts; the Script Policy journey only distinguishes vanilla from hooked behavior on npm 12+.
- `lifecycle.log` is appended to: a second install in the same copy adds four more lines.
- esbuild is platform-specific; the `@esbuild/<platform>-<arch>` directory name differs between macOS and Linux and between arm64 and x64.
