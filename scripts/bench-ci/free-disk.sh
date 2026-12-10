#!/usr/bin/env bash
# Frees disk on a GitHub-hosted runner before a benchmark, and fails when the disk the benchmark
# will use still has less than <GiB> free, so a run never stops halfway with a full disk.
#
#   scripts/bench-ci/free-disk.sh <GiB>
#
# Linux: deletes preinstalled toolchains the benchmark never uses (.NET, Android, Haskell, CodeQL,
# Java and others) and Docker images. The benchmark disk is / or, when it has more free space, the
# runner's second disk at /mnt (scripts/bench-ci/mount-fs.sh picks the same one).
# macOS: deletes Android, extra Xcode versions and simulator runtimes, one at a time and only
# until <GiB> are free, since deleting many small files on APFS takes minutes.
#
# Run it before timing anything: the deletions are heavy disk work.
set -euo pipefail

need="${1:?usage: scripts/bench-ci/free-disk.sh <GiB>}"

free_gib() {
  df -Pk "$1" | awk 'NR == 2 { printf "%d", $4 / 1048576 }'
}

# The most free space on a disk the benchmark can use.
best_free() {
  local best f
  best="$(free_gib "${RUNNER_TEMP:-/tmp}")"
  if [ "$(uname -s)" = Linux ] && [ -d /mnt ]; then
    f="$(free_gib /mnt)"
    if [ "$f" -gt "$best" ]; then best="$f"; fi
  fi
  echo "$best"
}

remove() {
  local path="$1"
  [ -e "$path" ] || return 0
  echo "  deleting ${path}"
  sudo rm -rf "$path"
}

echo "Free disk before:"
df -h

case "$(uname -s)" in
  Linux)
    for path in /usr/share/dotnet /usr/local/lib/android /opt/ghc /usr/local/.ghcup \
      /opt/hostedtoolcache/CodeQL /usr/local/share/boost /usr/share/swift /usr/local/share/powershell \
      /usr/local/share/chromium /usr/lib/jvm /opt/microsoft /opt/google /opt/az; do
      remove "$path"
    done
    if command -v docker >/dev/null 2>&1; then
      echo "  pruning Docker images"
      sudo docker system prune --all --force >/dev/null 2>&1 || true
    fi
    ;;
  Darwin)
    selected="$(xcode-select -p 2>/dev/null || true)"
    candidates=("$HOME/Library/Android/sdk" "$HOME/.dotnet")
    for xcode in /Applications/Xcode_*.app; do
      [ -d "$xcode" ] || continue
      case "$selected" in "$xcode"/*) continue ;; esac
      # A symlink such as Xcode_16.app -> Xcode_16.4.app may be the selected one.
      [ -L "$xcode" ] && continue
      case "$selected" in "$(cd "$xcode" && pwd -P)"/*) continue ;; esac
      candidates+=("$xcode")
    done
    for path in "${candidates[@]}" simulator-runtimes; do
      if [ "$(best_free)" -ge "$need" ]; then
        break
      fi
      if [ "$path" = simulator-runtimes ]; then
        echo "  deleting simulator runtimes"
        xcrun simctl runtime delete all >/dev/null 2>&1 || true
      else
        remove "$path"
      fi
    done
    ;;
esac
sync

echo "Free disk after:"
df -h
free="$(best_free)"
if [ "$free" -lt "$need" ]; then
  echo "::error::Only ${free} GiB free after cleanup; the benchmark needs ${need} GiB."
  exit 1
fi
echo "${free} GiB free (needed ${need} GiB)."
