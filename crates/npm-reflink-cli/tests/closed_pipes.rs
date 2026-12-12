//! Commands whose stdout or stderr reader has gone away (`npm-reflink plan | head -1`) finish
//! with their own exit code instead of panicking with 101 (issue #46).

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use tempfile::TempDir;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_npm-reflink"))
}

#[cfg(test)]
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("npm-reflink-core/tests/fixtures")
        .join(name)
}

#[cfg(test)]
/// The write end of a pipe whose read end is already closed: every write fails with `EPIPE`.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Stdio::from(writer)
}

/// A command with a sandboxed `HOME` and Package Store, inheriting only LLVM profiling.
fn sandboxed(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin_path());
    cmd.args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/zsh")
        .env("NPM_REFLINK_DIR", home.join("store"))
        .env("npm_config_userconfig", home.join("none.npmrc"))
        .env("npm_config_globalconfig", home.join("none-global.npmrc"));
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    cmd
}

/// `plan` or `fast-path` for the `multi-blocker` fixture with a fake Node/npm runtime.
fn runtime_cmd(home: &Path, subcommand: &[&str]) -> Command {
    let mut cmd = sandboxed(home, subcommand);
    cmd.arg("--cwd")
        .arg(fixture("multi-blocker"))
        .args(["--os", "darwin", "--cpu", "arm64", "--node"])
        .arg(home.join("fake/bin/node"))
        .arg("--npm-dir")
        .arg(home.join("fake/lib/node_modules/npm"))
        .args(["--", "ci"]);
    cmd
}

#[cfg(test)]
fn home() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    (tmp, home)
}

#[cfg(test)]
fn with_closed_stdout(mut cmd: Command) -> Output {
    cmd.stdin(Stdio::null())
        .stdout(closed_pipe())
        .output()
        .unwrap()
}

#[track_caller]
fn assert_no_panic(what: &str, out: &Output) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(101), "{what} panicked:\n{stderr}");
    assert!(!stderr.contains("panicked"), "{what} panicked:\n{stderr}");
}

#[test]
fn plan_exits_cleanly_when_stdout_is_closed() {
    let (_tmp, home) = home();
    for args in [
        &["plan"][..],
        &["plan", "--all-reasons"],
        &["plan", "--all-reasons", "--json"],
    ] {
        let out = with_closed_stdout(runtime_cmd(&home, args));
        assert_no_panic(&format!("{args:?}"), &out);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?} wrote to stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn other_commands_keep_their_exit_code_when_stdout_is_closed() {
    let (_tmp, home) = home();
    let cases: [(&[&str], Option<i32>); 6] = [
        (&["status"], Some(0)),
        (&["enable", "--print", "--shell", "zsh"], Some(0)),
        (&["hook", "path"], Some(0)),
        (&["gc", "--dry-run"], Some(0)),
        // Rejects the integrity before reading stdin, and reports that on stdout.
        (&["ingest-stream", "--integrity", "bad"], Some(1)),
        // Whether every check passes depends on this machine.
        (&["doctor", "--json"], None),
    ];
    for (args, code) in cases {
        let out = with_closed_stdout(sandboxed(&home, args));
        assert_no_panic(&format!("{args:?}"), &out);
        if let Some(code) = code {
            assert_eq!(
                out.status.code(),
                Some(code),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    let out = with_closed_stdout(runtime_cmd(&home, &["fast-path"]));
    assert_no_panic("fast-path", &out);
    assert_eq!(out.status.code(), Some(0));

    let mut rollback = sandboxed(
        &home,
        &["rollback-publication", "--cwd", ".", "--command", "ci"],
    );
    let mut child = rollback
        .stdin(Stdio::piped())
        .stdout(closed_pipe())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"[]").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_no_panic("rollback-publication", &out);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn diagnostics_and_debug_logs_survive_a_closed_stderr() {
    let (_tmp, home) = home();
    let run = |mut cmd: Command| {
        cmd.stdin(Stdio::null())
            .stderr(closed_pipe())
            .output()
            .unwrap()
    };

    // An error that is only reported on stderr.
    let out = run(sandboxed(
        &home,
        &["rollback-publication", "--cwd", ".", "--command", "bogus"],
    ));
    assert_ne!(out.status.code(), Some(101));
    assert_eq!(out.status.code(), Some(1));

    // `NPM_REFLINK_DEBUG=1` timing lines go to stderr; the answer still reaches stdout.
    let mut fast_path = runtime_cmd(&home, &["fast-path"]);
    fast_path.env("NPM_REFLINK_DEBUG", "1");
    let out = run(fast_path);
    assert_eq!(out.status.code(), Some(0));
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["status"], "fallback", "{answer}");
}
