#!/usr/bin/env bash
# One sample job of .github/workflows/benchmark.yml: times every tool and every npm-reflink build
# in interleaved rounds. The workflow runs one job per repo; given `all`, it times every repo, one
# at a time, deleting each repo's clone, worktrees and caches before the next (--prune). A failed
# repo doesn't stop the others; the script exits 1 after all of them.
#
#   scripts/bench-ci/run-sample.sh <work-dir> <repo|all> <scenario|all> <bench.sh build options...>
#
# <work-dir> holds the prepare job's lockfiles and registry mirror. Results go to
# <work-dir>/results, with each repo's run metadata also kept as run-meta-<repo>.json.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ "$#" -lt 3 ]; then
  echo "usage: scripts/bench-ci/run-sample.sh <work-dir> <repo|all> <scenario|all> <build options...>" >&2
  exit 1
fi
work="$1" repo_input="$2" scenario="$3"
shift 3

repos=("$repo_input")
if [ "$repo_input" = all ]; then
  repos=(t3 typescript gutenberg vscode)
fi

# Waits up to 15 minutes for the 1-minute load average to drop to the core count. A macOS runner
# can start with a load of 30 or more on 3 cores while its own services settle, and timings taken
# then carry that load. Goes on with a warning when the load stays high.
wait_for_quiet() {
  local load cores waited=0
  cores="$(node -p 'require("os").cpus().length')"
  while :; do
    load="$(node -p 'require("os").loadavg()[0].toFixed(2)')"
    if awk -v l="$load" -v c="$cores" 'BEGIN { exit !(l <= c) }'; then
      echo "Load ${load} on ${cores} cores after ${waited} s."
      return 0
    fi
    if [ "$waited" -ge 900 ]; then
      echo "::warning::Load still ${load} on ${cores} cores after ${waited} s; timing anyway."
      return 0
    fi
    sleep 15
    waited=$((waited + 15))
  done
}

status=0
for repo in "${repos[@]}"; do
  echo "::group::${repo}"
  wait_for_quiet
  if ! "${SCRIPT_DIR}/../bench.sh" --registry mirror --interleave --prune \
    --work-dir "$work" --repo "$repo" --scenario "$scenario" "$@"; then
    echo "::error::bench.sh failed for ${repo}"
    status=1
  fi
  if [ -f "${work}/results/run-meta.json" ]; then
    cp "${work}/results/run-meta.json" "${work}/results/run-meta-${repo}.json"
  fi
  echo "::endgroup::"
  df -h "$work"
done
exit "$status"
