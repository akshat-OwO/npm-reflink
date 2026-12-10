#!/usr/bin/env bash
# Times the build under test and a baseline npm-reflink build (such as the previous release) in
# one pass of scripts/bench.sh: each round runs every tool and both builds once, in a new random
# order (--interleave), in the same scratch directory and against the same recorded registry
# mirror. Each build gets its own hook, Package Store and npm cache. Writes
# <work-dir>/results-head (every tool, with the build under test) and <work-dir>/results-baseline
# (the baseline's rows) for scripts/bench-report.mjs.
#
#   scripts/bench-ab.sh --work-dir <dir> --npm-reflink-bin <head> --baseline-bin <baseline> \
#     [scripts/bench.sh options...]
#
# Runs with --registry mirror and --interleave. Extra options (--repo, --scenario, --runs, ...) go
# to every pass. bench.sh records each build's commit from the git checkout that holds its binary.
# For a binary from elsewhere, set NPM_REFLINK_BENCH_COMMIT for the build under test and
# NPM_REFLINK_BENCH_BASELINE_COMMIT for the baseline.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="" head_bin="" base_bin=""
rest=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --work-dir) work="$2"; shift 2 ;;
    --npm-reflink-bin) head_bin="$2"; shift 2 ;;
    --baseline-bin) base_bin="$2"; shift 2 ;;
    *) rest+=("$1"); shift ;;
  esac
done
if [ -z "$work" ] || [ -z "$head_bin" ] || [ -z "$base_bin" ]; then
  echo "usage: scripts/bench-ab.sh --work-dir <dir> --npm-reflink-bin <head> --baseline-bin <baseline> [bench.sh options...]" >&2
  exit 1
fi

# Claim the work dir the way bench.sh does, before deleting or creating anything in it: only an
# empty or missing directory, or one bench.sh already marked, may be used.
readonly WORK_DIR_MARKER=".npm-reflink-bench"
# A directory that can't be listed counts as not empty.
listing=""
if [ -e "$work" ] && [ ! -f "${work}/${WORK_DIR_MARKER}" ] \
  && { ! listing="$(ls -A "$work" 2>/dev/null)" || [ -n "$listing" ]; }; then
  echo "ERROR: '${work}' exists, is not empty or can't be listed, and was not created by bench.sh." >&2
  echo "       Pick a new --work-dir; bench-ab.sh only writes to and cleans its own directory." >&2
  exit 1
fi
mkdir -p "$work"
touch "${work}/${WORK_DIR_MARKER}"

log() { echo "=== $(date -u +%FT%TZ) $*"; }
builds=(--build "head=${head_bin}" --build "baseline=${base_bin}")
if [ -n "${NPM_REFLINK_BENCH_COMMIT:-}" ]; then
  builds+=(--build-commit "head=${NPM_REFLINK_BENCH_COMMIT}")
fi
if [ -n "${NPM_REFLINK_BENCH_BASELINE_COMMIT:-}" ]; then
  builds+=(--build-commit "baseline=${NPM_REFLINK_BENCH_BASELINE_COMMIT}")
fi
bench() {
  # --build replaces NPM_REFLINK_BENCH_BIN, which bench.sh refuses next to it.
  env -u NPM_REFLINK_BENCH_BIN -u NPM_REFLINK_BENCH_COMMIT "${SCRIPT_DIR}/bench.sh" \
    --registry mirror --interleave --work-dir "$work" "${builds[@]}" "$@" ${rest[@]+"${rest[@]}"}
}

# The builds' caches, hooks and mirror markers are keyed by the labels head and baseline, not by
# the binaries, so a rerun in the same work dir with a rebuilt head or another baseline would read
# the previous binaries' Package Stores and npm caches. Start every run without them. Store Entries
# are read-only, so restore owner write permission before deleting. Dropping the markers makes
# each build record its own Resolution Prefetch guesses into the mirror again.
for dir in "$work"/caches/*/npm-reflink*@* "$work/npm-reflink-hook"; do
  [ -e "$dir" ] || continue
  chmod -R u+w "$dir" 2>/dev/null || true
  rm -rf "$dir"
  if [ -e "$dir" ]; then
    echo "ERROR: could not delete ${dir}; this run would read the previous build's state." >&2
    exit 1
  fi
done
rm -f "$work"/registry/recorded/*-npm-reflink@*

status=0
# A failed install stops bench.sh. Run each repo on its own, so one failure doesn't cost the
# other repos their numbers, unless the caller picked the repos.
repos=(typescript t3 gutenberg vscode)
for arg in ${rest[@]+"${rest[@]}"}; do
  case "$arg" in --repo | --quick) repos=("") ;; esac
done

all="$work/results-all"
rm -rf "$work/results-head" "$work/results-baseline" "$all" "$work/results"
mkdir -p "$all"
for repo in "${repos[@]}"; do
  log "head and baseline, interleaved: ${repo:-selected repos}"
  if ! bench ${repo:+--repo "$repo"}; then
    status=1
    log "failed: ${repo:-selected repos}"
  fi
  [ -d "$work/results" ] || continue
  cp -R "$work/results/." "$all/"
  rm -rf "$work/results"
done

# Split the rows of the two builds into the two directories bench-report.mjs reads.
if [ -f "$all/run-meta.json" ]; then
  node "${SCRIPT_DIR}/bench-aggregate.mjs" --split "$all" --out "$work" || status=1
fi
rm -rf "$all"
log "done (exit ${status})"
exit "$status"
