#!/usr/bin/env bash
set -euo pipefail

fs=${1:?expected btrfs, xfs or ext4}
work=$(mktemp -d "${RUNNER_TEMP}/fs-${fs}.XXXXXX")
main="$work/main"
xdev="$work/xdev"

cleanup() {
  local status=$? dir
  for dir in "$xdev" "$main"; do
    if mountpoint -q "$dir"; then
      sudo umount "$dir" || status=1
    fi
  done
  rm -f "$work/main.img" "$work/xdev.img" || status=1
  rmdir "$xdev" "$main" "$work" || status=1
  exit "$status"
}
trap cleanup EXIT

mkdir "$main" "$xdev"
truncate -s 350M "$work/main.img"
truncate -s 64M "$work/xdev.img"

case "$fs" in
  btrfs) mkfs.btrfs -q "$work/main.img"; expect=reflink ;;
  xfs) mkfs.xfs -q -m reflink=1 "$work/main.img"; expect=reflink ;;
  ext4) mkfs.ext4 -q "$work/main.img"; expect=hardlink ;;
  *) echo "Unsupported filesystem: $fs" >&2; exit 1 ;;
esac
mkfs.ext4 -q "$work/xdev.img"

sudo mount -o loop "$work/main.img" "$main"
sudo mount -o loop "$work/xdev.img" "$xdev"
sudo chown "$(id -u):$(id -g)" "$main" "$xdev"
df -T "$main" "$xdev"

NPM_REFLINK_TEST_ROOT="$main" \
  NPM_REFLINK_TEST_XDEV_ROOT="$xdev" \
  NPM_REFLINK_TEST_EXPECT="$expect" \
  cargo test -p npm-reflink-fs -- --nocapture
