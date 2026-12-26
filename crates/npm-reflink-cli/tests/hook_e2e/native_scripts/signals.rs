use std::{
    process::Stdio,
    time::{Duration, Instant},
};

use super::*;

fn process_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub(super) fn wait_until_dead(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while process_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "orphan process {pid} still alive"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(debug_assertions)]
#[test]
fn runner_crash_points_never_run_a_script_twice() {
    if skip("runner_crash_points_never_run_a_script_twice") {
        return;
    }
    let counter = "echo ran >> \"$COUNTER\"";
    let lab = Lab::new(
        &[(package("once", json!({ "install": counter })), false)],
        json!({}),
    );
    let count_file = lab.scratch.path().join("count.txt");
    let count_str = count_file.to_str().unwrap();

    let run_with_fault = |fault: &str| {
        let _ = fs::remove_file(&count_file);
        let ended = lab.install(
            lab.hooked(),
            &[],
            &[("COUNTER", count_str), ("NPM_REFLINK_TEST_FAULT", fault)],
        );
        let runs = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        (ended, runs)
    };

    let (before_ready, runs) = run_with_fault("run-scripts-before-ready");
    assert_eq!(before_ready.code, Some(0), "{}", before_ready.debug);
    assert_eq!(runs, 1, "{}", before_ready.debug);
    assert!(
        before_ready.debug.contains("npm load:"),
        "{}",
        before_ready.debug
    );
    assert!(
        !before_ready.debug.contains("scripts run natively"),
        "{}",
        before_ready.debug
    );

    for (fault, max_runs) in [
        ("run-scripts-after-ready", 0usize),
        ("run-scripts-before-started", 0usize),
        ("run-scripts-after-spawn", 1usize),
    ] {
        let (ended, runs) = run_with_fault(fault);
        assert_ne!(ended.code, Some(0), "{fault}: {}", ended.debug);
        assert!(
            runs <= max_runs,
            "{fault}: ran {runs} times: {}",
            ended.debug
        );
        assert!(
            !ended.debug.contains("npm load:"),
            "{fault}: fell back after ready: {}",
            ended.debug
        );
        assert!(
            !lab.project.path().join("node_modules/once").exists(),
            "{fault}: not rolled back: {}",
            ended.debug
        );
    }
}

#[test]
fn killing_runner_or_npm_cleans_up_piped_scripts_and_foreground_dep_signals() {
    let test = "killing_runner_or_npm_cleans_up_piped_scripts_and_foreground_dep_signals";
    if skip(test) {
        return;
    }

    let bg_script = "sleep 30 & echo $! > \"$GATE/bg.pid\"; \
                     echo $$ > \"$GATE/sh.pid\"; touch \"$GATE/started\"; wait";
    let lab = Lab::new(
        &[(package("bg", json!({ "install": bg_script })), false)],
        json!({}),
    );

    let gate = TempDir::new().unwrap();
    let mut npm = lab.hooked();
    npm.args(["ci", "--no-audit", "--no-fund"])
        .env("GATE", gate.path());
    let out = terminate_once(&gate.path().join("started"), &mut npm);
    let debug = stderr_str(&out);
    assert_eq!(out.status.signal(), Some(15), "{debug}");
    assert!(
        !lab.project.path().join("node_modules/bg").exists(),
        "{debug}"
    );
    let sh_pid = fs::read_to_string(gate.path().join("sh.pid"))
        .unwrap()
        .trim()
        .to_owned();
    let bg_pid = fs::read_to_string(gate.path().join("bg.pid"))
        .unwrap()
        .trim()
        .to_owned();
    wait_until_dead(&sh_pid);
    wait_until_dead(&bg_pid);

    let gate = TempDir::new().unwrap();
    let modules = lab.project.path().join("node_modules");
    if modules.exists() {
        fs::remove_dir_all(&modules).unwrap();
    }
    let find_runner = "ps -o ppid=,pid=,args= -p $$ >/dev/null 2>&1; \
                       ppid=$(ps -o ppid= -p $$ | tr -d ' '); \
                       echo $ppid > \"$GATE/runner.pid\"; \
                       sleep 30 & echo $! > \"$GATE/bg.pid\"; \
                       touch \"$GATE/started\"; wait";
    let lab_kill = Lab::new(
        &[(package("bgkill", json!({ "install": find_runner })), false)],
        json!({}),
    );
    let npm = lab_kill
        .hooked()
        .args(["ci", "--no-audit", "--no-fund"])
        .env("GATE", gate.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&gate.path().join("started"));
    let runner_pid = fs::read_to_string(gate.path().join("runner.pid"))
        .unwrap()
        .trim()
        .to_owned();
    let bg_pid = fs::read_to_string(gate.path().join("bg.pid"))
        .unwrap()
        .trim()
        .to_owned();
    assert!(
        Command::new("kill")
            .args(["-KILL", &runner_pid])
            .status()
            .unwrap()
            .success()
    );
    let out = npm.wait_with_output().unwrap();
    let debug = stderr_str(&out);
    assert!(!out.status.success(), "{debug}");
    assert!(!debug.contains("npm load:"), "{debug}");
    assert!(
        !lab_kill.project.path().join("node_modules/bgkill").exists(),
        "{debug}"
    );
    wait_until_dead(&bg_pid);

    let fg_trap = "trap 'test -f package.json && echo cwd-ok >> \"$GATE/log\"; exit 0' TERM; \
                   touch \"$GATE/started\"; while :; do sleep 0.05; done";
    let lab_fg = Lab::new(
        &[(
            package(
                "fgtrap",
                json!({ "install": fg_trap, "postinstall": "echo late >> \"$GATE/log\"" }),
            ),
            false,
        )],
        json!({}),
    );
    let gate = TempDir::new().unwrap();
    let mut npm = lab_fg.hooked();
    npm.args(["ci", "--foreground-scripts", "--no-audit", "--no-fund"])
        .env("GATE", gate.path());
    let out = terminate_once(&gate.path().join("started"), &mut npm);
    let debug = stderr_str(&out);
    assert_eq!(out.status.signal(), Some(15), "{debug}");
    let log = fs::read_to_string(gate.path().join("log")).unwrap_or_default();
    assert_eq!(log.trim(), "cwd-ok", "{debug}");
    assert!(
        !lab_fg.project.path().join("node_modules/fgtrap").exists(),
        "{debug}"
    );
}
