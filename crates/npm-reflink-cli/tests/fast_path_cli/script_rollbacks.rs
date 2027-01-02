use std::{collections::BTreeSet, io::Write as _, process::Stdio};

use serde_json::json;

use super::{interrupted_project::*, interruptions::*, *};

const FIRST_CI: Scenario = Scenario::new("first ci", Start::Nothing, "ci", "");

#[test]
fn a_killed_rollback_of_a_first_ci_leaves_nothing_npm_trusts() {
    script_rollback(&FIRST_CI);
}

#[test]
fn a_killed_rollback_of_a_ci_over_a_tree_leaves_nothing_npm_trusts() {
    script_rollback(&CI);
}

#[test]
fn a_killed_rollback_of_an_install_keeps_dot_entries() {
    script_rollback(&INSTALL);
}

fn steps_of_a_script_rollback(scenario: &Scenario) -> &'static [&'static str] {
    if scenario.start == Start::Nothing {
        return &[
            "rollback-lockfile-removed@1",
            "tree-removed@1",
            "old-tree-removed@1",
            "tree-removed@2",
            "old-tree-removed@2",
        ];
    }
    &[
        "rollback-lockfile-removed@1",
        "staging-created@1",
        "rollback-package-withdrawn@1",
        "rollback-packages-removed@1",
        "rollback-bin-removed@1",
        "rollback-bin-removed@2",
        "staging-created@2",
        "rollback-package-withdrawn@2",
        "rollback-package-withdrawn@3",
        "rollback-package-withdrawn@4",
        "rollback-package-withdrawn@5",
        "rollback-package-withdrawn@6",
        "rollback-package-withdrawn@7",
        "rollback-packages-removed@2",
    ]
}

fn partly_removed_packages(dir: &Path, whole: &Trees) -> Vec<String> {
    let mut partial = BTreeSet::new();
    for (live, whole) in installed(dir).iter().zip(whole) {
        for rel in whole.keys().filter(|rel| !live.contains_key(*rel)) {
            let entry = rel.split('/').next().unwrap();
            if entry != ".bin" && live.contains_key(entry) {
                partial.insert(entry.to_owned());
            }
        }
    }
    partial.into_iter().collect()
}

fn script_rollback(scenario: &Scenario) {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);
    let roll_back = |dir: &Path, fault: &str| {
        prepare(&f, dir, scenario);
        let mut published = f.install(dir, scenario.command)["publishedTrees"].take();
        for tree in published.as_array_mut().unwrap() {
            if tree["path"] == "node_modules" {
                tree["linkedBins"] = json!("nothing");
                tree["skippedParentDirs"] = json!(["node_modules/@skipped"]);
            }
        }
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
        stdin.write_all(published.to_string().as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    let dir = f.tmp.path().join("trace");
    let out = roll_back(&dir, "trace");
    assert_ok(&out, scenario.label);
    assert_eq!(parse_single_json_stdout(&out)["rolledBack"], true);
    let stderr = stderr_str(&out);
    let steps: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: "))
        .filter_map(|line| line.strip_prefix("done ").or(line.strip_prefix("passed ")))
        .collect();
    assert_eq!(steps, steps_of_a_script_rollback(scenario));
    let kept: Vec<Vec<String>> = installed(&dir)
        .iter()
        .map(|tree| tree.keys().cloned().collect())
        .collect();
    let existed = scenario.start != Start::Nothing;
    let links: &[&str] = if existed { &["ws"] } else { &[] };
    assert_eq!(kept, [links, &[]], "{}", scenario.label);
    assert_eq!(leftovers(&dir), Vec::<String>::new(), "{}", scenario.label);
    for tree in TREES {
        assert_eq!(dir.join(tree).exists(), existed, "{}", scenario.label);
    }

    let mut failures = Vec::new();
    for (index, at) in steps.iter().enumerate() {
        for action in ["", "=ENOSPC"] {
            let only_passes = ["old-tree-removed", "rollback-packages-removed"]
                .iter()
                .any(|point| at.starts_with(point));
            if only_passes && !action.is_empty() {
                continue;
            }
            let fault = format!("{at}{action}");
            let dir = f.tmp.path().join(format!("rolled-back-{index}{action}"));
            let out = roll_back(&dir, &fault);
            let mut problems = Vec::new();
            let was_killed = out.status.code() == Some(KILLED);
            if was_killed != action.is_empty() {
                problems.push(format!("ended with {:?}", out.status));
            }
            if was_killed && dir.join("node_modules/.package-lock.json").exists() {
                problems.push("npm still trusts the tree".to_owned());
            }
            let partial = partly_removed_packages(&dir, &expected[0]);
            if !partial.is_empty() {
                problems.push(format!("removed only parts of {partial:?}"));
            }
            let next = check_next_install(&f, &dir, scenario, &expected);
            if !next.is_empty() {
                problems.push(next);
            }
            discard_project(&dir);
            if !problems.is_empty() {
                failures.push(format!(
                    "rollback of {} at {fault}: {}",
                    scenario.label,
                    problems.join("; ")
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
