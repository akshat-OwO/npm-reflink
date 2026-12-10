#!/usr/bin/env bash
# One sample job of .github/workflows/benchmark.yml: times every tool and every npm-reflink build
# in interleaved rounds, one repo at a time, deleting each repo's clone, worktrees and caches before
# the next (--prune). A failed repo doesn't stop the others; the script exits 1 after all of them.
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

status=0
for repo in "${repos[@]}"; do
  echo "::group::${repo}"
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
