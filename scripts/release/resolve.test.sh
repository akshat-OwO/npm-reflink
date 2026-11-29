#!/usr/bin/env bash
set -euo pipefail

# Tests for scripts/release/resolve.sh. `npm` and `git` are replaced by stubs on PATH, so the
# tests need no network:
#   FAKE_NPM_OUT / FAKE_NPM_STATUS  output and exit status of `npm view <pkg>@<version> version`
#   FAKE_NPM_LATEST / FAKE_NPM_LATEST_STATUS
#                                   output and exit status of `npm view <pkg> dist-tags.latest`
#   FAKE_TAGS                       `git ls-remote --tags` output (`<sha>\trefs/tags/<tag>` lines)
#   FAKE_GIT_STATUS                 exit status of `git ls-remote`
#
# Usage: scripts/release/resolve.test.sh

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly RESOLVE="${SCRIPT_DIR}/resolve.sh"

STUBS="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-resolve-test.XXXXXX")"
trap 'rm -rf "$STUBS"' EXIT

cat >"$STUBS/npm" <<'EOF'
#!/usr/bin/env bash
[ "$1" = view ] || { echo "unexpected npm call: $*" >&2; exit 99; }
if [ "${3:-}" = dist-tags.latest ]; then
  printf '%s' "${FAKE_NPM_LATEST:-}"
  exit "${FAKE_NPM_LATEST_STATUS:-0}"
fi
printf '%s' "${FAKE_NPM_OUT:-}"
exit "${FAKE_NPM_STATUS:-0}"
EOF
cat >"$STUBS/git" <<'EOF'
#!/usr/bin/env bash
[ "$1" = ls-remote ] || { echo "unexpected git call: $*" >&2; exit 99; }
printf '%b' "${FAKE_TAGS:-}"
exit "${FAKE_GIT_STATUS:-0}"
EOF
chmod +x "$STUBS/npm" "$STUBS/git"

pass=0
fail=0
out=""
err=""
status=0

# Runs resolve.sh with the stubs first on PATH and no GITHUB_OUTPUT.
run() {
  local errfile="$STUBS/stderr"
  set +e
  out="$(env -u GITHUB_OUTPUT PATH="$STUBS:$PATH" "$RESOLVE" "$@" 2>"$errfile")"
  status=$?
  set -e
  err="$(cat "$errfile")"
}

ok() {
  pass=$((pass + 1))
  printf 'ok   %s\n' "$1"
}

not_ok() {
  fail=$((fail + 1))
  printf 'FAIL %s\n' "$1"
  printf '     %s\n' "${@:2}"
}

# expect_ok NAME KEY=VALUE... : resolve.sh succeeded and printed every KEY=VALUE line.
expect_ok() {
  local name="$1" line
  shift
  if [ "$status" -ne 0 ]; then
    not_ok "$name" "exit $status" "stderr: $err"
    return
  fi
  for line in "$@"; do
    if ! grep -Fxq -- "$line" <<<"$out"; then
      not_ok "$name" "missing '$line'" "stdout: $(tr '\n' ' ' <<<"$out")"
      return
    fi
  done
  ok "$name"
}

# expect_fail NAME SUBSTRING : resolve.sh failed and its stderr contains SUBSTRING.
expect_fail() {
  local name="$1" needle="$2"
  if [ "$status" -eq 0 ]; then
    not_ok "$name" "expected failure, got stdout: $(tr '\n' ' ' <<<"$out")"
  elif [[ "$err" != *"$needle"* ]]; then
    not_ok "$name" "stderr lacks '$needle'" "stderr: $err"
  else
    ok "$name"
  fi
}

reset() {
  export FAKE_NPM_OUT="" FAKE_NPM_STATUS=0 FAKE_NPM_LATEST="" FAKE_NPM_LATEST_STATUS=0 \
    FAKE_TAGS="" FAKE_GIT_STATUS=0
}

A=1111111111111111111111111111111111111111
B=2222222222222222222222222222222222222222

# --- Stable releases ---------------------------------------------------------------------------

reset
run 0.1.0
expect_ok "first stable release" \
  version=0.1.0 tag=v0.1.0 dist_tag=latest is_prerelease=false make_latest=true \
  "name=npm-reflink v0.1.0" notes_start_tag=

reset
run v0.1.0
expect_ok "leading v is stripped" version=0.1.0 tag=v0.1.0

reset
FAKE_TAGS="$A\trefs/tags/v0.1.0\n$A\trefs/tags/v0.2.0-alpha.1\n$A\trefs/tags/v0.1.10\n$A\trefs/tags/v0.1.9\n"
run 0.2.0
expect_ok "notes start at the highest lower stable tag, ignoring prereleases" \
  notes_start_tag=v0.1.10 make_latest=true

reset
FAKE_TAGS="$A\trefs/tags/v0.9.0\n$A\trefs/tags/v1.0.0\n"
run 1.0.1
expect_ok "notes compare numerically, not lexically" notes_start_tag=v1.0.0

reset
FAKE_TAGS="$A\trefs/tags/v0.3.0\n"
run 0.2.5
expect_fail "stable below the newest stable is refused" "move npm's 'latest' backwards"

reset
FAKE_TAGS="$A\trefs/tags/v0.1.0\n$A\trefs/tags/not-a-version\n$A\trefs/tags/v2\n"
run 0.2.0
expect_ok "tags that are not versions are ignored" notes_start_tag=v0.1.0

# --- Prereleases -------------------------------------------------------------------------------

reset
FAKE_TAGS="$A\trefs/tags/v0.1.0\n"
run 0.2.0-alpha.1
expect_ok "prerelease goes to its identifier's dist-tag" \
  version=0.2.0-alpha.1 tag=v0.2.0-alpha.1 dist_tag=alpha is_prerelease=true \
  make_latest=false notes_start_tag=

reset
run 1.0.0-rc.2
expect_ok "rc prerelease" dist_tag=rc

reset
run 1.0.0-beta
expect_ok "prerelease without a number" dist_tag=beta

reset
FAKE_TAGS="$A\trefs/tags/v0.5.0\n"
run 0.2.0-alpha.1
expect_ok "prerelease below the newest stable is allowed" dist_tag=alpha make_latest=false

reset
run 1.0.0-1
expect_fail "numeric prerelease cannot be a dist-tag" "cannot be an npm dist-tag"

reset
run 1.0.0-x.1
expect_fail "prerelease 'x' is a semver range" "cannot be an npm dist-tag"

reset
run 1.0.0-v2.1
expect_fail "prerelease 'v2' is a semver range" "cannot be an npm dist-tag"

reset
run 1.0.0-Alpha.1
expect_fail "uppercase prerelease is refused" "cannot be an npm dist-tag"

reset
run 1.0.0-latest.1
expect_fail "prerelease 'latest' is refused" "'latest' dist-tag"

# --- Invalid versions --------------------------------------------------------------------------

for bad in "" 1 1.2 1.2.3.4 01.2.3 1.02.3 1.2.03 1.2.3- 1.2.3-alpha..1 1.2.3-01 " 1.2.3" foo; do
  reset
  if [ -z "$bad" ]; then run; else run "$bad"; fi
  expect_fail "invalid version '$bad' is refused" "resolve:"
done

reset
run 1.2.3+build.5
expect_fail "build metadata is refused" "build metadata"

reset
run 1.0.0 2.0.0
expect_fail "two versions are refused" "expected one version"

# --- npm registry ------------------------------------------------------------------------------

reset
FAKE_NPM_OUT="0.1.0"
run 0.1.0
expect_fail "a version already on npm is refused" "already on npm"

reset
FAKE_NPM_OUT="npm error code E404" FAKE_NPM_STATUS=1
run 0.1.0
expect_ok "an unpublished package (E404) is fine" version=0.1.0

reset
FAKE_NPM_OUT="npm error code ETIMEDOUT" FAKE_NPM_STATUS=1
run 0.1.0
expect_fail "an npm failure stops the release" "could not query npm"

# --- Publish rerun (--allow-published) --------------------------------------------------------

reset
FAKE_NPM_OUT="0.1.0" FAKE_TAGS="$A\trefs/tags/v0.1.0\n"
run --allow-published --sha "$A" 0.1.0
expect_ok "a rerun accepts a version already on npm" version=0.1.0 dist_tag=latest make_latest=true

reset
FAKE_TAGS="$A\trefs/tags/v0.2.0\n"
run --allow-published 0.1.0
expect_fail "an unpublished rerun after a newer stable release is refused" "move npm's 'latest' backwards"

reset
FAKE_NPM_OUT="0.1.0" FAKE_TAGS="$A\trefs/tags/v0.2.0\n"
run --allow-published 0.1.0
expect_ok "a published rerun after a newer stable tag finishes without latest" make_latest=false

reset
FAKE_NPM_OUT="0.1.0" FAKE_NPM_LATEST="0.2.0"
run --allow-published 0.1.0
expect_ok "a published rerun after npm's latest moved finishes without latest" make_latest=false

reset
FAKE_NPM_OUT="0.1.0" FAKE_NPM_LATEST="0.2.0"
run 0.1.0
expect_fail "without --allow-published a published version is still refused" "already on npm"

reset
FAKE_NPM_OUT="0.1.0" FAKE_TAGS="$B\trefs/tags/v0.1.0\n"
run --allow-published --sha "$A" 0.1.0
expect_fail "a rerun still refuses a tag at another commit" "not at the dispatched commit"

reset
FAKE_NPM_OUT="npm error code ETIMEDOUT" FAKE_NPM_STATUS=1
run --allow-published 0.1.0
expect_fail "a rerun still stops on an npm failure" "could not query npm"

reset
FAKE_NPM_LATEST="0.2.0"
run --allow-published 0.1.0
expect_fail "a rerun after npm's latest moved ahead of the tags is refused" "npm's 'latest' is 0.2.0"

reset
FAKE_NPM_LATEST="0.3.0"
run 0.2.0
expect_fail "a stable below npm's latest is refused" "npm's 'latest' is 0.3.0"

reset
FAKE_NPM_OUT="0.1.0" FAKE_NPM_LATEST="0.1.0" FAKE_TAGS="$A\trefs/tags/v0.1.0\n"
run --allow-published --sha "$A" 0.1.0
expect_ok "a rerun of the version npm already has as latest is accepted" make_latest=true

reset
FAKE_NPM_LATEST="0.0.0"
run 0.1.0
expect_ok "the 0.0.0 placeholder on latest is older" version=0.1.0 make_latest=true

reset
FAKE_NPM_LATEST="2.0.0"
run 1.5.0-rc.1
expect_ok "prereleases do not check npm's latest" dist_tag=rc make_latest=false

reset
FAKE_NPM_LATEST="npm error code ETIMEDOUT" FAKE_NPM_LATEST_STATUS=1
run 0.1.0
expect_fail "an npm failure reading latest stops the release" "could not query npm for the 'latest'"

reset
FAKE_NPM_LATEST="npm error code E404" FAKE_NPM_LATEST_STATUS=1
run 0.1.0
expect_ok "an unpublished package has no latest" version=0.1.0

# --- Git tags ----------------------------------------------------------------------------------

reset
FAKE_GIT_STATUS=128
run 0.1.0
expect_fail "a git failure stops the release" "could not list tags"

reset
FAKE_TAGS="$A\trefs/tags/v0.1.0\n"
run --sha "$B" 0.1.0
expect_fail "an existing tag at another commit is refused" "not at the dispatched commit"

reset
FAKE_TAGS="$A\trefs/tags/v0.1.0\n"
run --sha "$A" 0.1.0
expect_ok "an existing tag at the dispatched commit is reused" tag=v0.1.0 notes_start_tag=

# --- GITHUB_OUTPUT -----------------------------------------------------------------------------

reset
gh_out="$STUBS/github_output"
printf 'earlier=1\n' >"$gh_out"
set +e
PATH="$STUBS:$PATH" GITHUB_OUTPUT="$gh_out" "$RESOLVE" 0.1.0 >/dev/null 2>&1
status=$?
set -e
if [ "$status" -eq 0 ] && grep -Fxq earlier=1 "$gh_out" && grep -Fxq dist_tag=latest "$gh_out" \
  && [ "$(grep -c '=' "$gh_out")" -eq 8 ]; then
  ok "outputs are appended to GITHUB_OUTPUT"
else
  not_ok "outputs are appended to GITHUB_OUTPUT" "exit $status" "$(cat "$gh_out")"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
