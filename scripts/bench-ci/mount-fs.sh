#!/usr/bin/env bash
# Prepares the filesystem a benchmark job runs on and prints a new, empty work directory on it.
#
#   scripts/bench-ci/mount-fs.sh apfs|ext4|btrfs|xfs
#
# - apfs: the macOS runner's own disk.
# - ext4: the Linux runner's own ext4 disk with the most free space: / or the second disk at /mnt.
# - btrfs, xfs: a new filesystem on a loop device, backed by a sparse image file on that disk and
#   sized to its free space less 3 GiB. XFS gets `-m reflink=1`. The loop device uses direct I/O
#   when the kernel allows it, so pages are not cached twice, once per filesystem.
#
# Run scripts/bench-ci/free-disk.sh first. Diagnostics go to stderr.
set -euo pipefail

fs="${1:?usage: scripts/bench-ci/mount-fs.sh apfs|ext4|btrfs|xfs}"
temp="${RUNNER_TEMP:?}"

free_kib() {
  df -Pk "$1" | awk 'NR == 2 { print $4 }'
}

# The ext4 directory with the most free space.
host_dir() {
  if [ -d /mnt ] && [ "$(findmnt -no FSTYPE --target /mnt 2>/dev/null)" = ext4 ] \
    && [ "$(free_kib /mnt)" -gt "$(free_kib "$temp")" ]; then
    sudo mkdir -p /mnt/bench-host
    sudo chown "$(id -u):$(id -g)" /mnt/bench-host
    echo /mnt/bench-host
  else
    echo "$temp"
  fi
}

case "$fs" in
  apfs)
    dir="${temp}/bench"
    ;;
  ext4)
    dir="$(host_dir)/bench"
    ;;
  btrfs | xfs)
    pkg=btrfs-progs
    mkfs=(mkfs.btrfs -q -f)
    if [ "$fs" = xfs ]; then
      pkg=xfsprogs
      mkfs=(mkfs.xfs -q -f -m reflink=1)
    fi
    if ! command -v "${mkfs[0]}" >/dev/null 2>&1; then
      sudo apt-get update -qq >&2
      sudo apt-get install -y -qq --no-install-recommends "$pkg" >&2
    fi
    host="$(host_dir)"
    img="${host}/bench-${fs}.img"
    size_kib=$(($(free_kib "$host") - 3 * 1024 * 1024))
    truncate -s "${size_kib}K" "$img"
    if ! dev="$(sudo losetup --find --show --direct-io=on "$img" 2>/dev/null)"; then
      echo "direct I/O loop device unavailable; using a buffered one" >&2
      dev="$(sudo losetup --find --show "$img")"
    fi
    sudo "${mkfs[@]}" "$dev" >&2
    mnt="${temp}/mnt-${fs}"
    mkdir -p "$mnt"
    sudo mount "$dev" "$mnt"
    sudo chown "$(id -u):$(id -g)" "$mnt"
    echo "${fs} on ${dev} ($(losetup --list --noheadings --output DIO "$dev" | tr -d ' ' | sed 's/1/direct I\/O/;s/0/buffered/')), image ${img}" >&2
    dir="${mnt}/bench"
    ;;
  *)
    echo "unknown filesystem '${fs}' (expected apfs, ext4, btrfs or xfs)" >&2
    exit 1
    ;;
esac

if [ -e "$dir" ]; then
  echo "${dir} already exists" >&2
  exit 1
fi
mkdir -p "$dir"
# Physical path: on macOS the runner's temp directory may sit behind a symlink.
dir="$(cd "$dir" && pwd -P)"
df -h "$dir" >&2
echo "$dir"
