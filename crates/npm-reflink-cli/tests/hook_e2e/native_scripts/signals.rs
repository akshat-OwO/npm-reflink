use super::*;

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
fn foreground_dependency_script_finishes_sigterm_trap_before_rollback() {
    let test = "foreground_dependency_script_finishes_sigterm_trap_before_rollback";
    if skip(test) {
        return;
    }
    let fg_trap = "trap 'test -f package.json && echo cwd-ok >> \"$GATE/log\"; exit 0' TERM; \
                   touch \"$GATE/started\"; while :; do sleep 0.05; done";
    let lab = Lab::new(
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
    let mut npm = lab.hooked();
    npm.args(["ci", "--foreground-scripts", "--no-audit", "--no-fund"])
        .env("GATE", gate.path());
    let (out, _scripts) = terminate_once(
        &gate.path().join("started"),
        &mut npm,
        SignalGoesTo::ForegroundScript,
    );
    let debug = stderr_str(&out);
    assert_eq!(out.status.signal(), Some(15), "{debug}");
    let log = fs::read_to_string(gate.path().join("log")).unwrap_or_default();
    assert_eq!(log.trim(), "cwd-ok", "{debug}");
    assert!(
        !lab.project.path().join("node_modules/fgtrap").exists(),
        "{debug}"
    );
}

#[test]
fn piped_script_in_terminal_can_read_dev_tty() {
    let test = "piped_script_in_terminal_can_read_dev_tty";
    if skip(test) {
        return;
    }
    let read_tty = "touch \"$GATE/ready\"; read -r line < /dev/tty; echo \"$line\" > \"$GATE/got\"";
    let lab = Lab::new(
        &[(package("ttyreader", json!({ "install": read_tty })), false)],
        json!({}),
    );
    let gate = TempDir::new().unwrap();
    let mut npm = lab.hooked();
    npm.args(["ci", "--no-audit", "--no-fund", "--no-progress"])
        .env("GATE", gate.path());
    let Some(out) = type_in_pty(&npm, Some((&gate.path().join("ready"), "from-tty\n"))) else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("scripts run natively"), "{text}");
    assert!(!text.contains("npm load:"), "{text}");
    let got = fs::read_to_string(gate.path().join("got")).unwrap_or_default();
    assert_eq!(got.trim(), "from-tty", "{text}");
}

#[test]
fn piped_script_in_terminal_receives_ctrl_c() {
    let test = "piped_script_in_terminal_receives_ctrl_c";
    if skip(test) {
        return;
    }
    let outlives_terminal = "trap '' HUP";
    let trap_int = "trap 'echo int-caught > \"$GATE/got\"; exit 0' INT; \
                    touch \"$GATE/ready\"; while [ -d \"$GATE\" ]; do sleep 0.05; done";
    let lab = Lab::new(
        &[(
            package(
                "inttrap",
                json!({ "install": format!("{outlives_terminal}; {trap_int}") }),
            ),
            false,
        )],
        json!({}),
    );
    let gate = TempDir::new().unwrap();
    let mut npm = lab.hooked();
    npm.args(["ci", "--no-audit", "--no-fund", "--no-progress"])
        .env("GATE", gate.path());
    let Some(out) = type_in_pty(&npm, Some((&gate.path().join("ready"), "\x03"))) else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("scripts run natively"), "{text}");
    wait_for(&gate.path().join("got"));
    let got = fs::read_to_string(gate.path().join("got")).unwrap_or_default();
    assert_eq!(got.trim(), "int-caught", "{text}");
    assert!(
        !lab.project.path().join("node_modules/inttrap").exists(),
        "{text}"
    );
}

#[test]
fn killed_npm_leaves_no_runner_holding_its_output_open() {
    let test = "killed_npm_leaves_no_runner_holding_its_output_open";
    if skip(test) {
        return;
    }
    let waits = "touch \"$GATE/started\"; \
                 for _ in $(seq 200); do [ -e \"$GATE/release\" ] && break; sleep 0.05; done; \
                 touch \"$GATE/ended\"";
    let lab = Lab::new(
        &[(package("fine", json!({ "postinstall": "true" })), false)],
        json!({ "scripts": { "dependencies": waits, "postinstall": "touch \"$GATE/late\"" } }),
    );
    let gate = TempDir::new().unwrap();
    let mut npm = lab.hooked();
    npm.args(["ci", "--no-audit", "--no-fund"])
        .env("GATE", gate.path());
    let (out, _scripts) = terminate_once(&gate.path().join("started"), &mut npm, SignalGoesTo::Npm);
    let debug = stderr_str(&out);
    assert_eq!(out.status.signal(), Some(15), "{debug}");
    assert!(debug.contains("scripts run natively"), "{debug}");
    assert!(!gate.path().join("ended").exists(), "{debug}");
    fs::write(gate.path().join("release"), "").unwrap();
    wait_for(&gate.path().join("ended"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!gate.path().join("late").exists(), "{debug}");
}
