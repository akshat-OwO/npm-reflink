use super::*;

const NPM_SCRIPTS: [(&str, &str); 1] = [("NPM_REFLINK_NATIVE_SCRIPTS", "0")];

fn runs_two_scripts_at_once() -> bool {
    std::thread::available_parallelism().is_ok_and(|cpus| cpus.get() >= 3)
}

fn two_required_failures() -> Lab {
    let first = "echo $$ > \"$SEEN.first\"; while [ ! -e \"$SEEN.both\" ]; do sleep 0.02; done; \
                 rm \"$SEEN.both\"; echo first-out; echo first-err >&2; exit 3";
    let second = "while [ ! -s \"$SEEN.first\" ]; do sleep 0.02; done; \
                  pid=$(cat \"$SEEN.first\"); rm \"$SEEN.first\"; touch \"$SEEN.both\"; \
                  while kill -0 $pid 2>/dev/null; do sleep 0.02; done; sleep 0.3; \
                  echo second-out; echo '100%s of it' >&2; exit 4";
    Lab::new(
        &[
            (package("maybe", json!({ "preinstall": "exit 9" })), true),
            (package("one", json!({ "postinstall": first })), false),
            (package("two", json!({ "postinstall": second })), false),
        ],
        json!({}),
    )
}

#[test]
fn every_other_required_failure_is_listed_after_npms_own_error() {
    if skip("every_other_required_failure_is_listed_after_npms_own_error")
        || !runs_two_scripts_at_once()
    {
        return;
    }
    let lab = two_required_failures();
    let vanilla = lab.install(lab.vanilla(), &[], &[]);
    assert_eq!(vanilla.code, Some(3), "{}", vanilla.stderr);
    let listed = format!(
        "{}\n{}",
        vanilla.stderr,
        "npm error npm-reflink 1 more install script failed:\n\
         npm error npm-reflink   two@1.0.0 (postinstall, exit code 4):\n\
         npm error npm-reflink     second-out\n\
         npm error npm-reflink     100%s of it"
    );
    for (env, runner) in [(&[][..], "natively"), (&NPM_SCRIPTS[..], "npm runs them")] {
        let hooked = lab.install(lab.hooked(), &[], env);
        assert!(hooked.debug.contains(runner), "{}", hooked.debug);
        assert_eq!(hooked.stderr, listed);
        assert_eq!(hooked.stdout, vanilla.stdout);
        assert_eq!(hooked.code, vanilla.code);
        assert!(hooked.installed.is_none());
    }
}

#[test]
fn other_failures_stay_out_of_silent_and_json_output() {
    if skip("other_failures_stay_out_of_silent_and_json_output") || !runs_two_scripts_at_once() {
        return;
    }
    let lab = two_required_failures();
    let silent = lab.assert_native_parity(&["--loglevel=silent"], &[]);
    assert_eq!(silent.code, Some(3), "{}", silent.debug);
    let vanilla = lab.install(lab.vanilla(), &["--json"], &[]);
    let hooked = lab.install(lab.hooked(), &["--json"], &[]);
    assert_eq!(hooked.stdout, vanilla.stdout);
    assert_eq!(hooked.stderr, vanilla.stderr);
    assert_eq!(hooked.code, vanilla.code);
}

#[test]
fn a_failed_install_logs_its_script_runs_as_npm_does() {
    if skip("a_failed_install_logs_its_script_runs_as_npm_does") {
        return;
    }
    let lab = Lab::new(
        &[
            (package("fine", json!({ "preinstall": "true" })), false),
            (package("maybe", json!({ "install": "exit 5" })), true),
            (
                package("broken", json!({ "postinstall": "kill -TERM $$" })),
                false,
            ),
        ],
        json!({}),
    );
    let runs = |npm: Command, name: &str| {
        let logs = lab.scratch.path().join(name);
        let ended = lab.install(npm, &[], &[("npm_config_logs_dir", logs.to_str().unwrap())]);
        let log = fs::read_dir(&logs).unwrap().next().unwrap().unwrap().path();
        let text = fs::read_to_string(log).unwrap();
        let runs = text
            .lines()
            .filter_map(|line| line.split_once(" info run "));
        let runs: Vec<String> = runs.map(|(_, run)| run.to_owned()).collect();
        (runs, ended.debug)
    };
    let (vanilla, _) = runs(lab.vanilla(), "vanilla-logs");
    let (hooked, debug) = runs(lab.hooked(), "hooked-logs");
    assert!(debug.contains("scripts run natively"), "{debug}");
    assert_eq!(vanilla.len(), 6, "{vanilla:?}");
    assert_eq!(hooked, vanilla, "{debug}");
}
