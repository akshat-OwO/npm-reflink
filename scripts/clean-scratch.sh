#!/usr/bin/env bash
set -euo pipefail

# Safely removes scratch directories that may hold read-only Package Store entries (0444/0555)
# or hardlinks into a Package Store. Restores owner write permission on directories before
# deletion without mutating hardlinked file modes or following symlinks, and refuses dangerous
# paths such as `/`, `$HOME`, `$HOME/.npm-reflink`, system directories, and the repo root.
#
# Compatible with macOS system Bash 3.2 and GNU Bash 5.x.

SCRIPT_DIR="$(cd -P -- "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -P -- "${SCRIPT_DIR}/.." && pwd -P)"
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

to_abs_physical() {
  local p="$1"
  p="$(strip_trailing_slashes "$p")"
  case "$p" in
    /*) printf '%s\n' "$p" ;;
    *) printf '%s/%s\n' "$(pwd -P)" "$p" ;;
  esac
}

# Physically resolves a path using `cd -P` (never logical `cd`), following symlink chains.
# Returns non-zero if an existing path or its existing parent cannot be resolved.
resolve_physical() {
  local target="$1" hops=0 dir base resolved_dir link_target
  target="$(strip_trailing_slashes "$target")"

  while [ -L "$target" ]; do
    hops=$((hops + 1))
    [ "$hops" -le 40 ] || return 1
    dir="$(dirname -- "$target")"
    link_target="$(readlink "$target")" || return 1
    case "$link_target" in
      /*) target="$link_target" ;;
      *)
        if [ -d "$dir" ]; then
          resolved_dir="$(cd -P -- "$dir" 2>/dev/null && pwd -P)" || return 1
          target="${resolved_dir}/${link_target}"
        else
          target="${dir}/${link_target}"
        fi
        ;;
    esac
    target="$(strip_trailing_slashes "$target")"
  done

  if [ -d "$target" ]; then
    (cd -P -- "$target" 2>/dev/null && pwd -P) || return 1
    return 0
  fi

  dir="$(dirname -- "$target")"
  base="$(basename -- "$target")"
  if [ -d "$dir" ]; then
    resolved_dir="$(cd -P -- "$dir" 2>/dev/null && pwd -P)" || return 1
  elif [ -e "$target" ] || [ -L "$target" ]; then
    return 1
  else
    resolved_dir="$(to_abs_physical "$dir")"
  fi
  resolved_dir="$(strip_trailing_slashes "$resolved_dir")"
  if [ "$resolved_dir" = "/" ]; then
    printf '/%s\n' "$base"
  else
    printf '%s/%s\n' "$resolved_dir" "$base"
  fi
}

# Resolves the parent directory physically without following a symlink at the final path component.
resolve_parent_plus_leaf() {
  local target="$1" dir base resolved_dir
  target="$(strip_trailing_slashes "$target")"
  if [ "$target" = "/" ]; then
    printf '/\n'
    return 0
  fi
  dir="$(dirname -- "$target")"
  base="$(basename -- "$target")"
  if [ -d "$dir" ]; then
    resolved_dir="$(cd -P -- "$dir" 2>/dev/null && pwd -P)" || return 1
  elif [ -e "$target" ] || [ -L "$target" ]; then
    return 1
  else
    resolved_dir="$(to_abs_physical "$dir")"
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

PROTECTED_HOMES=()
PROTECTED_STORES=()

register_home_protection() {
  local h="$1" canon="" store_raw="" store_canon=""
  [ -n "$h" ] || return 0
  h="$(strip_trailing_slashes "$h")"
  PROTECTED_HOMES+=("$h")
  store_raw="${h}/.npm-reflink"
  PROTECTED_STORES+=("$store_raw")
  if canon="$(resolve_physical "$h" 2>/dev/null)" && [ -n "$canon" ]; then
    PROTECTED_HOMES+=("$canon")
    PROTECTED_STORES+=("${canon}/.npm-reflink")
    if store_canon="$(resolve_physical "${canon}/.npm-reflink" 2>/dev/null)" && [ -n "$store_canon" ]; then
      PROTECTED_STORES+=("$store_canon")
    fi
  fi
  if store_canon="$(resolve_physical "$store_raw" 2>/dev/null)" && [ -n "$store_canon" ]; then
    PROTECTED_STORES+=("$store_canon")
  fi
}

register_home_protection "${HOME:-}"
register_home_protection "$(detect_real_home)"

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
  local home_dir store_dir
  for home_dir in ${PROTECTED_HOMES[@]+"${PROTECTED_HOMES[@]}"}; do
    [ -n "$home_dir" ] || continue
    if [ "$p" = "$home_dir" ]; then
      return 0
    fi
  done
  for store_dir in ${PROTECTED_STORES[@]+"${PROTECTED_STORES[@]}"}; do
    [ -n "$store_dir" ] || continue
    case "$p" in
      "$store_dir"|"$store_dir"/*)
        return 0
        ;;
    esac
  done
  return 1
}

validate_target() {
  local raw="$1" trimmed
  [ -n "$raw" ] || die "refusing empty path"
  trimmed="$(strip_trailing_slashes "$raw")"
  case "/${trimmed}/" in
    */../*)
      die "refusing relative traversal path '${raw}'"
      ;;
  esac
  case "$trimmed" in
    "."|*/.)
      die "refusing relative traversal path '${raw}'"
      ;;
  esac
  local logical parent_leaf canon
  logical="$(to_abs_physical "$raw")"
  if ! parent_leaf="$(resolve_parent_plus_leaf "$raw")"; then
    die "refusing path '${raw}' whose parent cannot be physically resolved"
  fi
  if ! canon="$(resolve_physical "$raw")"; then
    die "refusing path '${raw}' that cannot be physically resolved"
  fi
  if is_protected_path "$raw" \
    || is_protected_path "$logical" \
    || is_protected_path "$parent_leaf" \
    || is_protected_path "$canon"; then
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
