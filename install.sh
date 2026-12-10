#!/bin/sh
# Installs the npm-reflink binary from a GitHub Release.
#
#   curl -fsSL https://raw.githubusercontent.com/akshat-OwO/npm-reflink/main/install.sh | sh
#
# Environment:
#   NPM_REFLINK_VERSION       release to install, for example 0.1.0 (default: the latest release)
#   NPM_REFLINK_INSTALL_DIR   directory for the binary (default: ~/.local/bin)
#   NPM_REFLINK_DOWNLOAD_URL  base URL holding the release assets (default: the GitHub Release)
#
# Supported: macOS and Linux (glibc or musl) on arm64 and x86_64.

set -eu

REPO="akshat-OwO/npm-reflink"

say() { printf 'npm-reflink: %s\n' "$*"; }
die() {
  printf 'npm-reflink: error: %s\n' "$*" >&2
  exit 1
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$arch" in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) die "unsupported CPU architecture: $arch" ;;
  esac
  case "$os" in
    Darwin)
      # A shell running under Rosetta reports x86_64 on Apple silicon; install the native build.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then
        arch=aarch64
      fi
      echo "${arch}-apple-darwin"
      ;;
    Linux)
      libc=gnu
      if ls /lib/ld-musl-* >/dev/null 2>&1 || (ldd --version 2>&1 | grep -qi musl); then
        libc=musl
      fi
      echo "${arch}-unknown-linux-${libc}"
      ;;
    *) die "unsupported operating system: $os (macOS and Linux only)" ;;
  esac
}

download() {
  # $1 URL, $2 destination file
  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https,file' --proto-redir '=https' --tlsv1.2 -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" "$1"
  else
    die "curl or wget is required"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d ' ' -f 1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d ' ' -f 1
  else
    die "sha256sum or shasum is required to verify the download"
  fi
}

main() {
  target="$(detect_target)"
  version="${NPM_REFLINK_VERSION:-}"
  version="${version#v}"
  if [ -n "${NPM_REFLINK_DOWNLOAD_URL:-}" ]; then
    base="${NPM_REFLINK_DOWNLOAD_URL%/}"
  elif [ -n "$version" ]; then
    base="https://github.com/${REPO}/releases/download/v${version}"
  else
    base="https://github.com/${REPO}/releases/latest/download"
  fi
  install_dir="${NPM_REFLINK_INSTALL_DIR:-${HOME:?HOME is not set}/.local/bin}"
  archive="npm-reflink-${target}.tar.gz"

  tmp="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-install.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' INT TERM

  say "downloading ${base}/${archive}"
  download "${base}/${archive}" "${tmp}/${archive}"
  download "${base}/${archive}.sha256" "${tmp}/${archive}.sha256"

  expected="$(cut -d ' ' -f 1 <"${tmp}/${archive}.sha256")"
  actual="$(sha256_of "${tmp}/${archive}")"
  [ -n "$expected" ] && [ "$expected" = "$actual" ] ||
    die "checksum mismatch for ${archive} (expected ${expected}, got ${actual})"

  tar -xzf "${tmp}/${archive}" -C "$tmp" npm-reflink
  mkdir -p "$install_dir"
  # Copy next to the destination, then rename, so a running npm-reflink is never half-written.
  cp "${tmp}/npm-reflink" "${install_dir}/.npm-reflink.tmp.$$"
  chmod 0755 "${install_dir}/.npm-reflink.tmp.$$"
  mv -f "${install_dir}/.npm-reflink.tmp.$$" "${install_dir}/npm-reflink"

  installed="$("${install_dir}/npm-reflink" --version)" || die "the installed binary does not run"
  say "installed ${installed} to ${install_dir}/npm-reflink"

  case ":${PATH:-}:" in
    *":${install_dir}:"*) ;;
    *) say "${install_dir} is not on your PATH; add it to your shell profile" ;;
  esac
  # An upgrade: rewrite the hook the previous release wrote, so the next install runs this one's.
  if [ -f "${HOME}/.npm-reflink/hook.cjs" ]; then
    if "${install_dir}/npm-reflink" hook path >/dev/null; then
      say "updated the hook in ${HOME}/.npm-reflink"
    fi
  else
    say "next: run 'npm-reflink enable', then open a new shell"
  fi
}

main "$@"
