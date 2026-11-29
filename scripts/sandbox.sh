#!/usr/bin/env bash
set -euo pipefail

# Manage the dedicated Lima sandbox VM (npm-reflink-dev) and its three extra
# filesystem disks (btrfs, xfs, ext4). This script only ever creates, starts,
# tests, stops, or deletes the fixed instance and disks declared below.

readonly INSTANCE_NAME="npm-reflink-dev"
readonly DISK_SIZE="8GiB"
readonly DISK_FORMAT="raw"
readonly DISKS=(
  "npm-reflink-dev-btrfs"
  "npm-reflink-dev-xfs"
  "npm-reflink-dev-ext4"
)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
readonly SCRIPT_DIR REPO_ROOT
readonly TEMPLATE_PATH="${REPO_ROOT}/sandbox/lima/npm-reflink.yaml"

usage() {
  cat <<'EOF'
Usage: scripts/sandbox.sh <command> [args...]

Commands:
  up                Create the 3 extra Lima disks (btrfs, xfs, ext4) if missing
                    and start the npm-reflink-dev Lima instance.
  shell [-- cmd...] Open a login shell in /workspace inside npm-reflink-dev, or
                    run a command with the provisioned toolchain on PATH.
  test              Run `cargo test --workspace` and the npm-reflink-fs matrix
                    on /mnt/btrfs (reflink), /mnt/xfs (reflink), and /mnt/ext4
                    (hardlink), including cross-device EXDEV fallback checks.
  down              Stop and delete npm-reflink-dev and its three extra disks.
  -h, --help        Show this help text.
EOF
}

require_limactl() {
  if ! command -v limactl >/dev/null 2>&1; then
    echo "ERROR: limactl is required but was not found on PATH." >&2
    exit 1
  fi
}

instance_exists() {
  limactl list -q 2>/dev/null | grep -Fxq "$INSTANCE_NAME"
}

instance_status() {
  limactl list --format '{{.Status}}' "$INSTANCE_NAME" 2>/dev/null | head -n 1
}

disk_exists() {
  local disk="$1"
  limactl disk list 2>/dev/null | awk 'NR > 1 {print $1}' | grep -Fxq "$disk"
}

# Host directory mounted at /workspace in the existing instance.
instance_repo_dir() {
  { limactl list "$INSTANCE_NAME" \
    --format '{{range .Config.Mounts}}{{.Location}}|{{.MountPoint}}{{"\n"}}{{end}}' \
    2>/dev/null || true; } | awk -F'|' '$2 == "/workspace" { print $1; exit }'
}

# The instance keeps the mount from the checkout that created it. Refuse to use
# it from another clone or git worktree, which would test the wrong code.
require_matching_checkout() {
  local mounted
  mounted="$(instance_repo_dir)"
  if [ -z "$mounted" ]; then
    echo "ERROR: cannot determine which checkout '${INSTANCE_NAME}' mounts at /workspace." >&2
    exit 1
  fi
  if [ "$(cd "$mounted" 2>/dev/null && pwd -P)" != "$(cd "$REPO_ROOT" && pwd -P)" ]; then
    echo "ERROR: '${INSTANCE_NAME}' mounts '${mounted}', not this checkout '${REPO_ROOT}'." >&2
    echo "       Run 'scripts/sandbox.sh down', then 'up' from this checkout." >&2
    exit 1
  fi
}

require_running_instance() {
  if ! instance_exists; then
    echo "ERROR: Lima instance '${INSTANCE_NAME}' does not exist. Run 'scripts/sandbox.sh up' first." >&2
    exit 1
  fi
  require_matching_checkout
  local status
  status="$(instance_status)"
  if [ "$status" != "Running" ]; then
    echo "ERROR: Lima instance '${INSTANCE_NAME}' is '${status}' (expected Running). Run 'scripts/sandbox.sh up'." >&2
    exit 1
  fi
}

cmd_up() {
  require_limactl

  if [ ! -f "$TEMPLATE_PATH" ]; then
    echo "ERROR: Lima template not found at ${TEMPLATE_PATH}" >&2
    exit 1
  fi

  local disk
  for disk in "${DISKS[@]}"; do
    if disk_exists "$disk"; then
      echo "Disk '${disk}' already exists; reusing."
    else
      echo "Creating Lima disk '${disk}' (${DISK_SIZE}, ${DISK_FORMAT})..."
      limactl disk create "$disk" --size "$DISK_SIZE" --format "$DISK_FORMAT"
    fi
  done

  if instance_exists; then
    require_matching_checkout
    local status
    status="$(instance_status)"
    if [ "$status" = "Running" ]; then
      echo "Lima instance '${INSTANCE_NAME}' is already running."
    else
      echo "Starting existing Lima instance '${INSTANCE_NAME}'..."
      limactl start --yes "$INSTANCE_NAME"
    fi
  else
    echo "Creating Lima instance '${INSTANCE_NAME}'..."
    limactl create --yes \
      --name="$INSTANCE_NAME" \
      --param "repoDir=${REPO_ROOT}" \
      "$TEMPLATE_PATH"
    # verify.sh claims the VM on this line, by the inode of the directory create just made, so a
    # replacement created under the same name before startup is never mistaken for it.
    local dir inode
    dir="$(limactl list --format '{{.Dir}}' "$INSTANCE_NAME")"
    inode="$(stat -c %i "$dir" 2>/dev/null || stat -f %i "$dir")"
    echo "Created Lima instance '${INSTANCE_NAME}' (inode ${inode} at ${dir})."
    limactl start --yes "$INSTANCE_NAME"
  fi

  echo ""
  echo "Sandbox '${INSTANCE_NAME}' is ready:"
  limactl shell --workdir /workspace "$INSTANCE_NAME" bash -l <<'EOF'
set -euo pipefail
. "$HOME/.config/npm-reflink/env.sh"
df -hT /mnt/btrfs /mnt/xfs /mnt/ext4
printf 'rustc=%s  node=%s  npm10=%s  npm11=%s  npm-latest=%s  pnpm=%s  bun=%s  hyperfine=%s\n' \
  "$(rustc --version | awk '{print $2}')" \
  "$(node --version)" \
  "$(npm-10 --version)" \
  "$(npm-11 --version)" \
  "$(npm-latest --version)" \
  "$(pnpm --version)" \
  "$(bun --version)" \
  "$(hyperfine --version | awk '{print $2}')"
EOF
}

cmd_shell() {
  require_limactl
  require_running_instance

  if [ "${1:-}" = "--" ]; then
    shift
  fi

  if [ "$#" -eq 0 ]; then
    exec limactl shell --workdir /workspace "$INSTANCE_NAME" bash -l
  else
    # shellcheck disable=SC2016
    exec limactl shell --workdir /workspace "$INSTANCE_NAME" bash -lc '
      [ -f "$HOME/.config/npm-reflink/env.sh" ] && . "$HOME/.config/npm-reflink/env.sh"
      exec "$@"
    ' _ "$@"
  fi
}

cmd_test() {
  require_limactl
  require_running_instance

  limactl shell --workdir /workspace "$INSTANCE_NAME" bash -l <<'EOF'
set -euo pipefail
. "$HOME/.config/npm-reflink/env.sh"

echo "==> Verifying filesystem mounts"
df -hT /mnt/btrfs /mnt/xfs /mnt/ext4
[ "$(findmnt -no FSTYPE /mnt/btrfs)" = "btrfs" ]
[ "$(findmnt -no FSTYPE /mnt/xfs)" = "xfs" ]
[ "$(findmnt -no FSTYPE /mnt/ext4)" = "ext4" ]

echo "==> Running cargo test --workspace (CARGO_TARGET_DIR=$CARGO_TARGET_DIR)"
PATH="${NPM_REFLINK_NPMLATEST_BIN}:${PATH}" \
  NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1 \
  cargo test --workspace

cleanup_fs_dirs() {
  rm -rf /mnt/btrfs/fs-test /mnt/btrfs/fs-test-xdev \
         /mnt/xfs/fs-test /mnt/xfs/fs-test-xdev \
         /mnt/ext4/fs-test /mnt/ext4/fs-test-xdev
}
trap cleanup_fs_dirs EXIT
cleanup_fs_dirs

run_fs_matrix() {
  local fs_name="$1"
  local root_dir="$2"
  local xdev_dir="$3"
  local expect_backend="$4"

  mkdir -p "$root_dir" "$xdev_dir"
  echo "==> Running npm-reflink-fs matrix on ${fs_name} (root=${root_dir}, xdev=${xdev_dir}, expect=${expect_backend})"
  NPM_REFLINK_TEST_ROOT="$root_dir" \
  NPM_REFLINK_TEST_XDEV_ROOT="$xdev_dir" \
  NPM_REFLINK_TEST_EXPECT="$expect_backend" \
    cargo test -p npm-reflink-fs -- --nocapture
}

run_fs_matrix "btrfs" "/mnt/btrfs/fs-test" "/mnt/ext4/fs-test-xdev"  "reflink"
run_fs_matrix "xfs"   "/mnt/xfs/fs-test"   "/mnt/ext4/fs-test-xdev"  "reflink"
run_fs_matrix "ext4"  "/mnt/ext4/fs-test"  "/mnt/btrfs/fs-test-xdev" "hardlink"

echo "==> All Linux workspace and filesystem matrix tests passed."
EOF
}

cmd_down() {
  require_limactl

  if instance_exists; then
    local status
    status="$(instance_status)"
    if [ "$status" = "Running" ]; then
      echo "Stopping Lima instance '${INSTANCE_NAME}'..."
      limactl stop "$INSTANCE_NAME" || true
    fi
    echo "Deleting Lima instance '${INSTANCE_NAME}'..."
    limactl delete --force "$INSTANCE_NAME"
  else
    echo "Lima instance '${INSTANCE_NAME}' does not exist; skipping."
  fi

  local disk
  for disk in "${DISKS[@]}"; do
    if disk_exists "$disk"; then
      echo "Deleting Lima disk '${disk}'..."
      limactl disk delete "$disk"
    else
      echo "Lima disk '${disk}' does not exist; skipping."
    fi
  done

  echo "Sandbox '${INSTANCE_NAME}' and its disks have been removed."
}

main() {
  local subcmd="${1:-}"
  case "$subcmd" in
    up)
      shift
      cmd_up "$@"
      ;;
    shell)
      shift
      cmd_shell "$@"
      ;;
    test)
      shift
      cmd_test "$@"
      ;;
    down)
      shift
      cmd_down "$@"
      ;;
    -h|--help|"")
      usage
      if [ -z "$subcmd" ]; then
        exit 1
      fi
      ;;
    *)
      echo "ERROR: unknown subcommand '${subcmd}'" >&2
      usage >&2
      exit 1
      ;;
  esac
}

main "$@"
