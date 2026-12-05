#!/usr/bin/env bash
# Times the build under test with every tool, then a baseline npm-reflink build (such as the
# previous release) with the two hooked tools, in the same scratch directory and against the same
# recorded registry mirror. Writes <work-dir>/results-head and <work-dir>/results-baseline for
# scripts/bench-report.mjs.
#
#   scripts/bench-ab.sh --work-dir <dir> --npm-reflink-bin <head> --baseline-bin <baseline> \
#     [scripts/bench.sh options...]
#
# Runs with --registry mirror. Extra options (--repo, --scenario, --runs, ...) go to every pass.
# bench.sh records each build's commit from the git checkout that holds its binary. For a binary
# from elsewhere, set NPM_REFLINK_BENCH_COMMIT for the build under test and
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
bench() { "${SCRIPT_DIR}/bench.sh" --registry mirror --work-dir "$work" "$@" ${rest[@]+"${rest[@]}"}; }
# The baseline must not read the Package Store, npm cache or hook the other build left.
# Store Entries are read-only, so restore owner write permission before deleting:
# a plain `rm -rf` leaves most of the store behind for the warm scenarios to read.
drop_hooked_state() {
  local dir
  for dir in "$work"/caches/*/npm-reflink "$work"/caches/*/npm-reflink-nolock \
    "$work"/caches/*/npm-reflink-install "$work"/caches/*/npm-reflink-install-nolock \
    "$work/npm-reflink-hook"; do
    [ -e "$dir" ] || continue
    chmod -R u+w "$dir" 2>/dev/null || true
    rm -rf "$dir"
    if [ -e "$dir" ]; then
      echo "ERROR: could not delete ${dir}; the baseline would read it." >&2
      exit 1
    fi
  done
}

status=0
# A failed install stops bench.sh. Run each repo on its own, so one failure doesn't cost the
# other repos their numbers, unless the caller picked the repos.
repos=(typescript t3 gutenberg vscode)
for arg in ${rest[@]+"${rest[@]}"}; do
  case "$arg" in --repo | --quick) repos=("") ;; esac
done

# bench_each <dest> <tool|all> <bench.sh args...>: runs bench.sh once per repo and collects the
# results in <dest>. With a tool name, only that tool's files are kept, since every pass
# rewrites the per-repo TSVs.
bench_each() {
  local dest="$1" tool="$2" repo
  shift 2
  mkdir -p "$dest"
  for repo in "${repos[@]}"; do
    rm -rf "$work/results"
    if ! bench "$@" ${repo:+--repo "$repo"}; then
      status=1
      log "failed: ${repo:-selected repos}: $*"
    fi
    [ -d "$work/results" ] || continue
    if [ "$tool" = all ]; then
      cp -R "$work/results/." "$dest/"
    else
      cp "$work"/results/*-"$tool".json "$work"/results/*-"$tool"-path.log "$dest/" 2>/dev/null || true
      cp "$work/results/run-meta.json" "$dest/run-meta.json" 2>/dev/null || true
    fi
  done
  rm -rf "$work/results"
}

rm -rf "$work/results-head" "$work/results-baseline"
log "build under test: all tools"
bench_each "$work/results-head" all --npm-reflink-bin "$head_bin"

for tool in npm-reflink npm-reflink-install; do
  drop_hooked_state
  log "baseline: ${tool}"
  # The head's commit override must not label the baseline.
  NPM_REFLINK_BENCH_COMMIT="${NPM_REFLINK_BENCH_BASELINE_COMMIT:-}" \
    bench_each "$work/results-baseline" "$tool" --npm-reflink-bin "$base_bin" --tool "$tool"
done
drop_hooked_state
log "done (exit ${status})"
exit "$status"
