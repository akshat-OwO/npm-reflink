use std::{collections::BTreeSet, io::Write as _, process::Stdio};

use serde_json::json;

use super::{interrupted_project::*, interruptions::*, *};

const RETRY: Scenario = Scenario::new("install after a failure", Start::OldLinks, "install", "");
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

#[test]
fn a_killed_rollback_of_an_install_over_links_leaves_nothing_npm_trusts() {
    script_rollback(&RETRY);
}

const STEPS_INTO_NO_TREE: [&str; 5] = [
    "rollback-lockfile-removed@1",
    "tree-removed@1",
    "old-tree-removed@1",
    "tree-removed@2",
    "old-tree-removed@2",
];
const STEPS_INTO_A_TREE: [&str; 14] = [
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
];
const STEPS_OF_OLD_LINKS: [&str; 6] = [
    "rollback-link-restored@1",
    "rollback-link-restored@2",
    "rollback-link-restored@3",
    "rollback-link-removed@1",
    "rollback-link-restored@4",
    "rollback-link-restored@5",
];

fn steps_of_a_script_rollback(start: Start) -> Vec<&'static str> {
    match start {
        Start::Nothing => STEPS_INTO_NO_TREE.to_vec(),
        Start::OldLinks => [&STEPS_INTO_A_TREE[..], &STEPS_OF_OLD_LINKS].concat(),
        _ => STEPS_INTO_A_TREE.to_vec(),
    }
}

fn leads_to_an_old_link(rel: &str) -> bool {
    OLD_LINKS.iter().any(|(link, _)| {
        link.strip_prefix(rel)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn partly_removed_packages(dir: &Path, whole: &Trees, start: Start) -> Vec<String> {
    let mut partial = BTreeSet::new();
    for (live, whole) in installed(dir).iter().zip(whole) {
        let present: BTreeSet<&str> = live
            .keys()
            .filter(|rel| start != Start::OldLinks || !leads_to_an_old_link(rel))
            .filter_map(|rel| rel.split('/').next())
            .collect();
        for rel in whole.keys().filter(|rel| !live.contains_key(*rel)) {
            let entry = rel.split('/').next().unwrap();
            if entry != ".bin" && present.contains(entry) {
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
    let mut expected = expected_trees(&f).to_vec();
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
    assert_eq!(steps, steps_of_a_script_rollback(scenario.start));
    let existed = scenario.start != Start::Nothing;
    let links: &[&str] = match scenario.start {
        Start::Nothing => &[],
        Start::OldLinks => &[
            ".bin",
            ".bin/gone",
            ".bin/keep",
            "@added",
            "@added/old",
            "changer",
            "old",
            "ws",
        ],
        _ => &["ws"],
    };
    let [root, folder] = <[_; 2]>::try_from(installed(&dir)).unwrap();
    assert_eq!(root.keys().collect::<Vec<_>>(), links, "{}", scenario.label);
    assert!(folder.is_empty(), "{}", scenario.label);
    if scenario.start == Start::OldLinks {
        for (link, target) in OLD_LINKS {
            let link = dir.join("node_modules").join(link);
            assert_eq!(fs::read_link(link).unwrap(), Path::new(target));
        }
        let mut with_the_old_bin = expected[0].clone();
        with_the_old_bin[0].insert(".bin/gone".to_owned(), root[".bin/gone"].clone());
        expected.push(with_the_old_bin);
    }
    assert_eq!(leftovers(&dir), Vec::<String>::new(), "{}", scenario.label);
    for tree in TREES {
        assert_eq!(dir.join(tree).exists(), existed, "{}", scenario.label);
    }

    let mut failures = Vec::new();
    for (index, at) in steps.iter().enumerate() {
        for action in ["", "=ENOSPC"] {
            let only_passes = [
                "old-tree-removed",
                "rollback-packages-removed",
                "rollback-link-restored",
            ]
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
            let partial = partly_removed_packages(&dir, &expected[0], scenario.start);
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
