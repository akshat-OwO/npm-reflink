#!/usr/bin/env bash
set -euo pipefail

# Decides whether a release updates the website, and checks the benchmark run whose results the
# website shows. Used by the `preflight` job of .github/workflows/release.yml.
#
# Usage: scripts/release/check-benchmark-run.sh IS_PRERELEASE [RUN_ID]
#
# A stable release (IS_PRERELEASE=false) needs RUN_ID: a successful run of
# .github/workflows/benchmark.yml in this repository that still has its `benchmark-report`
# artifact. A prerelease never updates the website, so its RUN_ID is ignored.
#
# Prints `site=true|false` and `benchmark_run_id=<id>` on stdout, and appends them to
# $GITHUB_OUTPUT when it is set. Needs `gh` with a token that can read Actions
# ($GH_TOKEN) and $GITHUB_REPOSITORY.

die() {
  printf '::error::%s\n' "$*"
  exit 1
}

emit() {
  printf 'site=%s\nbenchmark_run_id=%s\n' "$1" "$2"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    printf 'site=%s\nbenchmark_run_id=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"
  fi
}

[ "$#" -ge 1 ] && [ "$#" -le 2 ] || die "usage: check-benchmark-run.sh IS_PRERELEASE [RUN_ID]"
is_prerelease="$1"
run_id="${2:-}"
run_id="${run_id//[[:space:]]/}"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"

if [ "$is_prerelease" = true ]; then
  if [ -n "$run_id" ]; then
    echo "::notice::A prerelease doesn't update the website; ignoring benchmark run ${run_id}."
  fi
  emit false ""
  exit 0
fi

if [ -z "$run_id" ]; then
  die "A stable release updates the website and needs benchmark_run_id: the ID of a successful run of the Benchmark workflow (.github/workflows/benchmark.yml), the number at the end of its URL."
fi
case "$run_id" in
  *[!0-9]*) die "benchmark_run_id must be a run ID, the number at the end of the run's URL; got '${run_id}'." ;;
esac

if ! run="$(gh api "repos/${repo}/actions/runs/${run_id}" --jq '[.path, .status, (.conclusion // ""), .html_url] | join("|")' 2>&1)"; then
  die "Can't read benchmark run ${run_id} in ${repo}: ${run}"
fi
IFS="|" read -r path status conclusion url <<<"$run"
# `path` reads ".github/workflows/benchmark.yml" or, for a run from another ref, with "@<ref>".
case "$path" in
  .github/workflows/benchmark.yml | .github/workflows/benchmark.yml@*) ;;
  *) die "Run ${run_id} is a run of ${path}, not of the Benchmark workflow (.github/workflows/benchmark.yml): ${url}" ;;
esac
if [ "$status" != completed ]; then
  die "Benchmark run ${run_id} is ${status}; wait for it to finish: ${url}"
fi
if [ "$conclusion" != success ]; then
  die "Benchmark run ${run_id} ended in ${conclusion}. The website shows only a run that passed, with no confirmed slowdown: ${url}"
fi

artifact="$(gh api "repos/${repo}/actions/runs/${run_id}/artifacts" --paginate \
  --jq '.artifacts[] | select(.name == "benchmark-report") | .expired' | head -n 1)"
if [ -z "$artifact" ]; then
  die "Benchmark run ${run_id} has no benchmark-report artifact: ${url}"
fi
if [ "$artifact" = true ]; then
  die "The benchmark-report artifact of run ${run_id} has expired; run the Benchmark workflow again: ${url}"
fi

echo "Benchmark run ${run_id} passed and has its report: ${url}"
emit true "$run_id"
