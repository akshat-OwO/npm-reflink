use std::collections::BTreeSet;

use serde_json::json;

use super::{interrupted_project::*, *};

const KILLED: i32 = 86;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Start {
    OldTree,
    LargeOldTree,
    DotEntriesOnly,
}

struct Scenario {
    label: &'static str,
    start: Start,
    command: &'static str,
    given: &'static str,
}

fn prepare(f: &Fixture, dir: &Path, scenario: &Scenario) {
    fs::create_dir_all(dir).unwrap();
    if scenario.start != Start::DotEntriesOnly {
        f.write_generation(dir, &OLD);
        let home = f.tmp.path();
        let opts = FastPathOptions {
            npm_major: Some(10),
            ..test_fast_path_opts(
                dir,
                home,
                home,
                &dir.with_extension("store"),
                &home.join("cache"),
                &["ci"],
            )
        };
        let result = run_fast_path(&opts, &Materializer::new()).unwrap();
        assert_eq!(result.status, FastPathStatus::Done, "{:?}", result.reason);
    }
    f.write_generation(dir, &NEW);
    for file in f.dot_files() {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), file).unwrap();
    }
    if scenario.start == Start::LargeOldTree {
        for stray in 0..16 {
            fs::create_dir(dir.join(format!("node_modules/stray-{stray}"))).unwrap();
        }
    }
    if scenario.start != Start::DotEntriesOnly {
        let lock_time = SystemTime::now() - Duration::from_secs(1);
        backdate_directories(dir, lock_time - Duration::from_secs(1));
        fs::File::open(dir.join("node_modules/.package-lock.json"))
            .unwrap()
            .set_modified(lock_time)
            .unwrap();
    }
}

fn backdate_directories(dir: &Path, time: SystemTime) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            backdate_directories(&entry.path(), time);
        }
    }
    fs::File::open(dir).unwrap().set_modified(time).unwrap();
}

struct Hit {
    outcome: String,
    at: String,
}

fn trace(f: &Fixture, dir: &Path, scenario: &Scenario) -> Vec<Hit> {
    prepare(f, dir, scenario);
    let out = f.run(dir, scenario.command, &format!("trace,{}", scenario.given));
    let stderr = stderr_str(&out);
    let fails = scenario.given.contains("=ENOSPC");
    assert_eq!(
        out.status.success(),
        !fails,
        "{}:\n{stderr}",
        scenario.label
    );
    let lines: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: "))
        .collect();
    let first = lines
        .iter()
        .position(|line| line.starts_with("injected "))
        .map_or(0, |at| at + 1);
    lines[first..]
        .iter()
        .map(|line| {
            let (outcome, at) = line.split_once(' ').unwrap();
            Hit {
                outcome: outcome.to_owned(),
                at: at.to_owned(),
            }
        })
        .collect()
}

const UNTRUSTED: [&str; 4] = [
    "in-place update: nothing to change, but the tree isn't up to date",
    "in-place update: node_modules is not a folder",
    "in-place update: node_modules has no Hidden Lockfile",
    "in-place update: node_modules doesn't match its Hidden Lockfile",
];

fn check_next_install(f: &Fixture, dir: &Path, scenario: &Scenario, expected: &[Trees]) -> String {
    let out = f.run(dir, "install", "");
    let stderr = stderr_str(&out);
    if !out.status.success() {
        return format!("the next install failed:\n{stderr}");
    }
    let answer = parse_single_json_stdout(&out);
    let mut problems = Vec::new();
    match answer["status"].as_str().unwrap() {
        "done" | "noop" => {
            if !expected.contains(&installed(dir)) {
                problems.push(format!("{} left a wrong tree", answer["status"]));
            }
        }
        _ => {
            if !UNTRUSTED.iter().any(|why| stderr.contains(why)) {
                problems.push(format!("the mixed tree went unnoticed:\n{stderr}"));
            }
        }
    }
    let left = leftovers(dir);
    if !left.is_empty() {
        problems.push(format!("{} left {left:?}", answer["status"]));
    }
    if scenario.command == "install" {
        for file in f.dot_files() {
            if fs::read_to_string(dir.join(file)).ok().as_deref() != Some(file) {
                problems.push(format!("{} lost {file}", answer["status"]));
            }
        }
    }
    problems.join("; ")
}

fn check_next_ci(f: &Fixture, dir: &Path, expected: &[Trees]) -> String {
    let out = f.run(dir, "ci", "");
    if !out.status.success() {
        return format!("the next ci failed:\n{}", stderr_str(&out));
    }
    let mut problems = Vec::new();
    let status = &parse_single_json_stdout(&out)["status"];
    if *status != "done" || !expected.contains(&installed(dir)) {
        problems.push(format!("ci status {status} left a wrong tree"));
    }
    let left = leftovers(dir);
    if !left.is_empty() {
        problems.push(format!("ci left {left:?}"));
    }
    problems.join("; ")
}

impl Scenario {
    const fn new(
        label: &'static str,
        start: Start,
        command: &'static str,
        given: &'static str,
    ) -> Self {
        Self {
            label,
            start,
            command,
            given,
        }
    }
}

const LARGE_CI: Scenario = Scenario::new("ci over a large tree", Start::LargeOldTree, "ci", "");
const CI: Scenario = Scenario::new("ci", Start::OldTree, "ci", "");
const CI_NO_EXCHANGE: Scenario =
    Scenario::new("ci without exchange", Start::OldTree, "ci", "no-exchange");
const INSTALL: Scenario = Scenario::new("install", Start::DotEntriesOnly, "install", "");
const INSTALL_NO_EXCHANGE: Scenario = Scenario::new(
    "install without exchange",
    Start::DotEntriesOnly,
    "install",
    "no-exchange",
);
const IN_PLACE: Scenario = Scenario::new("in place", Start::OldTree, "install", "");
const IN_PLACE_NO_EXCHANGE: Scenario = Scenario::new(
    "in place without exchange",
    Start::OldTree,
    "install",
    "no-exchange",
);
const ROLLBACK_CI: Scenario = Scenario::new(
    "rollback of ci",
    Start::OldTree,
    "ci",
    "tree-exchanged@2=ENOSPC",
);
const ROLLBACK_INSTALL: Scenario = Scenario::new(
    "rollback of install",
    Start::DotEntriesOnly,
    "install",
    "dot-entry-moved@3=ENOSPC",
);
const ROLLBACK_INSTALL_NO_EXCHANGE: Scenario = Scenario::new(
    "rollback of install without exchange",
    Start::DotEntriesOnly,
    "install",
    "no-exchange,dot-entry-moved@3=ENOSPC",
);
const ROLLBACK_IN_PLACE: Scenario = Scenario::new(
    "rollback in place",
    Start::OldTree,
    "install",
    "in-place-hidden-lockfile=ENOSPC",
);
const ROLLBACK_IN_PLACE_NO_EXCHANGE: Scenario = Scenario::new(
    "rollback in place without exchange",
    Start::OldTree,
    "install",
    "no-exchange,in-place-hidden-lockfile=ENOSPC",
);

macro_rules! interruption_tests {
    ($($group:ident => [$($scenario:ident),+]),+ $(,)?) => {
        const SCENARIOS: &[Scenario] = &[$($($scenario,)+)+];

        $(
            mod $group {
                use super::*;

                const GROUP: &[Scenario] = &[$($scenario),+];

                #[test]
                fn killed_then_install() {
                    exercise(GROUP, Fault::KillThenInstall);
                }

                #[test]
                fn killed_then_ci() {
                    exercise(GROUP, Fault::KillThenCi);
                }

                #[test]
                fn disk_full() {
                    exercise(GROUP, Fault::DiskFull);
                }
            }
        )+
    };
}

interruption_tests! {
    large_ci => [LARGE_CI],
    ci => [CI],
    ci_without_exchange => [CI_NO_EXCHANGE],
    install => [INSTALL],
    install_without_exchange => [INSTALL_NO_EXCHANGE],
    in_place => [IN_PLACE],
    in_place_without_exchange => [IN_PLACE_NO_EXCHANGE],
    rollback => [ROLLBACK_CI, ROLLBACK_INSTALL, ROLLBACK_INSTALL_NO_EXCHANGE,
                 ROLLBACK_IN_PLACE, ROLLBACK_IN_PLACE_NO_EXCHANGE],
}

const STEPS: [&str; 32] = [
    "bin-link-staged",
    "bin-linked",
    "dot-entry-moved",
    "dot-entry-restored",
    "entry-recorded",
    "hidden-lockfile-written",
    "in-place-bin-aside",
    "in-place-bin-retired",
    "in-place-bins-linked",
    "in-place-committed",
    "in-place-hidden-lockfile",
    "in-place-package-beside",
    "in-place-removed",
    "ingest-finalized",
    "ingest-staged",
    "old-tree-parked",
    "old-tree-removed",
    "old-trees-discarded",
    "package-materialized",
    "parent-dir-created",
    "rollback-aside",
    "rollback-exchanged",
    "rollback-put-back",
    "rollback-restored",
    "rollback-withdrawn",
    "staging-created",
    "swap-aside",
    "swap-placed",
    "tree-exchanged",
    "tree-placed",
    "tree-published",
    "workspaces-published",
];

fn expected_trees(f: &Fixture) -> [Trees; 2] {
    let fresh = f.tmp.path().join("fresh");
    f.write_generation(&fresh, &NEW);
    assert_eq!(f.install(&fresh, "ci")["status"], "done");
    let updated = f.tmp.path().join("updated");
    f.write_generation(&updated, &OLD);
    f.install(&updated, "ci");
    f.write_generation(&updated, &NEW);
    assert_eq!(f.install(&updated, "install")["status"], "done");
    let expected = [installed(&fresh), installed(&updated)];
    for trees in &expected {
        assert!(
            trees[0].contains_key("@skipped") && !trees[0].contains_key("@skipped/pkg"),
            "npm 10 keeps the empty folder of a skipped package"
        );
    }
    expected
}

#[test]
fn interruptions_cover_all_publication_steps() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let mut seen = BTreeSet::new();
    let mut scenarios = BTreeSet::new();
    assert_eq!(SCENARIOS.len(), 12);
    for (index, scenario) in SCENARIOS.iter().enumerate() {
        assert!(
            scenarios.insert((scenario.start, scenario.command, scenario.given)),
            "duplicate {}",
            scenario.label
        );
        let hits = trace(&f, &f.tmp.path().join(format!("trace-{index}")), scenario);
        assert!(!hits.is_empty(), "{}: no step was traced", scenario.label);
        for hit in hits.into_iter().filter(|hit| hit.outcome != "failed") {
            seen.insert(hit.at.split('@').next().unwrap().to_owned());
        }
    }
    assert_eq!(seen, STEPS.iter().map(|step| (*step).to_owned()).collect());
}

#[derive(Clone, Copy)]
enum Fault {
    KillThenInstall,
    KillThenCi,
    DiskFull,
}

#[test]
fn an_interrupted_update_of_a_linked_folder_is_finished_by_the_next_install() {
    for fault in [Fault::KillThenInstall, Fault::KillThenCi, Fault::DiskFull] {
        exercise_in(&Fixture::with_linked_folder(), &[CI, IN_PLACE], fault);
    }
}

fn exercise(scenarios: &[Scenario], fault: Fault) {
    exercise_in(&Fixture::new(), scenarios, fault);
}

fn exercise_in(f: &Fixture, scenarios: &[Scenario], fault: Fault) {
    if !cfg!(debug_assertions) {
        return;
    }
    let expected = expected_trees(f);
    let mut failures = Vec::new();
    for (index, scenario) in scenarios.iter().enumerate() {
        let hits = trace(f, &f.tmp.path().join(format!("trace-{index}")), scenario);
        assert!(!hits.is_empty(), "{}: no step was traced", scenario.label);
        let mut seen = BTreeSet::new();
        for hit in &hits {
            let at = hit.at.as_str();
            if hit.outcome == "failed"
                || (matches!(fault, Fault::DiskFull) && hit.outcome != "done")
            {
                continue;
            }
            assert!(seen.insert(at), "{}: duplicate {at}", scenario.label);
            let dir = f.tmp.path().join(format!("case-{index}-{}", seen.len()));
            prepare(f, &dir, scenario);
            let problems = match fault {
                Fault::DiskFull => disk_full(f, &dir, scenario, &expected, at),
                Fault::KillThenInstall | Fault::KillThenCi => {
                    let out = f.run(&dir, scenario.command, &format!("{},{at}", scenario.given));
                    if out.status.code() != Some(KILLED) {
                        format!("not killed: {}", stderr_str(&out))
                    } else if matches!(fault, Fault::KillThenInstall) {
                        check_next_install(f, &dir, scenario, &expected)
                    } else {
                        check_next_ci(f, &dir, &expected)
                    }
                }
            };
            discard_project(&dir);
            if !problems.is_empty() {
                failures.push(format!("{} at {at}: {problems}", scenario.label));
            }
        }
        assert!(!seen.is_empty(), "{}: no fault exercised", scenario.label);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn disk_full(f: &Fixture, dir: &Path, scenario: &Scenario, expected: &[Trees], at: &str) -> String {
    let before = installed(dir);
    let out = f.run(
        dir,
        scenario.command,
        &format!("trace,{},{at}=ENOSPC", scenario.given),
    );

    let mut problems = Vec::new();
    let stderr = stderr_str(&out);
    if !stderr.contains(&format!("test fault: injected {at}\n")) {
        problems.push("the injected fault never fired".to_owned());
    }
    if stderr.contains("os error 28") {
        problems.push(format!("the real disk is full:\n{stderr}"));
    }
    let failed_twice = scenario.given.contains("=ENOSPC");
    if !failed_twice {
        let after = installed(dir);
        if out.status.success() && !expected.contains(&after) {
            problems.push("reported success over a wrong tree".to_owned());
        }
        if !out.status.success() && after != before {
            problems.push("failed without putting the old tree back".to_owned());
        }
        if !out.status.success() && !out.stdout.is_empty() {
            problems.push("failed with an answer".to_owned());
        }
        let left = leftovers(dir);
        if !left.is_empty() {
            problems.push(format!("left {left:?}"));
        }
    }
    let partial = partial_store_entries(&dir.with_extension("store"));
    if !partial.is_empty() {
        problems.push(format!("left {partial:?} in the store"));
    }
    let next = check_next_install(f, dir, scenario, expected);
    if !next.is_empty() {
        problems.push(format!("then install: {next}"));
    }
    problems.join("; ")
}

macro_rules! script_rollback_tests {
    ($($name:ident => $scenario:ident),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                script_rollback(&$scenario);
            }
        )+
    };
}

script_rollback_tests! {
    script_rollback_ci => CI,
    script_rollback_ci_without_exchange => CI_NO_EXCHANGE,
    script_rollback_install => INSTALL,
    script_rollback_install_without_exchange => INSTALL_NO_EXCHANGE,
}

fn script_rollback(scenario: &Scenario) {
    use std::{io::Write as _, process::Stdio};

    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);
    let roll_back = |dir: &Path, fault: &str| {
        prepare(&f, dir, scenario);
        let published = f.install(dir, scenario.command)["publishedTrees"].to_string();
        let mut child = Command::new(bin_path())
            .args([
                "rollback-publication",
                "--command",
                scenario.command,
                "--cwd",
            ])
            .arg(dir)
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(published.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    let dir = f.tmp.path().join("trace");
    let out = roll_back(&dir, &format!("trace,{}", scenario.given));
    assert_ok(&out, scenario.label);
    assert_eq!(parse_single_json_stdout(&out)["rolledBack"], true);
    let stderr = stderr_str(&out);
    let steps: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: "))
        .filter_map(|line| line.strip_prefix("done ").or(line.strip_prefix("passed ")))
        .collect();
    for step in ["rollback-lockfile-removed@1", "old-tree-removed@1"] {
        assert!(steps.contains(&step), "{steps:?}");
    }
    assert_eq!(
        steps.iter().collect::<BTreeSet<_>>().len(),
        steps.len(),
        "{}: duplicate rollback steps",
        scenario.label
    );
    let mut failures = Vec::new();
    for (index, at) in steps.iter().enumerate() {
        for action in ["", "=ENOSPC"] {
            let fault = format!("{at}{action}");
            let dir = f.tmp.path().join(format!("rolled-back-{index}{action}"));
            roll_back(&dir, &format!("{},{fault}", scenario.given));
            let problems = check_next_install(&f, &dir, scenario, &expected);
            discard_project(&dir);
            if !problems.is_empty() {
                failures.push(format!(
                    "rollback of {} at {fault}: {problems}",
                    scenario.label
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_worker_killed_while_it_places_a_package_leaves_nothing_npm_trusts() {
    use std::{io::Write as _, process::Stdio};

    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let integrity = &f.integrities[&("keep", "1.0.0")];
    let extract = |dir: &Path, fault: &str| {
        let dest = dir.join("node_modules/keep");
        f.write_generation(dir, &NEW);
        fs::create_dir_all(dest.join("node_modules/nested")).unwrap();
        let mut worker = Command::new(bin_path())
            .arg("worker")
            .env("HOME", f.tmp.path())
            .env("NPM_REFLINK_DIR", dir.with_extension("store"))
            .env("npm_config_cache", f.tmp.path().join("cache"))
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = worker.stdin.take().unwrap();
        let request = json!({ "id": 1, "op": "extract", "integrity": integrity, "dest": dest });
        writeln!(stdin, "{request}").unwrap();
        drop(stdin);
        worker.wait_with_output().unwrap()
    };
    let steps = [
        "extract-staged@1",
        "extract-entry-moved@1",
        "extract-entry-moved@2",
        "extract-entry-moved@3",
    ];
    for (index, step) in steps.iter().enumerate() {
        let dir = f.tmp.path().join(format!("worker-{index}"));
        let out = extract(&dir, step);
        assert_eq!(
            out.status.code(),
            Some(KILLED),
            "{step}:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            stderr_str(&out)
        );
        let keep = dir.join("node_modules/keep");
        if keep.join("package.json").exists() {
            assert!(
                keep.join("index.js").exists() && keep.join("cli.js").exists(),
                "{step}: npm would take the partial package for a whole one"
            );
        }
        assert_ok(&f.run(&dir, "install", ""), step);
        assert_eq!(leftovers(&dir), Vec::<String>::new(), "{step}");
    }
}

#[test]
fn recovery_waits_for_an_install_that_writes_the_tree() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let killed = |name: &str| {
        let dir = f.tmp.path().join(name);
        prepare(&f, &dir, &CI);
        let out = f.run(&dir, "ci", "tree-published");
        assert_eq!(out.status.code(), Some(KILLED), "{name}");
        dir
    };
    let run = |dir: &Path, args: &[&str]| {
        let store = dir.with_extension("store");
        let out = f.command(dir, &store, args, "").output().unwrap();
        assert_ok(&out, &format!("{args:?}"));
    };
    let dir = killed("read-only");
    let left = leftovers(&dir);
    assert_eq!(left.len(), 3, "{left:?}");
    for args in [
        &["--dry-run"][..],
        &["--package-lock-only"],
        &["--dry-run", "added"],
        &["--package-lock-only", "added"],
        &["-g", "added"],
        &["--location=global", "added"],
        &["-w", "packages/ws", "added"],
        &["--no-workspaces", "added"],
        &["-C", "other", "added"],
        &["--help"],
        &["-v"],
        &["--userconfig", "other.npmrc", "added"],
    ] {
        for command in ["install", "ci"] {
            let mut argv = vec!["--command", command, "--"];
            argv.extend_from_slice(args);
            run(&dir, &argv);
            assert_eq!(leftovers(&dir), left, "{command} {args:?}");
        }
    }
    let manifest = fs::read_to_string(dir.join("package.json")).unwrap();
    fs::write(dir.join("package.json"), "{").unwrap();
    run(&dir, &["--command", "install"]);
    assert_eq!(leftovers(&dir), left, "workspaces unknown");

    fs::write(dir.join("package.json"), manifest).unwrap();
    fs::remove_file(dir.join("package-lock.json")).unwrap();
    run(&dir, &["--command", "install"]);
    assert_eq!(leftovers(&dir), Vec::<String>::new(), "missing lockfile");
}

#[test]
fn adding_a_package_cleans_up_after_a_killed_install() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let scenario = &INSTALL_NO_EXCHANGE;
    for (point_idx, fault) in ["no-exchange,swap-aside@2", "no-exchange,swap-placed@2"]
        .into_iter()
        .enumerate()
    {
        for (case_idx, args) in [
            &["--command", "install", "--", "added"][..],
            &["--command", "install", "--", "-D", "added"],
        ]
        .into_iter()
        .enumerate()
        {
            let dir = f.tmp.path().join(format!("add-{point_idx}-{case_idx}"));
            prepare(&f, &dir, scenario);
            let out = f.run(&dir, "install", fault);
            assert_eq!(out.status.code(), Some(KILLED), "{fault} {args:?}");
            assert!(!leftovers(&dir).is_empty(), "{fault} {args:?}");

            let store = dir.with_extension("store");
            let next = f.command(&dir, &store, args, "").output().unwrap();
            assert_ok(&next, &format!("{fault} {args:?}"));
            let answer = parse_single_json_stdout(&next);
            assert_eq!(
                answer["status"].as_str(),
                Some("fallback"),
                "{fault} {args:?}"
            );
            assert_eq!(leftovers(&dir), Vec::<String>::new(), "{fault} {args:?}");
            for file in DOT_FILES {
                assert_eq!(
                    fs::read_to_string(dir.join(file)).ok().as_deref(),
                    Some(file),
                    "{fault} {args:?} lost {file}"
                );
            }
        }
    }
}

#[test]
fn a_recovery_killed_at_any_step_is_finished_by_the_next_install() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);
    let scenario = &INSTALL_NO_EXCHANGE;
    let interrupted = |name: &str| {
        let dir = f.tmp.path().join(name);
        prepare(&f, &dir, scenario);
        let out = f.run(&dir, "install", "no-exchange,swap-placed@2");
        assert_eq!(out.status.code(), Some(KILLED), "{name}");
        dir
    };
    let out = f.run(&interrupted("trace"), "install", "trace");
    let stderr = stderr_str(&out);
    let steps: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: done "))
        .collect();
    assert!(
        steps.contains(&"recovery-claimed@1") && steps.contains(&"dot-entry-moved@1"),
        "{steps:?}"
    );
    for (index, step) in steps.iter().enumerate() {
        let dir = interrupted(&format!("recovery-{index}"));
        let out = f.run(&dir, "install", step);
        assert_eq!(out.status.code(), Some(KILLED), "{step}");
        let problems = check_next_install(&f, &dir, scenario, &expected);
        assert!(problems.is_empty(), "recovery killed at {step}: {problems}");
    }
}
