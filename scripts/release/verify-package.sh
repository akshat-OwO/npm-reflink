#!/usr/bin/env bash
set -euo pipefail

# Installs a packed npm-reflink tarball with `npm i -g` into a throwaway prefix and checks what a
# user gets: `npm-reflink --version`, `npm-reflink doctor`, and that `npm-reflink enable` records
# the native binary (vendor/<target>/npm-reflink), not the Node launcher, as the hook's binary.
# With --archives it also runs install.sh against those archives through a file:// URL.
#
# Usage: scripts/release/verify-package.sh --tarball TGZ --version VERSION [--archives DIR]
#                                          [--work-dir DIR]
#
# Everything runs under a temporary HOME, npm cache, and npm config inside the work directory
# (default: a new temp directory, deleted on exit), so the real ~/.npm-reflink, shell profiles,
# and npm configuration are never read or written.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

die() {
  printf 'verify-package: FAIL: %s\n' "$*" >&2
  exit 1
}
step() { printf '\n==> %s\n' "$*"; }

tarball=""
version=""
archives=""
work=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --tarball) tarball="${2:-}"; shift 2 ;;
    --version) version="${2:-}"; shift 2 ;;
    --archives) archives="${2:-}"; shift 2 ;;
    --work-dir) work="${2:-}"; shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -f "$tarball" ] || die "missing --tarball"
[ -n "$version" ] || die "missing --version"
# Resolve caller-relative paths before changing into the work directory.
tarball="$(cd "$(dirname "$tarball")" && pwd)/$(basename "$tarball")"
if [ -n "$archives" ]; then
  [ -d "$archives" ] || die "--archives is not a directory: $archives"
  archives="$(cd "$archives" && pwd)"
fi

if [ -z "$work" ]; then
  work="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-verify-package.XXXXXX")"
  trap 'rm -rf "$work"' EXIT
else
  mkdir -p "$work"
  [ -z "$(ls -A "$work")" ] || die "--work-dir must be new or empty: $work"
fi
work="$(cd "$work" && pwd -P)"

prefix="${work}/prefix"
mkdir -p "${work}/home" "${work}/npm-cache" "$prefix"
: >"${work}/npmrc-user"
: >"${work}/npmrc-global"
export HOME="${work}/home"
export NPM_REFLINK_DIR="${HOME}/.npm-reflink"
export npm_config_cache="${work}/npm-cache"
export npm_config_userconfig="${work}/npmrc-user"
export npm_config_globalconfig="${work}/npmrc-global"
export SHELL=/bin/bash
unset NODE_OPTIONS ZDOTDIR XDG_CONFIG_HOME NPM_REFLINK_BIN NPM_REFLINK NPM_REFLINK_DEBUG
cd "$work"

step "npm install --global --prefix ${prefix} $(basename "$tarball")"
npm install --global --prefix "$prefix" --no-audit --no-fund "$tarball"
bin="${prefix}/bin/npm-reflink"
[ -x "$bin" ] || die "npm did not link ${bin}"
ls -l "$bin"

step "npm-reflink --version"
got="$("$bin" --version)"
printf '%s\n' "$got"
[ "$got" = "npm-reflink ${version}" ] || die "expected 'npm-reflink ${version}', got '${got}'"

step "npm-reflink doctor (before enable)"
"$bin" doctor || die "doctor reported a problem"

step "npm-reflink enable --shell bash"
"$bin" enable --shell bash
hook="${HOME}/.npm-reflink/hook.cjs"
[ -f "$hook" ] || die "enable did not write ${hook}"
# hook.cjs is a loader; the hook itself is the main module it names, next to it.
main="$(sed -n 's/^const MAIN_MODULE = "\(.*\)";$/\1/p' "$hook")"
[ -n "$main" ] && [ -f "${HOME}/.npm-reflink/${main}" ] || die "${hook} names no main module next to it"
recorded="$(sed -n 's/^const RECORDED_BIN = "\(.*\)";$/\1/p' "${HOME}/.npm-reflink/${main}")"
printf 'hook records: %s\n' "$recorded"
case "$recorded" in
  "${prefix}"/*/node_modules/npm-reflink/vendor/*/npm-reflink) ;;
  *) die "hook records '${recorded}', expected ${prefix}/.../node_modules/npm-reflink/vendor/<target>/npm-reflink" ;;
esac
[ -x "$recorded" ] || die "recorded binary ${recorded} is not executable"
# The launcher is a `#!/usr/bin/env node` script; the native binary is Mach-O or ELF.
[ "$(head -c 2 "$recorded")" != "#!" ] || die "recorded binary ${recorded} is a script"
[ "$("$recorded" --version)" = "npm-reflink ${version}" ] || die "recorded binary reports another version"
# Fault points and test delays exist only in debug builds (docs/worker-protocol.md, "Test hooks").
if grep -aq "NPM_REFLINK_TEST_" "$recorded"; then
  die "recorded binary reads NPM_REFLINK_TEST_* variables, so a test hook reached a release build"
fi

step "npm-reflink doctor (after enable)"
doctor="$("$bin" doctor)" || { printf '%s\n' "$doctor"; die "doctor reported a problem"; }
printf '%s\n' "$doctor"
grep -Fq "npm-reflink ${version} (" <<<"$doctor" || die "doctor does not report version ${version}"
grep -Fq ", hook ${version}" <<<"$doctor" || die "doctor does not report hook ${version}"

if [ -n "$archives" ]; then
  step "install.sh from file://${archives}"
  install_dir="${work}/install-sh-bin"
  NPM_REFLINK_DOWNLOAD_URL="file://${archives}" NPM_REFLINK_INSTALL_DIR="$install_dir" \
    sh "${REPO_ROOT}/install.sh"
  got="$("${install_dir}/npm-reflink" --version)"
  printf '%s\n' "$got"
  [ "$got" = "npm-reflink ${version}" ] || die "install.sh binary reports '${got}'"
fi

printf '\nverify-package: OK (%s)\n' "$version"
