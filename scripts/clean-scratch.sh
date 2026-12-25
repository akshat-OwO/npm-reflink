#!/usr/bin/env bash
set -euo pipefail

# Safely removes scratch directories that may hold read-only Package Store entries (0444/0555)
# or hardlinks into a Package Store. Restores owner write permission on directories before
# deletion without mutating hardlinked file modes or following symlinks, and refuses dangerous
# paths such as `/`, `$HOME`, `$HOME/.npm-reflink`, system directories, and the repo root.
#
# Compatible with macOS system Bash 3.2 and GNU Bash 5.x.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT

# shellcheck source=scripts/remove-tree.sh
source "${SCRIPT_DIR}/remove-tree.sh"

usage() {
  cat <<'EOF'
Usage: scripts/clean-scratch.sh [--dry-run] [--] <path>...

Safely deletes scratch directories that may contain read-only Package Store
directories (0555), restoring directory write bits before removal without
changing modes on hardlinked files or following symlinks.

Refuses dangerous paths including `/`, `$HOME`, the OS user home,
`$HOME/.npm-reflink`, top-level system directories, and the repository root.

Options:
  -n, --dry-run   Validate and print paths that would be removed without deleting.
  -h, --help      Show this help text.
EOF
}

die() {
  printf 'clean-scratch: ERROR: %s\n' "$*" >&2
  exit 1
}

strip_trailing_slashes() {
  local p="$1"
  while [ "${#p}" -gt 1 ] && [ "${p%/}" != "$p" ]; do
    p="${p%/}"
  done
  printf '%s\n' "$p"
}

to_abs_logical() {
  local p="$1"
  p="$(strip_trailing_slashes "$p")"
  case "$p" in
    /*) printf '%s\n' "$p" ;;
    *) printf '%s/%s\n' "$(pwd -L)" "$p" ;;
  esac
}

resolve_canonical() {
  local target="$1"
  target="$(strip_trailing_slashes "$target")"
  if [ -L "$target" ]; then
    local link_dir link_target
    link_dir="$(dirname -- "$target")"
    link_target="$(readlink "$target" 2>/dev/null || true)"
    if [ -n "$link_target" ]; then
      case "$link_target" in
        /*) target="$link_target" ;;
        *) target="${link_dir}/${link_target}" ;;
      esac
    fi
  fi
  target="$(strip_trailing_slashes "$target")"
  if [ -d "$target" ]; then
    (cd "$target" 2>/dev/null && pwd -P) || printf '%s\n' "$target"
    return 0
  fi
  local dir base resolved_dir
  dir="$(dirname -- "$target")"
  base="$(basename -- "$target")"
  if [ -d "$dir" ]; then
    resolved_dir="$(cd "$dir" 2>/dev/null && pwd -P)" || resolved_dir="$dir"
  else
    resolved_dir="$dir"
  fi
  resolved_dir="$(strip_trailing_slashes "$resolved_dir")"
  if [ "$resolved_dir" = "/" ]; then
    printf '/%s\n' "$base"
  else
    printf '%s/%s\n' "$resolved_dir" "$base"
  fi
}

detect_real_home() {
  local user home=""
  user="$(id -un 2>/dev/null || true)"
  if [ -n "$user" ]; then
    if command -v getent >/dev/null 2>&1; then
      home="$(getent passwd "$user" 2>/dev/null | awk -F: 'NR == 1 { print $6 }')"
    elif [ "$(uname -s)" = "Darwin" ] && command -v dscl >/dev/null 2>&1; then
      home="$(dscl . -read "/Users/${user}" NFSHomeDirectory 2>/dev/null | awk 'NR == 1 { print $2 }')"
    fi
  fi
  printf '%s\n' "$home"
}

ENV_HOME_CANON=""
if [ -n "${HOME:-}" ]; then
  ENV_HOME_CANON="$(resolve_canonical "$HOME")"
fi
REAL_HOME_RAW="$(detect_real_home)"
REAL_HOME_CANON=""
if [ -n "$REAL_HOME_RAW" ]; then
  REAL_HOME_CANON="$(resolve_canonical "$REAL_HOME_RAW")"
fi

is_protected_path() {
  local p="$1"
  p="$(strip_trailing_slashes "$p")"
  case "$p" in
    ""|"/"|"."|".."|\
    "/bin"|"/sbin"|"/usr"|"/usr/bin"|"/usr/local"|"/etc"|"/var"|\
    "/private"|"/private/var"|"/private/tmp"|"/tmp"|"/dev"|"/dev/shm"|\
    "/proc"|"/sys"|"/Users"|"/home"|"/System"|"/Library"|"/Applications"|"/opt"|"/root")
      return 0
      ;;
  esac
  if [ "$p" = "$REPO_ROOT" ]; then
    return 0
  fi
  local home_dir
  for home_dir in "${HOME:-}" "$ENV_HOME_CANON" "$REAL_HOME_RAW" "$REAL_HOME_CANON"; do
    [ -n "$home_dir" ] || continue
    home_dir="$(strip_trailing_slashes "$home_dir")"
    if [ "$p" = "$home_dir" ]; then
      return 0
    fi
    case "$p" in
      "${home_dir}/.npm-reflink"|"${home_dir}/.npm-reflink"/*)
        return 0
        ;;
    esac
  done
  return 1
}

validate_target() {
  local raw="$1"
  [ -n "$raw" ] || die "refusing empty path"
  case "$raw" in
    "."|".."|*/.|*/..)
      die "refusing relative traversal path '${raw}'"
      ;;
  esac
  local logical canon
  logical="$(to_abs_logical "$raw")"
  canon="$(resolve_canonical "$raw")"
  if is_protected_path "$raw" || is_protected_path "$logical" || is_protected_path "$canon"; then
    die "refusing to delete protected path '${raw}' (resolved: '${canon}')"
  fi
}

DRY_RUN=0
TARGETS=()

while [ "$#" -gt 0 ]; do
  case "$1" in
    -n|--dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    --) shift; while [ "$#" -gt 0 ]; do TARGETS+=("$1"); shift; done ;;
    -*) die "unknown option '$1'" ;;
    *) TARGETS+=("$1"); shift ;;
  esac
done

if [ "${#TARGETS[@]}" -eq 0 ]; then
  usage >&2
  exit 2
fi

for target in "${TARGETS[@]}"; do
  validate_target "$target"
done

for target in "${TARGETS[@]}"; do
  if [ ! -e "$target" ] && [ ! -L "$target" ]; then
    continue
  fi
  if [ "$DRY_RUN" -eq 1 ]; then
    printf 'would remove %s\n' "$target"
    continue
  fi
  if [ -L "$target" ] || [ ! -d "$target" ]; then
    rm -f -- "$target"
  else
    remove_tree "$target"
  fi
done
