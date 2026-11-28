#!/usr/bin/env bash
set -euo pipefail

# Installs one npm version into its own prefix for parity runs, without reading or writing the
# user's npm config, cache, or global prefix. Prints the prefix's bin directory.
#
# Usage: scripts/e2e/install-npm.sh <version> <prefix>
#   scripts/e2e/install-npm.sh 10 /tmp/npm-10   # then: scripts/e2e/parity.sh --npm-bin /tmp/npm-10/bin

if [ "$#" -ne 2 ]; then
  echo "Usage: scripts/e2e/install-npm.sh <version> <prefix>" >&2
  exit 2
fi

version="$1"
prefix="$2"
mkdir -p "$prefix"
prefix="$(cd "$prefix" && pwd -P)"

scratch="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-install-npm.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
mkdir -p "${scratch}/home"
: > "${scratch}/npmrc"
: > "${scratch}/npmrc-global"

env -u NODE_OPTIONS \
  HOME="${scratch}/home" \
  npm_config_cache="${scratch}/cache" \
  npm_config_userconfig="${scratch}/npmrc" \
  npm_config_globalconfig="${scratch}/npmrc-global" \
  npm_config_update_notifier=false \
  npm install --global --prefix "$prefix" --no-audit --no-fund "npm@${version}" >&2

"${prefix}/bin/npm" --version >&2
printf '%s\n' "${prefix}/bin"
