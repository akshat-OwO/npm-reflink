# Homebrew formula template for npm-reflink.
#
# Not published yet: a tap is a follow-up. To fill it in for a release, replace @VERSION@ with
# the version (no leading `v`) and each @SHA256_<TARGET>@ with the first field of the matching
# `npm-reflink-<target>.tar.gz.sha256` GitHub Release asset.
class NpmReflink < Formula
  desc "Machine-wide package store that materializes node_modules with clones or hardlinks"
  homepage "https://github.com/akshat-OwO/npm-reflink"
  version "@VERSION@"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/akshat-OwO/npm-reflink/releases/download/v#{version}/npm-reflink-aarch64-apple-darwin.tar.gz"
      sha256 "@SHA256_AARCH64_APPLE_DARWIN@"
    end
    on_intel do
      url "https://github.com/akshat-OwO/npm-reflink/releases/download/v#{version}/npm-reflink-x86_64-apple-darwin.tar.gz"
      sha256 "@SHA256_X86_64_APPLE_DARWIN@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/akshat-OwO/npm-reflink/releases/download/v#{version}/npm-reflink-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "@SHA256_AARCH64_UNKNOWN_LINUX_GNU@"
    end
    on_intel do
      url "https://github.com/akshat-OwO/npm-reflink/releases/download/v#{version}/npm-reflink-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "@SHA256_X86_64_UNKNOWN_LINUX_GNU@"
    end
  end

  def install
    bin.install "npm-reflink"
  end

  def caveats
    <<~EOS
      Run `npm-reflink enable` to load the hook from your shell profiles, then open a new shell.
    EOS
  end

  test do
    assert_equal "npm-reflink #{version}", shell_output("#{bin}/npm-reflink --version").strip
  end
end
