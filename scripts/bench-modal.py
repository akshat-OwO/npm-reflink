"""Runs scripts/bench-ab.sh on a loop-mounted XFS or ext4 filesystem in a Modal VM sandbox.

Modal's VM kernel has no btrfs module, so Btrfs runs in Lima instead (docs/benchmarks.md).
Run it with the Python of the `modal` CLI, after `modal setup`:

  python scripts/bench-modal.py start  <xfs|ext4> --commit <sha> --baseline <version>
  python scripts/bench-modal.py status <xfs|ext4>
  python scripts/bench-modal.py fetch  <xfs|ext4> <out-dir>
  python scripts/bench-modal.py stop   <xfs|ext4>

`start` builds npm-reflink at <sha> (pushed to GitHub) inside the sandbox, downloads the
<version> release binary as the baseline, and starts the run in the background. `fetch` writes
<out-dir>/<fs>.tgz with run.log, results-head and results-baseline. `stop` terminates the
sandbox; it also stops by itself after 10 hours. An 8-core sandbox costs about $2 an hour.
"""

import argparse
import base64
import os

import modal

APP = "npm-reflink-bench"
REPO = "https://github.com/akshat-OwO/npm-reflink"
# Use the same versions on every machine, so every filesystem compares the same tools.
NODE = "26.14.0"
NPM = "11.21.3"
PNPM = "12.26.0"
BUN = "1.4.5"
HYPERFINE = "2.0.0"
RUST = "1.99.1"

image = (
    modal.Image.debian_slim()
    .apt_install(
        "git", "curl", "ca-certificates", "xz-utils", "xfsprogs", "e2fsprogs",
        "util-linux", "build-essential", "pkg-config", "procps", "jq",
    )
    .run_commands(
        f"curl -fsSL https://nodejs.org/dist/v{NODE}/node-v{NODE}-linux-x64.tar.xz"
        " | tar -xJ -C /usr/local --strip-components=1",
        f"npm i -g npm@{NPM} pnpm@{PNPM} bun@{BUN}",
        f"curl -fsSL https://github.com/sharkdp/hyperfine/releases/download/v{HYPERFINE}/"
        f"hyperfine-v{HYPERFINE}-x86_64-unknown-linux-gnu.tar.gz | tar -xz -C /tmp"
        f" && cp /tmp/hyperfine-v{HYPERFINE}-x86_64-unknown-linux-gnu/hyperfine /usr/local/bin/",
        f"curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain {RUST}",
        "useradd -m bench",
    )
)

SETUP = r"""
set -euxo pipefail
fs="$1"; commit="$2"; baseline="$3"
export PATH=/root/.cargo/bin:$PATH
mkdir -p /opt/baseline
curl -fsSL "REPO/releases/download/${baseline}/npm-reflink-x86_64-unknown-linux-gnu.tar.gz" | tar -xz -C /opt/baseline
cp "$(find /opt/baseline -name npm-reflink -type f | head -1)" /opt/baseline/npm-reflink-bin
git clone -q REPO /opt/src
cd /opt/src && git checkout -q --detach "$commit"
cargo build --release -p npm-reflink-cli
mkdir -p /opt/head && cp target/release/npm-reflink /opt/head/
chown -R bench:bench /opt/src
truncate -s 300G /fs.img
case "$fs" in
  xfs) mkfs.xfs -q -m reflink=1 /fs.img ;;
  ext4) mkfs.ext4 -q /fs.img ;;
esac
mkdir -p "/mnt/$fs" && mount -o loop /fs.img "/mnt/$fs" && chown bench:bench "/mnt/$fs"
runuser -u bench -- env -i HOME=/home/bench PATH=/usr/local/bin:/usr/bin:/bin LANG=C.UTF-8 \
  /opt/src/scripts/bench-ab.sh --work-dir "/mnt/$fs/bench" \
  --npm-reflink-bin /opt/head/npm-reflink --baseline-bin /opt/baseline/npm-reflink-bin
""".replace("REPO", REPO)


def sandbox(fs):
    return modal.Sandbox.from_name(APP, f"bench-{fs}")


def run(sb, script):
    p = sb.exec("bash", "-c", script)
    out, err = p.stdout.read(), p.stderr.read()
    p.wait()
    return out, err


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("command", choices=["start", "status", "fetch", "stop"])
    ap.add_argument("fs", choices=["xfs", "ext4"])
    ap.add_argument("out", nargs="?", help="fetch: directory to write <fs>.tgz into")
    ap.add_argument("--commit", help="start: npm-reflink commit to build")
    ap.add_argument("--baseline", help="start: release tag of the baseline, such as v0.2.0")
    args = ap.parse_args()

    if args.command == "start":
        if not args.commit or not args.baseline:
            ap.error("start needs --commit and --baseline")
        app = modal.App.lookup(APP, create_if_missing=True)
        sb = modal.Sandbox.create(
            app=app, name=f"bench-{args.fs}", image=image, runtime="vm",
            cpu=(8.0, 8.0), memory=(16384, 16384), timeout=10 * 3600,
        )
        sb.exec("bash", "-c", "cat > /root/setup.sh <<'EOF'\n" + SETUP + "\nEOF\n").wait()
        sb.exec("bash", "-c", f"nohup bash /root/setup.sh {args.fs} {args.commit} {args.baseline}"
                " > /root/run.log 2>&1 &").wait()
        print("started", sb.object_id)
    elif args.command == "status":
        out, err = run(sandbox(args.fs), "tail -n 15 /root/run.log; grep -E '^=== ' /root/run.log; uptime")
        print(out, err)
    elif args.command == "fetch":
        if not args.out:
            ap.error("fetch needs <out-dir>")
        os.makedirs(args.out, exist_ok=True)
        out, err = run(sandbox(args.fs), f"cd /mnt/{args.fs}/bench && cp /root/run.log . && "
                       "tar czf - run.log results-head results-baseline | base64 -w0")
        path = os.path.join(args.out, f"{args.fs}.tgz")
        with open(path, "wb") as f:
            f.write(base64.b64decode(out))
        print("wrote", path, err[-500:])
    elif args.command == "stop":
        sandbox(args.fs).terminate()
        print("terminated")


if __name__ == "__main__":
    main()
