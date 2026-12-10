#!/usr/bin/env bash
# Installs the npm, pnpm, bun and hyperfine versions of a benchmark run on a GitHub-hosted runner,
# on top of the Node that actions/setup-node installed, and prints what is on PATH. Every job of a
# run installs the same versions, so the report's machines table shows one version per tool.
#
#   scripts/bench-ci/setup-tools.sh <npm spec> <pnpm spec> <bun spec> <hyperfine version>
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: scripts/bench-ci/setup-tools.sh <npm spec> <pnpm spec> <bun spec> <hyperfine version>" >&2
  exit 1
fi
npm_spec="$1" pnpm_spec="$2" bun_spec="$3" hyperfine_version="$4"

# npm first: installing it next to other packages would replace npm mid-command.
npm install --global --no-audit --no-fund "npm@${npm_spec}"
# bun's npm package puts its binary in place with a postinstall script, which npm 12 no longer
# runs by default (allow-scripts). Allow the two tools' own scripts, as older npm ran them, and
# nothing else in the install. Older npm ignores the setting.
npm_config_allow_scripts=bun,pnpm \
  npm install --global --no-audit --no-fund "pnpm@${pnpm_spec}" "bun@${bun_spec}"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  Linux-aarch64) target=aarch64-unknown-linux-gnu ;;
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  *)
    echo "unsupported runner: $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac
dir="${RUNNER_TEMP:?}/hyperfine"
mkdir -p "$dir"
curl -fsSL --retry 3 \
  "https://github.com/sharkdp/hyperfine/releases/download/v${hyperfine_version}/hyperfine-v${hyperfine_version}-${target}.tar.gz" \
  | tar -xz -C "$dir" --strip-components 1
echo "$dir" >>"${GITHUB_PATH:?}"
PATH="${dir}:${PATH}"

# Fail here, not in the benchmark, when a tool is installed but doesn't run.
for tool in node npm pnpm bun hyperfine; do
  if ! version="$("$tool" --version 2>&1)"; then
    echo "::error::${tool} does not run: ${version}"
    exit 1
  fi
  printf '%-10s %-12s %s\n' "$tool" "$(printf '%s\n' "$version" | head -1)" "$(command -v "$tool")"
done
