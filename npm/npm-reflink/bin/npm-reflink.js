#!/usr/bin/env node
'use strict';

// Runs the native `npm-reflink` binary for this platform from `vendor/<rust-target>/`.
//
// Only commands typed in a shell go through this launcher. `npm-reflink enable` records the
// native binary's own path in the hook, so installs never pay for this extra Node startup.

const path = require('node:path');

const TARGETS = {
  'darwin-arm64': 'aarch64-apple-darwin',
  'darwin-x64': 'x86_64-apple-darwin',
  'linux-arm64-gnu': 'aarch64-unknown-linux-gnu',
  'linux-x64-gnu': 'x86_64-unknown-linux-gnu',
  'linux-arm64-musl': 'aarch64-unknown-linux-musl',
  'linux-x64-musl': 'x86_64-unknown-linux-musl',
};

/** Returns true when this Node runs on glibc. musl builds report no glibc runtime version. */
function isGlibc() {
  try {
    // Skip the network section: on some hosts it waits on a DNS lookup.
    process.report.excludeNetwork = true;
    const header = process.report.getReport().header;
    return Boolean(header && header.glibcVersionRuntime);
  } catch {
    return true;
  }
}

/** Returns the Rust target triple for a platform, or undefined when none is shipped. */
function rustTarget(platform, arch, glibc) {
  const key = platform === 'linux' ? `${platform}-${arch}-${glibc ? 'gnu' : 'musl'}` : `${platform}-${arch}`;
  return TARGETS[key];
}

function main() {
  const target = rustTarget(process.platform, process.arch, process.platform === 'linux' && isGlibc());
  if (!target) {
    process.stderr.write(
      `npm-reflink: no prebuilt binary for ${process.platform}-${process.arch}. ` +
        'Supported: macOS and Linux on arm64 and x64. ' +
        'Build from source with `cargo install --git https://github.com/akshat-OwO/npm-reflink npm-reflink-cli`.\n',
    );
    return 1;
  }

  const bin = path.join(__dirname, '..', 'vendor', target, 'npm-reflink');
  const { execFileSync } = require('node:child_process');
  try {
    execFileSync(bin, process.argv.slice(2), { stdio: 'inherit' });
    return 0;
  } catch (err) {
    if (typeof err.status === 'number') {
      return err.status;
    }
    if (err.signal) {
      // Die from the same signal so the shell sees the binary's real outcome.
      process.kill(process.pid, err.signal);
      return 1;
    }
    process.stderr.write(`npm-reflink: could not run ${bin}: ${err.message}\n`);
    return 1;
  }
}

if (require.main === module) {
  process.exitCode = main();
} else {
  module.exports = { TARGETS, rustTarget };
}
