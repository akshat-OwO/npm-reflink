use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use super::*;

const KEEP: &str = "node_modules/keep/index.js";
const EDIT_KEEP: &str = "cd ../.. && echo edited >> node_modules/keep/index.js";
const UNLOCK_AND_EDIT_KEEP: &str = "cd ../.. && chmod u+w node_modules/keep/index.js && \
                                    echo edited >> node_modules/keep/index.js";

fn with_folder_script(files: &Files, event: &str, script: &str) -> Files {
    let mut files = files.clone();
    let (_, text) = files
        .iter_mut()
        .find(|(path, _)| path == "packages/ws/package.json")
        .unwrap();
    let mut manifest: Value = serde_json::from_str(text).unwrap();
    manifest["scripts"] = json!({ event: script });
    *text = manifest.to_string();
    files
}

fn with_file_dependency_for_workspace(files: &Files, allow_scripts: bool) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest.as_object_mut().unwrap().remove("workspaces");
    manifest["dependencies"]["ws"] = json!("file:packages/ws");
    if allow_scripts {
        manifest["allowScripts"] = json!({ "file:packages/ws": true });
    }
    files[0].1 = manifest.to_string();
    files.retain(|(path, _)| path != "package-lock.json");
    files
}

fn shares_files_on_linux() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("NPM_REFLINK_HARDLINKS").as_deref() != Some(std::ffi::OsStr::new("0"))
}

struct FolderScript<'a> {
    label: &'a str,
    from: &'a Files,
    to: &'a Files,
    event: &'a str,
    script: &'a str,
    command: &'a str,
    audit: bool,
    extracts_private: bool,
    copies_ahead: bool,
    repeated: bool,
}

fn assert_folder_scripts_edit_only_their_project(h: &Harness, old: &Files, cases: &[FolderScript]) {
    let other = h.dir("other");
    write_project(&other, old);
    h.npm(&other, true, &["ci"]);
    fs::set_permissions(other.join(KEEP), fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(other.join(KEEP), h.tmp.path().join("keep.js")).unwrap();
    let others = snapshot_tree(&other.join("node_modules"));
    for case in cases {
        let label = case.label;
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{label}-{side}")));
        let run = |dir: &Path, hook: bool| {
            let out = h
                .npm_cmd(dir, hook)
                .env("npm_config_audit", case.audit.to_string())
                .args(case.command.split(' '))
                .output()
                .unwrap();
            assert!(out.status.success(), "{label}: {}", stderr_str(&out));
            out
        };
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, case.from);
            h.npm(dir, hook, &["install"]);
            if hook {
                fs::remove_file(dir.join(KEEP)).unwrap();
                fs::hard_link(other.join(KEEP), dir.join(KEEP)).unwrap();
            }
            add_build_output(dir);
            write_project(dir, &with_folder_script(case.to, case.event, case.script));
        }
        let plain = run(&vanilla, false);
        let npm_runs_it = private_files::script_ran(&vanilla);
        let out = run(&hooked, true);
        let stderr = stderr_str(&out);
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label}: another project's files changed"
        );
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        assert!(
            !stderr.contains("npm warn npm-reflink"),
            "{label}: {stderr}"
        );
        assert_projects_match(&vanilla, &hooked);
        if npm_runs_it {
            assert_eq!(
                shared_or_read_only(&hooked),
                Vec::<PathBuf>::new(),
                "{label}"
            );
        } else if !case.command.starts_with("ci") {
            let links = fs::metadata(hooked.join(KEEP)).unwrap().nlink();
            assert!(links > 1, "{label}: {stderr}");
        }
        assert_eq!(
            stderr.contains(", mutable)"),
            npm_runs_it && case.extracts_private,
            "{label}: {stderr}"
        );
        assert_eq!(
            stderr.contains("\"given\":"),
            npm_runs_it,
            "{label}: {stderr}"
        );
        let copied_ahead = stderr.contains("\"copied\":") && !stderr.contains("\"copied\":0,");
        assert_eq!(
            copied_ahead,
            npm_runs_it && case.copies_ahead && shares_files_on_linux(),
            "{label}: {stderr}"
        );
        if case.repeated && npm_runs_it {
            run(&vanilla, false);
            let stderr = stderr_str(&run(&hooked, true));
            assert!(
                stderr.contains("\"recorded\":true") || stderr.contains("own files: recorded"),
                "{label}: {stderr}"
            );
            assert_projects_match(&vanilla, &hooked);
        }
    }
    let later = h.dir("later");
    write_project(&later, old);
    h.npm(&later, true, &["ci"]);
    assert_trees_match_npm(&snapshot_tree(&later.join("node_modules")), &others);
}

#[test]
fn a_prepare_npm_runs_with_ignored_scripts_edits_no_file_another_project_uses() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let added = h.workspace_files("gen-added", &[("added", "^1.0.0")]);
    let folder = with_file_dependency_for_workspace(&old, false);
    let cases = [
        ("fresh", &old, &old, EDIT_KEEP, "ci --ignore-scripts"),
        (
            "added",
            &old,
            &added,
            UNLOCK_AND_EDIT_KEEP,
            "install --ignore-scripts",
        ),
        (
            "folder",
            &folder,
            &folder,
            EDIT_KEEP,
            "rebuild --ignore-scripts",
        ),
    ]
    .map(|(label, from, to, script, command)| FolderScript {
        label,
        from,
        to,
        event: "prepare",
        script,
        command,
        audit: true,
        extracts_private: label != "folder",
        copies_ahead: label != "fresh",
        repeated: label == "added",
    });
    assert_folder_scripts_edit_only_their_project(&h, &old, &cases);
}

#[test]
fn an_early_copy_that_fails_leaves_prepare_with_private_files_or_unstarted() {
    let runs_prepare_anyway = npm_major_version().is_some_and(|major| major < 11);
    if !assert_npm_available() || !runs_prepare_anyway || !shares_files_on_linux() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    let others = snapshot_tree(&other.join("node_modules"));
    for (label, fault, runs_prepare) in [
        ("disk-full", "shared-file-copied-ahead@1=ENOSPC", true),
        ("worker-killed", "shared-folder-exchanged@1", false),
    ] {
        let dir = h.dir(label);
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        for file in fs::read_dir(other.join("node_modules/keep")).unwrap() {
            let file = file.unwrap();
            let ours = dir.join("node_modules/keep").join(file.file_name());
            fs::remove_file(&ours).unwrap();
            fs::hard_link(file.path(), ours).unwrap();
        }
        write_project(
            &dir,
            &with_folder_script(&old, "prepare", UNLOCK_AND_EDIT_KEEP),
        );
        let rebuild = |fault: &str| {
            h.npm_cmd(&dir, true)
                .env("NPM_REFLINK_TEST_FAULT", fault)
                .args(["rebuild", "--ignore-scripts"])
                .output()
                .unwrap()
        };
        let edits = || {
            let text = fs::read_to_string(dir.join(KEEP)).unwrap();
            text.matches("edited\n").count()
        };

        let out = rebuild(fault);
        let stderr = stderr_str(&out);
        assert!(stderr.contains("worker pid="), "{label}: {stderr}");
        assert_eq!(out.status.success(), runs_prepare, "{label}: {stderr}");
        assert_eq!(edits(), usize::from(runs_prepare), "{label}: {stderr}");

        let stderr = stderr_str(&rebuild(""));
        assert_eq!(edits(), usize::from(runs_prepare) + 1, "{label}: {stderr}");
        assert_eq!(
            shared_or_read_only(&dir),
            Vec::<PathBuf>::new(),
            "{label}: {stderr}"
        );
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label}: another project's files changed"
        );
    }
}

#[test]
fn a_file_folders_scripts_edit_no_file_another_project_uses() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let added = h.workspace_files("gen-added", &[("added", "^1.0.0")]);
    let [folder, added] =
        [&old, &added].map(|files| with_file_dependency_for_workspace(files, true));
    let cases = [
        ("fresh", &folder, "postinstall", EDIT_KEEP, "ci"),
        (
            "unchanged",
            &folder,
            "preinstall",
            UNLOCK_AND_EDIT_KEEP,
            "install",
        ),
        ("added", &added, "prepare", EDIT_KEEP, "install"),
        (
            "rebuild",
            &folder,
            "install",
            UNLOCK_AND_EDIT_KEEP,
            "rebuild",
        ),
    ]
    .map(|(label, to, event, script, command)| FolderScript {
        label,
        from: &folder,
        to,
        event,
        script,
        command,
        audit: false,
        extracts_private: label == "fresh",
        copies_ahead: false,
        repeated: label == "unchanged",
    });
    assert_folder_scripts_edit_only_their_project(&h, &old, &cases);
}

#[test]
fn a_rebuilt_folders_scripts_edit_only_their_project_and_the_folders_own_packages() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let folder = "tools/node_modules/lib";
    let folder_keep = format!("{folder}/{KEEP}");
    let link = format!("file:{folder}");
    let script = format!("echo edited >> {KEEP} && echo edited >> ../../../{KEEP}");
    let files = |scripts: Value| -> Files {
        let deps = json!({ "keep": "^1.0.0" });
        let lib =
            json!({ "name": "lib", "version": "1.0.0", "dependencies": deps, "scripts": scripts });
        let project = json!({
            "name": "in-place",
            "version": "1.0.0",
            "dependencies": { "keep": "^1.0.0", "lib": link },
            "allowScripts": { &link: true },
        });
        vec![
            ("package.json".to_owned(), project.to_string()),
            (format!("{folder}/package.json"), lib.to_string()),
        ]
    };
    let [vanilla, hooked] = [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
        let dir = h.dir(side);
        write_project(&dir, &files(json!({})));
        for installed in [dir.clone(), dir.join(folder)] {
            h.npm(&installed, hook, &["install"]);
        }
        write_project(&dir, &files(json!({ "postinstall": script })));
        dir
    });
    let elsewhere = [KEEP, &folder_keep].map(|keep| {
        let shared = hooked.join(keep);
        let elsewhere = h.tmp.path().join(keep.replace('/', "-"));
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o444)).unwrap();
        fs::hard_link(shared, &elsewhere).unwrap();
        elsewhere
    });
    h.npm(&vanilla, false, &["rebuild"]);
    let stderr = stderr_str(&h.npm(&hooked, true, &["rebuild"]));
    for (keep, elsewhere) in [KEEP, &folder_keep].into_iter().zip(&elsewhere) {
        let text = fs::read_to_string(hooked.join(keep)).unwrap();
        assert!(text.ends_with("edited\n"), "{keep}: {stderr}");
        assert_eq!(text, fs::read_to_string(vanilla.join(keep)).unwrap());
        let other = fs::read_to_string(elsewhere).unwrap();
        assert!(!other.contains("edited"), "{keep}: {stderr}");
    }
    assert_projects_match(&vanilla, &hooked);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join(folder).join("node_modules")),
        &snapshot_tree(&hooked.join(folder).join("node_modules")),
    );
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
    let hardlinks_expected = shares_files_on_linux();

    for dir in [&vanilla, &hooked] {
        write_project(dir, &with_folder_script(&old, "prepare", EDIT_KEEP));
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
        write_project(
            dir,
            &with_folder_script(&added, "prepare", UNLOCK_AND_EDIT_KEEP),
        );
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
    write_project(&local_gen, &with_file_dependency_for_workspace(&old, false));
    h.npm(&local_gen, false, &["install", "--package-lock-only"]);
    let mut local_files = with_file_dependency_for_workspace(&old, false);
    local_files.push((
        "package-lock.json".to_owned(),
        fs::read_to_string(local_gen.join("package-lock.json")).unwrap(),
    ));
    let local_files = with_folder_script(&local_files, "prepare", EDIT_KEEP);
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
