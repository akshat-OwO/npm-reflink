#!/usr/bin/env bash
set -euo pipefail

# Helper for the verify-npm-reflink skill. Builds the release binary, creates an isolated run
# directory (HOME, npm cache, npm config, Package Store), drives npm with or without the hook,
# records evidence, and cleans up. NODE_OPTIONS is only ever set on the driven command.
#
# Compatible with macOS system Bash 3.2 and GNU Bash 5.x.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../../.." && pwd)"
readonly SCRIPT_DIR REPO_ROOT
readonly MARKER=".npm-reflink-verify"
readonly LIMA_INSTANCE="npm-reflink-dev"
readonly LIMA_MARKER="${TMPDIR:-/tmp}/npm-reflink-verify-lima-started"

usage() {
  cat <<'EOF'
Usage: .agents/skills/verify-npm-reflink/scripts/verify.sh <command> [args...]

Run setup:
  launch [--run-dir DIR] [--evidence DIR] [--npm-bin DIR] [--umask MASK] [--profile release|e2e] [--no-build]
      Build target/<profile>/npm-reflink (or $CARGO_TARGET_DIR/<profile>; default: release;
      use e2e for fast functional builds without LTO), create an isolated run directory,
      write <run>/env.sh, write the hook under the isolated HOME, and print
      `READY run=<dir> ...`. --run-dir must be new or empty and sit on the filesystem under
      test. --evidence defaults to <repo>/.verify/<os>-<fs>. --umask (default 022) is applied
      to every driven command; npm and Materialization both apply it.
  doctor <run>
      Check the binary version, hook path and version, store writability, isolation, and
      clone support. Uses `npm-reflink doctor` when the binary has it, else the
      npm-reflink-fs probe test. Writes <evidence>/doctor.txt.

Driving:
  fixture <run> <fixture> <name>
      Copy scripts/e2e/fixtures/<fixture> to <run>/projects/<name> and print the path.
  drive <run> <label> [--vanilla] [--cwd DIR] -- <command...>
      Run a command in the isolated environment. Without --vanilla the command gets
      NODE_OPTIONS=--require <hook> and NPM_REFLINK_DEBUG=1. Writes
      <evidence>/<label>.{cmd,stdout,stderr,metrics} and exits with the command's status.
  tree <run> <dir> <label>
      Write the tree manifest of <dir> to <evidence>/<label>.tree.
  compare <run> <expected-label> <actual-label>
      Compare two manifests with scripts/e2e/compare-trees.cjs. Writes
      <evidence>/<actual-label>.compare.txt; exits 1 on any difference.

Teardown:
  cleanup <run>
      Delete the run directory (only if launch created it). Evidence is kept.

Lima (run on the macOS host):
  lima-up        Start npm-reflink-dev with scripts/sandbox.sh up, and remember that this
                 run started it. Refuses to touch an instance that already exists.
  lima-collect <guest-dir> <host-dir>
                 Copy a guest evidence directory to the host.
  lima-down      Delete npm-reflink-dev and its disks, only if lima-up started it.
EOF
}

log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'; }

df_used_kb() {
  sync
  df -Pk "$1" | awk 'NR == 2 { print $3 }'
}

fs_type() {
  if command -v findmnt >/dev/null 2>&1; then
    findmnt -no FSTYPE -T "$1" 2>/dev/null || echo unknown
  elif [ "$(uname -s)" = "Darwin" ]; then
    local dev
    dev="$(df -P "$1" | awk 'NR == 2 { print $1 }')"
    diskutil info "$dev" 2>/dev/null | awk -F: '/Type \(Bundle\)/ { gsub(/ /, "", $2); print $2; exit }'
  else
    echo unknown
  fi
}

require_run() {
  local run="${1:-}"
  [ -n "$run" ] || die "missing <run> directory"
  { [ -f "${run}/${MARKER}" ] && [ -f "${run}/env.sh" ]; } || die "'${run}' is not a run directory created by launch"
}

cmd_launch() {
  local run="" evidence="" npm_bin="" mask="022" profile="release" build=1
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --run-dir) run="${2:?}"; shift 2 ;;
      --evidence) evidence="${2:?}"; shift 2 ;;
      --npm-bin) npm_bin="${2:?}"; shift 2 ;;
      --umask) mask="${2:?}"; shift 2 ;;
      --profile) profile="${2:?}"; shift 2 ;;
      --no-build) build=0; shift ;;
      *) die "unknown launch option '$1'" ;;
    esac
  done

  case "$profile" in
    release|e2e) ;;
    *) die "unknown --profile '${profile}' (expected 'release' or 'e2e')" ;;
  esac

  if [ "$build" = "1" ]; then
    if [ "$profile" = "release" ]; then
      log "Building release binary"
      (cd "$REPO_ROOT" && cargo build --release -p npm-reflink-cli) >&2
    else
      log "Building ${profile} binary"
      (cd "$REPO_ROOT" && cargo build --profile "$profile" -p npm-reflink-cli) >&2
    fi
  fi
  local bin="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/${profile}/npm-reflink"
  [ -x "$bin" ] || die "no binary at ${bin}"
  # The hook records the canonical binary path; resolve symlinks (macOS /tmp) to match it.
  bin="$(cd "$(dirname "$bin")" && pwd -P)/$(basename "$bin")"

  if [ -z "$run" ]; then
    run="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-verify.XXXXXX")"
  else
    if [ -e "$run" ] && [ -n "$(ls -A "$run" 2>/dev/null)" ]; then
      die "--run-dir '${run}' exists and is not empty"
    fi
    mkdir -p "$run"
  fi
  run="$(cd "$run" && pwd -P)"
  : > "${run}/${MARKER}"
  mkdir -p "${run}/home" "${run}/npm-cache" "${run}/store" "${run}/projects"
  : > "${run}/npmrc-user"
  : > "${run}/npmrc-global"

  if [ -n "$npm_bin" ]; then
    [ -x "${npm_bin}/npm" ] || die "no npm in '${npm_bin}'"
    npm_bin="$(cd "$npm_bin" && pwd -P)"
  fi

  local fstype os
  fstype="$(fs_type "$run")"
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  if [ -z "$evidence" ]; then
    evidence="${REPO_ROOT}/.verify/${os}-${fstype:-unknown}"
  fi
  mkdir -p "$evidence" || die "cannot create evidence dir '${evidence}' (pass --evidence)"
  evidence="$(cd "$evidence" && pwd -P)"
  case "$evidence/" in
    "$run"/*) die "--evidence must be outside the run directory so cleanup keeps it" ;;
  esac

  {
    printf '# Written by verify.sh launch. Source it in a subshell; it never sets NODE_OPTIONS.\n'
    printf 'export VERIFY_RUN=%q\n' "$run"
    printf 'export VERIFY_BIN=%q\n' "$bin"
    printf 'export VERIFY_EVIDENCE=%q\n' "$evidence"
    printf 'export VERIFY_FS=%q\n' "${fstype:-unknown}"
    printf 'export HOME=%q\n' "${run}/home"
    printf 'export npm_config_cache=%q\n' "${run}/npm-cache"
    printf 'export npm_config_userconfig=%q\n' "${run}/npmrc-user"
    printf 'export npm_config_globalconfig=%q\n' "${run}/npmrc-global"
    printf 'export npm_config_update_notifier=false\n'
    printf 'export VERIFY_UMASK=%q\n' "$mask"
    printf 'umask %q\n' "$mask"
    printf 'export NPM_REFLINK_DIR=%q\n' "${run}/store"
    printf 'export PATH=%q\n' "$(dirname "$bin")${npm_bin:+:${npm_bin}}:${PATH}"
    printf 'unset NODE_OPTIONS NPM_REFLINK NPM_REFLINK_BIN NPM_REFLINK_ACTIVE_DIRS NPM_REFLINK_DEBUG\n'
    # Shell profiles (`enable`/`disable`) must resolve under the isolated HOME.
    printf 'unset ZDOTDIR XDG_CONFIG_HOME\n'
  } > "${run}/env.sh"

  local hook
  # shellcheck disable=SC1091
  hook="$(. "${run}/env.sh" && "$bin" hook path)"
  case "$hook" in
    "${run}/home/"*) ;;
    *) die "hook path '${hook}' is outside the isolated HOME" ;;
  esac
  printf 'export VERIFY_HOOK=%q\n' "$hook" >> "${run}/env.sh"

  local npm_version
  # shellcheck disable=SC1091
  npm_version="$(. "${run}/env.sh" && npm --version)"
  printf 'run=%s\nbin=%s\nprofile=%s\nversion=%s\nhook=%s\nnpm=%s\nnode=%s\nfs=%s\nplatform=%s\numask=%s\ngit=%s\n' \
    "$run" "$bin" "$profile" "$("$bin" --version)" "$hook" "$npm_version" "$(node --version)" \
    "${fstype:-unknown}" "$(uname -sm)" "$mask" \
    "$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)" \
    > "${evidence}/launch.txt"
  printf 'READY run=%s evidence=%s hook=%s bin=%s npm=%s fs=%s\n' \
    "$run" "$evidence" "$hook" "$bin" "$npm_version" "${fstype:-unknown}"
}

DOCTOR_OUT=""
DOCTOR_FAILURES=0
report() {
  printf '%-5s %-11s %s\n' "$1" "$2" "$3" | tee -a "$DOCTOR_OUT"
  if [ "$1" = "FAIL" ]; then
    DOCTOR_FAILURES=$((DOCTOR_FAILURES + 1))
  fi
}

cmd_doctor() {
  local run="${1:-}"
  require_run "$run"
  # shellcheck disable=SC1091
  . "${run}/env.sh"
  DOCTOR_OUT="${VERIFY_EVIDENCE}/doctor.txt"
  DOCTOR_FAILURES=0
  : > "$DOCTOR_OUT"

  local version hook_version recorded
  version="$("$VERIFY_BIN" --version | awk '{ print $2 }')"
  report ok binary "${VERIFY_BIN} (npm-reflink ${version}, git $(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown))"

  if [ -f "$VERIFY_HOOK" ]; then
    hook_version="$(sed -n 's|^// npm-reflink-hook-version: ||p' "$VERIFY_HOOK" | head -n 1)"
    recorded="$(sed -n 's|^const RECORDED_BIN = "\(.*\)";$|\1|p' "$VERIFY_HOOK" | head -n 1)"
    if [ "$hook_version" = "$version" ] && [ "$recorded" = "$VERIFY_BIN" ]; then
      report ok hook "${VERIFY_HOOK} (version ${hook_version}, runs ${recorded})"
    else
      report FAIL hook "${VERIFY_HOOK} has version '${hook_version}' and binary '${recorded}'"
    fi
  else
    report FAIL hook "${VERIFY_HOOK} is missing"
  fi

  mkdir -p "$NPM_REFLINK_DIR"
  if : > "${NPM_REFLINK_DIR}/.doctor-write-test" 2>/dev/null; then
    rm -f "${NPM_REFLINK_DIR}/.doctor-write-test"
    report ok store "${NPM_REFLINK_DIR} is writable"
  else
    report FAIL store "${NPM_REFLINK_DIR} is not writable"
  fi

  local cache userconfig
  cache="$(npm config get cache)"
  userconfig="$(npm config get userconfig)"
  if [ "$cache" = "${VERIFY_RUN}/npm-cache" ] && [ "$userconfig" = "${VERIFY_RUN}/npmrc-user" ] && [ "$HOME" = "${VERIFY_RUN}/home" ]; then
    report ok isolation "HOME, npm cache, and npm userconfig are inside ${VERIFY_RUN}"
  else
    report FAIL isolation "npm cache '${cache}', userconfig '${userconfig}', HOME '${HOME}' are not isolated"
  fi
  report ok npm "npm $(npm --version) at $(command -v npm), node $(node --version)"
  report ok umask "$(umask) (npm and Materialization both apply it)"

  local probe="${VERIFY_RUN}/probe" backend="copy"
  mkdir -p "$probe"
  printf 'probe\n' > "${probe}/src"
  if [ "$(uname -s)" = "Darwin" ] && cp -c "${probe}/src" "${probe}/clone" 2>/dev/null; then
    backend="clonefile"
  elif [ "$(uname -s)" = "Linux" ] && cp --reflink=always "${probe}/src" "${probe}/clone" 2>/dev/null; then
    backend="reflink"
  elif ln "${probe}/src" "${probe}/link" 2>/dev/null; then
    backend="hardlink"
  fi
  rm -rf "$probe"
  report ok filesystem "${VERIFY_FS} at ${VERIFY_RUN}: the OS supports ${backend}"

  local status=0
  if "$VERIFY_BIN" doctor --help >/dev/null 2>&1; then
    printf -- '--- npm-reflink doctor (NODE_OPTIONS loads the hook) ---\n' >> "$DOCTOR_OUT"
    (cd "${VERIFY_RUN}/projects" && NODE_OPTIONS="--require ${VERIFY_HOOK}" "$VERIFY_BIN" doctor) \
      >> "$DOCTOR_OUT" 2>&1 || status=$?
    sed -n '/^--- npm-reflink doctor/,$p' "$DOCTOR_OUT" >&2
    if [ "$status" -ne 0 ]; then
      report FAIL doctor "npm-reflink doctor exited ${status}"
    else
      report ok doctor "npm-reflink doctor passed"
    fi
  else
    printf -- '--- npm-reflink-fs probe (this binary has no doctor subcommand) ---\n' >> "$DOCTOR_OUT"
    mkdir -p "${VERIFY_RUN}/probe-suite"
    (cd "$REPO_ROOT" && NPM_REFLINK_TEST_ROOT="${VERIFY_RUN}/probe-suite" NPM_REFLINK_TEST_EXPECT="$backend" \
      cargo test -q -p npm-reflink-fs --lib fs_matrix_expected_backend -- --nocapture) \
      >> "$DOCTOR_OUT" 2>&1 || status=$?
    chmod -R u+w "${VERIFY_RUN}/probe-suite" 2>/dev/null || true
    rm -rf "${VERIFY_RUN}/probe-suite"
    if [ "$status" -ne 0 ]; then
      report FAIL clone "npm-reflink-fs probe did not pick ${backend}; see ${DOCTOR_OUT}"
    else
      report ok clone "npm-reflink-fs probe and Materialization use ${backend}"
    fi
  fi

  if [ "$DOCTOR_FAILURES" -gt 0 ]; then
    log "doctor: ${DOCTOR_FAILURES} failure(s); see ${DOCTOR_OUT}"
    return 1
  fi
  log "doctor: all checks passed (${DOCTOR_OUT})"
}

cmd_fixture() {
  local run="${1:-}" fixture="${2:-}" name="${3:-}"
  require_run "$run"
  { [ -n "$fixture" ] && [ -n "$name" ]; } || die "usage: fixture <run> <fixture> <name>"
  local src="${REPO_ROOT}/scripts/e2e/fixtures/${fixture}"
  [ -f "${src}/package.json" ] || die "no fixture '${fixture}' under scripts/e2e/fixtures"
  local dest="${run}/projects/${name}"
  [ ! -e "$dest" ] || die "'${dest}' already exists"
  cp -R "$src" "$dest"
  printf '%s\n' "$dest"
}

cmd_drive() {
  local run="${1:-}" label="${2:-}"
  require_run "$run"
  [ -n "$label" ] || die "usage: drive <run> <label> [--vanilla] [--cwd DIR] -- <command...>"
  shift 2
  local mode="hook" cwd="${run}/projects"
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --vanilla) mode="vanilla"; shift ;;
      --cwd) cwd="${2:?}"; shift 2 ;;
      --) shift; break ;;
      *) die "unknown drive option '$1' (put the command after --)" ;;
    esac
  done
  [ "$#" -gt 0 ] || die "drive needs a command after --"
  # shellcheck disable=SC1091
  . "${run}/env.sh"
  local prefix="${VERIFY_EVIDENCE}/${label}"
  mkdir -p "$(dirname "$prefix")"
  {
    printf 'mode=%s\ncwd=%s\ncommand=' "$mode" "$cwd"
    printf '%q ' "$@"
    printf '\n'
  } > "${prefix}.cmd"

  local before after start end status=0
  before="$(df_used_kb "$run")"
  start="$(now_ms)"
  if [ "$mode" = "hook" ]; then
    (cd "$cwd" && NODE_OPTIONS="--require ${VERIFY_HOOK}" NPM_REFLINK_DEBUG=1 "$@") \
      > "${prefix}.stdout" 2> "${prefix}.stderr" || status=$?
  else
    (cd "$cwd" && "$@") > "${prefix}.stdout" 2> "${prefix}.stderr" || status=$?
  fi
  end="$(now_ms)"
  after="$(df_used_kb "$run")"
  local du_kb fast
  du_kb="$( { du -sk "${cwd}/node_modules" 2>/dev/null || true; } | awk '{ print $1 }')"
  fast="$(sed -n 's/.*fast-path status=\([a-z_]*\).*/\1/p' "${prefix}.stderr" | head -n 1)"
  printf 'exit=%s\nms=%s\ndf_delta_kb=%s\ndu_kb=%s\nfast_path=%s\n' \
    "$status" "$((end - start))" "$((after - before))" "${du_kb:-0}" "${fast:--}" > "${prefix}.metrics"
  printf '%s mode=%s exit=%s ms=%s df_delta_kb=%s du_kb=%s fast_path=%s\n' \
    "$label" "$mode" "$status" "$((end - start))" "$((after - before))" "${du_kb:-0}" "${fast:--}"
  return "$status"
}

cmd_tree() {
  local run="${1:-}" dir="${2:-}" label="${3:-}"
  require_run "$run"
  { [ -d "$dir" ] && [ -n "$label" ]; } || die "usage: tree <run> <dir> <label>"
  # shellcheck disable=SC1091
  . "${run}/env.sh"
  node "${REPO_ROOT}/scripts/e2e/tree-manifest.cjs" "$dir" > "${VERIFY_EVIDENCE}/${label}.tree"
  printf '%s\n' "${VERIFY_EVIDENCE}/${label}.tree"
}

cmd_compare() {
  local run="${1:-}" a="${2:-}" b="${3:-}"
  require_run "$run"
  { [ -n "$a" ] && [ -n "$b" ]; } || die "usage: compare <run> <expected-label> <actual-label>"
  # shellcheck disable=SC1091
  . "${run}/env.sh"
  local status=0
  node "${REPO_ROOT}/scripts/e2e/compare-trees.cjs" "${VERIFY_EVIDENCE}/${a}.tree" "${VERIFY_EVIDENCE}/${b}.tree" \
    > "${VERIFY_EVIDENCE}/${b}.compare.txt" || status=$?
  printf '%s vs %s: %s\n' "$b" "$a" "$(tail -n 1 "${VERIFY_EVIDENCE}/${b}.compare.txt")"
  return "$status"
}

cmd_cleanup() {
  local run="${1:-}"
  require_run "$run"
  "${REPO_ROOT}/scripts/clean-scratch.sh" "$run"
  log "Removed ${run}"
}

# Disks `scripts/sandbox.sh` attaches to the instance; `sandbox.sh down` deletes them by name.
readonly LIMA_DISKS="npm-reflink-dev-btrfs npm-reflink-dev-xfs npm-reflink-dev-ext4"

lima_exists() {
  local list
  list="$(limactl list -q)" || die "cannot list Lima instances; refusing to guess whether ${LIMA_INSTANCE} exists"
  printf '%s\n' "$list" | grep -Fxq "$LIMA_INSTANCE"
}

# Prints the sandbox disks that exist. Fails, rather than printing nothing, when Lima cannot list
# its disks, so a transient error never reads as "no disks".
lima_existing_disks() {
  local list disk
  list="$(limactl disk list)" || return 1
  for disk in $LIMA_DISKS; do
    if printf '%s\n' "$list" | awk 'NR > 1 { print $1 }' | grep -Fxq "$disk"; then
      printf '%s ' "$disk"
    fi
  done
}

# Identity of a directory: its inode and path, so a resource recreated under the same name is not
# mistaken for the one this run created.
dir_identity() {
  [ -n "$1" ] && [ -d "$1" ] || return 1
  # GNU stat first: BSD `stat -c` fails, while GNU `stat -f` would describe the filesystem.
  printf '%s %s\n' "$(stat -c %i "$1" 2>/dev/null || stat -f %i "$1")" "$1"
}

# Whether the VM under the name is the one this lima-up created: lima-up passes a random owner
# token to `sandbox.sh up` before the VM exists, and Lima stores it in the instance's lima.yaml. A
# VM that held the name before, or took it during startup, lacks it. `limactl clone` copies
# lima.yaml, so once startup succeeds lima-up also records the directory identity, which a clone
# put back under the name does not share. After a failed startup only the token is on record.
lima_owned() {
  local token dir recorded
  token="$(marker_get owner)"
  [ -n "$token" ] || return 1
  dir="$(limactl list --format '{{.Dir}}' "$LIMA_INSTANCE" 2>/dev/null)" || return 1
  [ -n "$dir" ] && [ -f "${dir}/lima.yaml" ] || return 1
  grep -Fxq "  ownerToken: \"${token}\"" "${dir}/lima.yaml" || return 1
  recorded="$(marker_get instance)"
  [ -z "$recorded" ] || [ "$(dir_identity "$dir")" = "$recorded" ]
}

# disk_identity <inventory> <name>: identity of disk <name> in a `limactl disk list --json`
# inventory, or failure when the inventory does not list it.
disk_identity() {
  local line
  line="$(printf '%s\n' "$1" | grep -F "\"name\":\"$2\"")" || return 1
  dir_identity "$(printf '%s\n' "$line" | sed -n 's/.*"dir":"\([^"]*\)".*/\1/p')"
}

# The marker records exactly what this lima-up created, as it creates it: one `disk=<name>
# <identity>` line per disk, then `owner=<token>` before the VM is created, `instance=<identity>`
# once it is up, and `state=ready`. lima-down deletes only the disks whose identity still matches
# and the VM that carries the token (and, when recorded, the identity).
marker_get() {
  sed -n "s/^$1=//p" "$LIMA_MARKER"
}

# Stops a failed lima-up. The marker keeps the disks this run created and its owner token, so
# lima-down removes exactly those and the VM carrying the token, and leaves anything else.
lima_up_failed() {
  die "$1; run 'lima-down' to remove what this lima-up created"
}

cmd_lima_up() {
  command -v limactl >/dev/null 2>&1 || die "limactl is not installed"
  if [ -f "$LIMA_MARKER" ]; then
    if [ "$(marker_get state)" != ready ]; then
      die "an earlier lima-up did not finish; run 'lima-down' to remove what it created, then retry"
    fi
    if lima_exists && lima_owned; then
      log "${LIMA_INSTANCE} was started by an earlier lima-up; reusing it"
      return 0
    fi
    # The VM is gone or no longer this run's. Keep the marker: it still records the disks this run
    # created, and lima-down needs it to remove them.
    die "${LIMA_INSTANCE} from an earlier lima-up is gone or was replaced; run 'lima-down' to remove what that run created, then retry"
  fi
  if lima_exists; then
    die "Lima instance '${LIMA_INSTANCE}' already exists and this skill did not start it; ask the user before driving or deleting it"
  fi
  local disks disk identity size format
  disks="$(lima_existing_disks)" || die "cannot list Lima disks; refusing to guess which disks exist"
  if [ -n "$disks" ]; then
    die "Lima disks already exist (${disks% }) and this skill did not create them; ask the user before reusing or deleting them"
  fi
  # Create the disks here, with sandbox.sh's own size and format, so each is recorded the moment
  # it exists; `sandbox.sh up` then reuses them.
  size="$(sed -n 's/^readonly DISK_SIZE="\(.*\)"$/\1/p' "${REPO_ROOT}/scripts/sandbox.sh")"
  format="$(sed -n 's/^readonly DISK_FORMAT="\(.*\)"$/\1/p' "${REPO_ROOT}/scripts/sandbox.sh")"
  { [ -n "$size" ] && [ -n "$format" ]; } || die "cannot read DISK_SIZE and DISK_FORMAT from scripts/sandbox.sh"
  printf 'state=starting\n' > "$LIMA_MARKER"
  for disk in $LIMA_DISKS; do
    limactl disk create "$disk" --size "$size" --format "$format" || lima_up_failed "creating Lima disk ${disk} failed"
    identity="$(disk_identity "$(limactl disk list --json)" "$disk")" \
      || lima_up_failed "cannot read the identity of Lima disk ${disk}"
    printf 'disk=%s %s\n' "$disk" "$identity" >> "$LIMA_MARKER"
  done
  local token
  token="$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')"
  [ "${#token}" = 32 ] || lima_up_failed "cannot generate an owner token"
  printf 'owner=%s\n' "$token" >> "$LIMA_MARKER"
  NPM_REFLINK_SANDBOX_OWNER="$token" "${REPO_ROOT}/scripts/sandbox.sh" up || lima_up_failed "sandbox.sh up failed"
  lima_owned \
    || lima_up_failed "${LIMA_INSTANCE} does not carry this run's owner token (sandbox.sh reused it, or another process replaced it); lima-down will leave it"
  identity="$(dir_identity "$(limactl list --format '{{.Dir}}' "$LIMA_INSTANCE" 2>/dev/null)")" \
    || lima_up_failed "cannot read the identity of ${LIMA_INSTANCE}"
  printf 'instance=%s\n' "$identity" >> "$LIMA_MARKER"
  lima_owned || lima_up_failed "${LIMA_INSTANCE} changed while lima-up recorded it; lima-down will leave it"
  sed -i.bak 's/^state=starting$/state=ready/' "$LIMA_MARKER" && rm -f "${LIMA_MARKER}.bak"
  log "Started ${LIMA_INSTANCE} and its disks; lima-down will delete them"
}

cmd_lima_collect() {
  local guest="${1:-}" host="${2:-}"
  { [ -n "$guest" ] && [ -n "$host" ]; } || die "usage: lima-collect <guest-dir> <host-dir>"
  mkdir -p "$host"
  limactl shell "$LIMA_INSTANCE" tar -C "$guest" -cf - . | tar -xf - -C "$host"
  log "Copied ${LIMA_INSTANCE}:${guest} to ${host}"
}

cmd_lima_down() {
  if [ ! -f "$LIMA_MARKER" ]; then
    log "lima-up did not start ${LIMA_INSTANCE}; leaving it alone"
    return 0
  fi
  # Any failure below keeps the marker, so lima-down can be re-run; deleted resources are skipped.
  local inventory name identity kept=0
  if lima_exists; then
    if lima_owned; then
      limactl stop "$LIMA_INSTANCE" >/dev/null 2>&1 || true
      limactl delete --force "$LIMA_INSTANCE" || die "cannot delete ${LIMA_INSTANCE}; keeping the marker so lima-down can retry"
      log "Deleted ${LIMA_INSTANCE}"
    else
      log "${LIMA_INSTANCE} is not the VM this lima-up created (no owner token, or a clone or replacement); leaving it alone"
      kept=1
    fi
  fi
  inventory="$(limactl disk list --json)" || die "cannot list Lima disks; keeping the marker so lima-down can retry"
  while read -r name identity; do
    [ -n "$name" ] || continue
    if [ "$(disk_identity "$inventory" "$name")" = "$identity" ]; then
      limactl disk delete "$name" || die "cannot delete Lima disk ${name}; keeping the marker so lima-down can retry"
      log "Deleted Lima disk ${name}"
    elif printf '%s\n' "$inventory" | grep -Fq "\"name\":\"${name}\""; then
      log "Lima disk ${name} was replaced since lima-up; leaving it alone"
      kept=1
    fi
  done <<< "$(marker_get disk)"
  rm -f "$LIMA_MARKER"
  if [ "$kept" != 0 ]; then
    log "Left resources this run did not record; ask the user before deleting them"
  fi
}

main() {
  local sub="${1:-}"
  [ "$#" -gt 0 ] && shift
  case "$sub" in
    launch) cmd_launch "$@" ;;
    doctor) cmd_doctor "$@" ;;
    fixture) cmd_fixture "$@" ;;
    drive) cmd_drive "$@" ;;
    tree) cmd_tree "$@" ;;
    compare) cmd_compare "$@" ;;
    cleanup) cmd_cleanup "$@" ;;
    lima-up) cmd_lima_up "$@" ;;
    lima-collect) cmd_lima_collect "$@" ;;
    lima-down) cmd_lima_down "$@" ;;
    -h|--help) usage ;;
    *) usage >&2; exit 2 ;;
  esac
}

main "$@"
