use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use super::*;

const SWITCHING: &str = "npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: this node_modules shares";
const STILL_SHARED: &str = "npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: files in this \
                            node_modules may still be shared";
const DEEPER: &str = "node_modules/keep/dist/node_modules/deeper/index.js";

struct Trees {
    vanilla: PathBuf,
    hooked: PathBuf,
    elsewhere: PathBuf,
}

impl Trees {
    fn installed_with_hardlinks(
        h: &Harness,
        label: &str,
        strategy: Strategy,
        from: &Files,
    ) -> Self {
        let trees = Self {
            vanilla: h.dir_for(&format!("{label}-vanilla"), strategy),
            hooked: h.dir_for(&format!("{label}-hooked"), strategy),
            elsewhere: h.tmp.path().join(format!("{label}-elsewhere.js")),
        };
        fs::write(&trees.elsewhere, "deeper\n").unwrap();
        fs::set_permissions(&trees.elsewhere, fs::Permissions::from_mode(0o444)).unwrap();
        for (dir, hook) in [(&trees.vanilla, false), (&trees.hooked, true)] {
            write_project(dir, from);
            h.npm(dir, hook, &["ci"]);
            let deeper = dir.join(DEEPER);
            fs::create_dir_all(deeper.parent().unwrap()).unwrap();
            if hook {
                fs::hard_link(&trees.elsewhere, deeper).unwrap();
            } else {
                fs::write(deeper, "deeper\n").unwrap();
            }
            fs::write(dir.join("node_modules/keep/README.md"), "edited\n").unwrap();
            add_build_output(dir);
        }
        assert_eq!(fs::metadata(&trees.elsewhere).unwrap().nlink(), 2);
        trees
    }

    fn install(&self, h: &Harness, label: &str, args: &[&str], envs: &[(&str, &str)]) -> String {
        let plain = h.npm(&self.vanilla, false, args);
        let out = private_npm(h, &self.hooked, args, envs);
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{label}: {stderr}");
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        assert_projects_match(&self.vanilla, &self.hooked);
        stderr
    }

    fn assert_own_files(&self, label: &str) {
        assert_eq!(
            shared_or_read_only(&self.hooked),
            Vec::<PathBuf>::new(),
            "{label}"
        );
        assert_eq!(
            fs::read_to_string(&self.elsewhere).unwrap(),
            "deeper\n",
            "{label}"
        );
        for folder in [&self.hooked, &self.hooked.join("node_modules")] {
            let left: Vec<_> = fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.contains("npm-reflink"))
                .collect();
            assert_eq!(left, Vec::<String>::new(), "{label}");
        }
    }
}

fn private_npm(h: &Harness, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    h.npm_cmd(dir, true)
        .env("NPM_REFLINK_HARDLINKS", "0")
        .envs(envs.iter().copied())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn turning_hardlinks_off_gives_the_whole_tree_its_own_files_once() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    let only_manifest = vec![new[0].clone()];
    for (label, strategy, to, args, warnings) in [
        ("nothing", Strategy::Hoisted, &old, &["install"][..], 1),
        ("changes", Strategy::Hoisted, &new, &["install"], 1),
        ("linked", Strategy::Linked, &new, &["install"], 1),
        (
            "npm-resolves",
            Strategy::Hoisted,
            &only_manifest,
            &["install", "--silent"],
            0,
        ),
    ] {
        let trees = Trees::installed_with_hardlinks(&h, label, strategy, &old);
        if label == "nothing" {
            let shared = shared_or_read_only(&trees.hooked);
            for flag in ["--dry-run", "--package-lock-only"] {
                let out = private_npm(&h, &trees.hooked, &["install", flag], &[]);
                let stderr = stderr_str(&out);
                assert!(!stderr.contains(SWITCHING), "{flag}: {stderr}");
                assert_eq!(shared_or_read_only(&trees.hooked), shared, "{flag}");
            }
        }
        for dir in [&trees.vanilla, &trees.hooked] {
            write_project(dir, to);
        }
        let stderr = trees.install(&h, label, args, &[]);
        assert_eq!(
            stderr.matches(SWITCHING).count(),
            warnings,
            "{label}: {stderr}"
        );
        assert!(!stderr.contains(STILL_SHARED), "{label}: {stderr}");
        trees.assert_own_files(label);

        let stderr = trees.install(&h, label, &["install"], &[]);
        assert!(!stderr.contains(SWITCHING), "{label}: {stderr}");
        assert!(
            stderr.contains("own files: recorded") || stderr.contains("\"recorded\":true"),
            "{label}: {stderr}"
        );
        trees.assert_own_files(label);
    }
}

#[test]
fn a_switch_that_stops_halfway_says_so_and_the_next_install_finishes_it() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    for (label, fault, why) in [
        (
            "disk-full",
            "shared-file-copied@1=ENOSPC",
            Some("no space left"),
        ),
        ("worker-killed", "shared-file-replaced@1", Some("stopped")),
        ("npm-killed", "shared-file-replaced@1=KILL_BOTH", None),
    ] {
        let trees = Trees::installed_with_hardlinks(&h, label, Strategy::Hoisted, &old);
        let faults = [("NPM_REFLINK_TEST_FAULT", fault)];
        if let Some(why) = why {
            let stderr = trees.install(&h, label, &["install"], &faults);
            let told = stderr
                .lines()
                .find(|line| line.starts_with(STILL_SHARED))
                .unwrap_or_else(|| panic!("{label}: {stderr}"));
            assert!(told.contains(why), "{label}: {told}");
        } else {
            let out = private_npm(&h, &trees.hooked, &["install"], &faults);
            assert!(!out.status.success(), "{label}: {}", stderr_str(&out));
        }
        assert_eq!(
            fs::read_to_string(&trees.elsewhere).unwrap(),
            "deeper\n",
            "{label}"
        );

        trees.install(&h, label, &["install"], &[]);
        trees.assert_own_files(label);
    }
}

#[test]
fn updates_with_private_files_stay_private_and_match_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-one", ONE_TOOL);
    let two = h.project_files("gen-two", TWO_TOOLS);
    let own_scripts = with_own_script(&one);
    let workspace = with_prepared_workspace(&one);
    let workspace_add = with_prepared_workspace(&two);
    let ignores_every_script = npm_major_version().is_some_and(|major| major >= 11);
    let trees = Trees {
        vanilla: h.dir("private-vanilla"),
        hooked: h.dir("private-hooked"),
        elsewhere: h.tmp.path().join("elsewhere.js"),
    };
    fs::write(&trees.elsewhere, "deeper\n").unwrap();
    for (label, files, command_missing, command) in [
        ("first", &one, false, "ci"),
        ("add", &two, false, "install"),
        ("remove", &one, false, "install"),
        ("command-missing", &two, true, "install"),
        ("own-scripts", &own_scripts, false, "install"),
        ("own-scripts-add", &two, false, "install"),
        ("workspace", &workspace, false, "install"),
        ("workspace-add", &workspace_add, false, "install"),
    ] {
        for dir in [&trees.vanilla, &trees.hooked] {
            write_project(dir, files);
            if command_missing {
                fs::remove_file(dir.join("node_modules/tool-a/cli.js")).unwrap();
                let hidden = fs::metadata(dir.join("node_modules/.package-lock.json")).unwrap();
                fs::File::open(dir.join("node_modules/tool-a"))
                    .unwrap()
                    .set_modified(hidden.modified().unwrap() + Duration::from_secs(60))
                    .unwrap();
            }
        }
        let args: &[&str] = if label.starts_with("workspace") {
            &[command, "--ignore-scripts"]
        } else {
            &[command]
        };
        let stderr = trees.install(&h, label, args, &[]);
        assert!(!stderr.contains(SWITCHING), "{label}: {stderr}");
        assert_eq!(
            stderr.contains("in-place update: added="),
            matches!(label, "add" | "remove" | "own-scripts" | "own-scripts-add")
                || (label == "workspace-add" && ignores_every_script),
            "{label}: {stderr}"
        );
        if label != "first" && !command_missing {
            assert!(
                stderr.contains("own files: recorded") || stderr.contains("\"recorded\":true"),
                "{label}: {stderr}"
            );
        }
        trees.assert_own_files(label);
    }
    for dir in [&trees.vanilla, &trees.hooked] {
        let prepared = fs::read_to_string(dir.join("packages/ws/prepared")).unwrap_or_default();
        let runs = if ignores_every_script { "" } else { "1 1 " };
        assert_eq!(prepared, runs, "{}", dir.display());
    }
}

const EDITS_FILES: &str = r#"
const fs = require('fs');
for (const file of ['index.js', 'dist/node_modules/deeper/index.js', 'build/tool']) {
  const path = `node_modules/keep/${file}`;
  if (process.argv[2]) fs.chmodSync(path, 0o644);
  fs.appendFileSync(path, 'edited\n');
}
"#;

fn with_script_that_edits(files: &Files, event: &str, script: &str) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest["scripts"] = json!({ event: script });
    files[0].1 = serde_json::to_string_pretty(&manifest).unwrap() + "\n";
    files.push(("edit.js".to_owned(), EDITS_FILES.to_owned()));
    files
}

fn script_ran(dir: &Path) -> bool {
    fs::read_to_string(dir.join("node_modules/keep/index.js"))
        .unwrap()
        .ends_with("edited\n")
}

fn share_files_with(other: &Path, dir: &Path, hooked: bool) {
    add_build_output(dir);
    for (from, to) in [
        ("node_modules/changer/index.js", DEEPER),
        (
            "node_modules/changer/package.json",
            "node_modules/keep/build/tool",
        ),
    ] {
        let to = dir.join(to);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        if hooked {
            fs::hard_link(other.join(from), to).unwrap();
        } else {
            fs::copy(dir.join(from), to).unwrap();
        }
    }
}

#[test]
fn a_projects_own_scripts_edit_no_file_another_project_uses() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", &[OLD, &[("added", "^1.0.0")]].concat());
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    let others = snapshot_tree(&other.join("node_modules"));
    for (label, to, event, command) in [
        ("unchanged", &old, "postinstall", "install"),
        ("added", &new, "postinstall", "install"),
        ("before", &new, "preinstall", "install"),
        ("rebuild", &old, "postinstall", "rebuild"),
    ] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{label}-{side}")));
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, &old);
            h.npm(dir, hook, &["ci"]);
            share_files_with(&other, dir, hook);
            write_project(dir, &with_script_that_edits(to, event, "node edit.js"));
        }
        let plain = h.npm(&vanilla, false, &[command]);
        let out = h.npm(&hooked, true, &[command]);
        let stderr = stderr_str(&out);
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        assert!(!stderr.contains("npm warn"), "{label}: {stderr}");
        let npm_runs_it = label != "rebuild" || npm_major_version() < Some(12);
        assert_eq!(script_ran(&vanilla), npm_runs_it, "{label}: {stderr}");
        assert_eq!(script_ran(&hooked), npm_runs_it, "{label}: {stderr}");
        if !npm_runs_it {
            continue;
        }
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label}: another project's files changed"
        );
        assert_projects_match(&vanilla, &hooked);
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "{label}: {stderr}"
        );
        if label == "added" {
            let out = h.npm(&hooked, true, &["install"]);
            let stderr = stderr_str(&out);
            assert!(stderr.contains("own files: recorded"), "{label}: {stderr}");
        }
    }
}

#[test]
fn files_a_full_disk_leaves_shared_are_checked_after_the_scripts() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", &[OLD, &[("added", "^1.0.0")]].concat());
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    for (label, to, command) in [
        ("unchanged", &old, "install"),
        ("added", &new, "install"),
        ("rebuild", &old, "rebuild"),
    ] {
        let dir = h.dir(label);
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        share_files_with(&other, &dir, true);
        let script = "node edit.js writable";
        write_project(&dir, &with_script_that_edits(to, "postinstall", script));
        let out = h
            .npm_cmd(&dir, true)
            .env("NPM_REFLINK_TEST_FAULT", "shared-file-copied=ENOSPC")
            .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
            .env(ENTRY_CHECK_IDLE_ENV, "1")
            .arg(command)
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{label}: {stderr}");
        if label == "added" {
            assert!(
                stderr.contains("[npm-reflink] in-place update: added=1")
                    && stderr.contains("fast-path status=done"),
                "{label}: expected Fast-Path in-place update: {stderr}"
            );
        }
        assert_eq!(
            stderr.contains("no space left"),
            script_ran(&dir),
            "{label}: {stderr}"
        );
        assert!(!stderr.contains("npm warn"), "{label}: {stderr}");

        let edited = || {
            store_entry_dirs(&h.tmp.path().join("store"))
                .iter()
                .any(|entry| {
                    fs::read_to_string(entry.join("index.js"))
                        .is_ok_and(|text| text.ends_with("edited\n"))
                })
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while edited() {
            assert!(
                Instant::now() < deadline,
                "{label}: the store keeps an edit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

const KEEP: &str = "node_modules/keep/index.js";
const EDIT_KEEP: &str = "cd ../.. && echo edited >> node_modules/keep/index.js";
const UNLOCK_AND_EDIT_KEEP: &str = "cd ../.. && chmod u+w node_modules/keep/index.js && \
                                    echo edited >> node_modules/keep/index.js";

fn with_prepare(files: &Files, script: &str) -> Files {
    let mut files = files.clone();
    let (_, text) = files
        .iter_mut()
        .find(|(path, _)| path == "packages/ws/package.json")
        .unwrap();
    let mut manifest: Value = serde_json::from_str(text).unwrap();
    manifest["scripts"] = json!({ "prepare": script });
    *text = manifest.to_string();
    files
}

fn with_file_dependency_for_workspace(files: &Files) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest.as_object_mut().unwrap().remove("workspaces");
    manifest["dependencies"]["ws"] = json!("file:packages/ws");
    files[0].1 = manifest.to_string();
    files.retain(|(path, _)| path != "package-lock.json");
    files
}

#[test]
fn a_prepare_npm_runs_with_ignored_scripts_edits_no_file_another_project_uses() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let added = h.workspace_files("gen-added", &[("added", "^1.0.0")]);
    let folder = with_file_dependency_for_workspace(&old);
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    fs::set_permissions(other.join(KEEP), fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(other.join(KEEP), h.tmp.path().join("keep.js")).unwrap();
    let others = snapshot_tree(&other.join("node_modules"));
    for (label, from, to, script, command, repeated) in [
        ("fresh", &old, &old, EDIT_KEEP, "ci", false),
        ("added", &old, &added, UNLOCK_AND_EDIT_KEEP, "install", true),
        ("folder", &folder, &folder, EDIT_KEEP, "rebuild", false),
    ] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{label}-{side}")));
        let run = |dir: &Path, hook: bool| {
            let out = h
                .npm_cmd(dir, hook)
                .env("npm_config_audit", "true")
                .args([command, "--ignore-scripts"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{label}: {}", stderr_str(&out));
            out
        };
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, from);
            h.npm(dir, hook, &["install"]);
            if hook {
                fs::remove_file(dir.join(KEEP)).unwrap();
                fs::hard_link(other.join(KEEP), dir.join(KEEP)).unwrap();
            }
            add_build_output(dir);
            write_project(dir, &with_prepare(to, script));
        }
        let plain = run(&vanilla, false);
        let npm_runs_it = script_ran(&vanilla);
        let out = run(&hooked, true);
        let stderr = stderr_str(&out);
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label}: another project's files changed"
        );
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        assert_projects_match(&vanilla, &hooked);
        if npm_runs_it {
            assert_eq!(
                shared_or_read_only(&hooked),
                Vec::<PathBuf>::new(),
                "{label}"
            );
        } else if command != "ci" {
            let links = fs::metadata(hooked.join(KEEP)).unwrap().nlink();
            assert!(links > 1, "{label}: {stderr}");
        }
        assert_eq!(
            stderr.contains(", mutable)"),
            npm_runs_it && command != "rebuild",
            "{label}: {stderr}"
        );
        assert_eq!(
            stderr.contains("\"given\":"),
            npm_runs_it,
            "{label}: {stderr}"
        );
        if repeated && npm_runs_it {
            run(&vanilla, false);
            let stderr = stderr_str(&run(&hooked, true));
            assert!(stderr.contains("\"recorded\":true"), "{label}: {stderr}");
            assert_projects_match(&vanilla, &hooked);
        }
    }
    let later = h.dir("later");
    write_project(&later, &old);
    h.npm(&later, true, &["ci"]);
    assert_trees_match_npm(&snapshot_tree(&later.join("node_modules")), &others);
}

#[test]
fn a_linked_folder_prepare_runs_on_the_fast_path_with_private_files_on_npm_10() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let added = h.workspace_files("gen-added", &[("added", "^1.0.0")]);
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    fs::set_permissions(other.join(KEEP), fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(other.join(KEEP), h.tmp.path().join("keep.js")).unwrap();
    let others = snapshot_tree(&other.join("node_modules"));
    let [vanilla, hooked] = ["fp-vanilla", "fp-hooked"].map(|side| h.dir(side));
    let edited_count = |dir: &Path| {
        fs::read_to_string(dir.join(KEEP))
            .unwrap()
            .matches("edited\n")
            .count()
    };
    let run = |dir: &Path, hook: bool, args: &[&str]| {
        let out = h.npm_cmd(dir, hook).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr_str(&out));
        out
    };
    let npm_runs_prepare = npm_major_version().is_some_and(|major| major < 11);
    let hardlinks_expected = cfg!(target_os = "linux")
        && std::env::var_os("NPM_REFLINK_HARDLINKS").as_deref() != Some(std::ffi::OsStr::new("0"));

    for dir in [&vanilla, &hooked] {
        write_project(dir, &with_prepare(&old, EDIT_KEEP));
    }
    let plain = run(&vanilla, false, &["ci", "--ignore-scripts"]);
    let out = run(&hooked, true, &["ci", "--ignore-scripts"]);
    let stderr = stderr_str(&out);
    assert!(
        stderr.contains("status=done"),
        "expected Fast-Path done on ci: {stderr}"
    );
    assert_eq!(npm_summary(&out), npm_summary(&plain), "ci: {stderr}");
    assert_projects_match(&vanilla, &hooked);
    assert_eq!(
        edited_count(&vanilla),
        usize::from(npm_runs_prepare),
        "ci vanilla"
    );
    assert_eq!(
        edited_count(&hooked),
        usize::from(npm_runs_prepare),
        "ci hooked"
    );
    assert_eq!(
        snapshot_tree(&other.join("node_modules")),
        others,
        "ci: another project's files changed"
    );
    if npm_runs_prepare {
        assert!(stderr.contains("scripts=1"), "ci scripts: {stderr}");
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "ci private files"
        );
    } else {
        assert!(stderr.contains("scripts=0"), "ci scripts: {stderr}");
        if hardlinks_expected {
            assert!(
                fs::metadata(hooked.join(KEEP)).unwrap().nlink() > 1,
                "ci keeps hardlinks on npm 11+: {stderr}"
            );
        }
    }

    let plain = run(&vanilla, false, &["install", "--ignore-scripts"]);
    let out = run(&hooked, true, &["install", "--ignore-scripts"]);
    let stderr = stderr_str(&out);
    assert!(
        stderr.contains("status=noop"),
        "expected Fast-Path noop on repeat install: {stderr}"
    );
    assert_eq!(npm_summary(&out), npm_summary(&plain), "noop: {stderr}");
    assert_projects_match(&vanilla, &hooked);
    let expected_after_noop = usize::from(npm_runs_prepare) * 2;
    assert_eq!(edited_count(&vanilla), expected_after_noop, "noop vanilla");
    assert_eq!(edited_count(&hooked), expected_after_noop, "noop hooked");
    assert_eq!(
        snapshot_tree(&other.join("node_modules")),
        others,
        "noop: another project's files changed"
    );
    if npm_runs_prepare {
        assert!(stderr.contains("scripts=1"), "noop scripts: {stderr}");
        assert!(
            stderr.contains("own files: copied 0 files")
                || stderr.contains("own files: every file is its own")
                || stderr.contains("own files: recorded"),
            "noop has no shared files to copy: {stderr}"
        );
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "noop private files"
        );
    } else {
        assert!(stderr.contains("scripts=0"), "noop scripts: {stderr}");
        if hardlinks_expected {
            assert!(
                fs::metadata(hooked.join(KEEP)).unwrap().nlink() > 1,
                "noop keeps hardlinks on npm 11+: {stderr}"
            );
        }
    }

    for dir in [&vanilla, &hooked] {
        add_build_output(dir);
        write_project(dir, &with_prepare(&added, UNLOCK_AND_EDIT_KEEP));
    }
    let plain = run(&vanilla, false, &["install", "--ignore-scripts"]);
    let out = run(&hooked, true, &["install", "--ignore-scripts"]);
    let stderr = stderr_str(&out);
    assert_eq!(npm_summary(&out), npm_summary(&plain), "add: {stderr}");
    assert_projects_match(&vanilla, &hooked);
    assert_eq!(
        snapshot_tree(&other.join("node_modules")),
        others,
        "add: another project's files changed"
    );
    if npm_runs_prepare {
        assert!(
            stderr.contains("status=fallback"),
            "add falls back on npm 10: {stderr}"
        );
        assert_eq!(edited_count(&hooked), 3, "add hooked");
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "add private files"
        );
    } else {
        assert!(
            stderr.contains("in-place update: added="),
            "add updates in place on npm 11+: {stderr}"
        );
        assert_eq!(edited_count(&hooked), 0, "add hooked");
        if hardlinks_expected {
            assert!(
                fs::metadata(hooked.join(KEEP)).unwrap().nlink() > 1,
                "add keeps hardlinks on npm 11+: {stderr}"
            );
        }
    }

    let local_gen = h.dir("fp-local-gen");
    write_project(&local_gen, &with_file_dependency_for_workspace(&old));
    h.npm(&local_gen, false, &["install", "--package-lock-only"]);
    let mut local_files = with_file_dependency_for_workspace(&old);
    local_files.push((
        "package-lock.json".to_owned(),
        fs::read_to_string(local_gen.join("package-lock.json")).unwrap(),
    ));
    let local_files = with_prepare(&local_files, EDIT_KEEP);
    let [local_vanilla, local_hooked] =
        ["fp-local-vanilla", "fp-local-hooked"].map(|side| h.dir(side));
    for dir in [&local_vanilla, &local_hooked] {
        write_project(dir, &local_files);
    }
    let plain = run(&local_vanilla, false, &["ci", "--ignore-scripts"]);
    let out = run(&local_hooked, true, &["ci", "--ignore-scripts"]);
    let stderr = stderr_str(&out);
    assert!(
        stderr.contains("status=done"),
        "expected Fast-Path done on file: ci: {stderr}"
    );
    assert_eq!(npm_summary(&out), npm_summary(&plain), "file ci: {stderr}");
    assert_projects_match(&local_vanilla, &local_hooked);
    assert_eq!(
        edited_count(&local_vanilla),
        usize::from(npm_runs_prepare),
        "file ci vanilla"
    );
    assert_eq!(
        edited_count(&local_hooked),
        usize::from(npm_runs_prepare),
        "file ci hooked"
    );
    assert_eq!(
        snapshot_tree(&other.join("node_modules")),
        others,
        "file ci: another project's files changed"
    );
    if npm_runs_prepare {
        assert!(stderr.contains("scripts=1"), "file ci scripts: {stderr}");
        assert_eq!(
            shared_or_read_only(&local_hooked),
            Vec::<PathBuf>::new(),
            "file ci private files"
        );
    } else {
        assert!(stderr.contains("scripts=0"), "file ci scripts: {stderr}");
        if hardlinks_expected {
            assert!(
                fs::metadata(local_hooked.join(KEEP)).unwrap().nlink() > 1,
                "file ci keeps hardlinks on npm 11+: {stderr}"
            );
        }
    }

    let plain = run(&local_vanilla, false, &["install", "--ignore-scripts"]);
    let out = run(&local_hooked, true, &["install", "--ignore-scripts"]);
    let stderr = stderr_str(&out);
    assert!(
        stderr.contains("status=noop"),
        "expected Fast-Path noop on repeat file: install: {stderr}"
    );
    assert_eq!(
        npm_summary(&out),
        npm_summary(&plain),
        "file noop: {stderr}"
    );
    assert_projects_match(&local_vanilla, &local_hooked);
    assert_eq!(
        edited_count(&local_vanilla),
        expected_after_noop,
        "file noop vanilla"
    );
    assert_eq!(
        edited_count(&local_hooked),
        expected_after_noop,
        "file noop hooked"
    );
    assert_eq!(
        snapshot_tree(&other.join("node_modules")),
        others,
        "file noop: another project's files changed"
    );
    if npm_runs_prepare {
        assert!(stderr.contains("scripts=1"), "file noop scripts: {stderr}");
        assert_eq!(
            shared_or_read_only(&local_hooked),
            Vec::<PathBuf>::new(),
            "file noop private files"
        );
    } else {
        assert!(stderr.contains("scripts=0"), "file noop scripts: {stderr}");
        if hardlinks_expected {
            assert!(
                fs::metadata(local_hooked.join(KEEP)).unwrap().nlink() > 1,
                "file noop keeps hardlinks on npm 11+: {stderr}"
            );
        }
    }

    let later = h.dir("fp-later");
    write_project(&later, &old);
    h.npm(&later, true, &["ci"]);
    assert_trees_match_npm(&snapshot_tree(&later.join("node_modules")), &others);
}
