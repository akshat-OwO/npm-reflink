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
            matches!(label, "add" | "remove" | "own-scripts-add")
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
    let other = h.dir("other");
    write_project(&other, &old);
    h.npm(&other, true, &["ci"]);
    for (label, command) in [("unchanged", "install"), ("rebuild", "rebuild")] {
        let dir = h.dir(label);
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        share_files_with(&other, &dir, true);
        let script = "node edit.js writable";
        write_project(&dir, &with_script_that_edits(&old, "postinstall", script));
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

fn with_file_dependency_for_workspace(files: &Files) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest.as_object_mut().unwrap().remove("workspaces");
    manifest["dependencies"]["ws"] = json!("file:packages/ws");
    manifest["allowScripts"] = json!({ "file:packages/ws": true });
    files[0].1 = manifest.to_string();
    files.retain(|(path, _)| path != "package-lock.json");
    files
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
        let npm_runs_it = script_ran(&vanilla);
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
        if case.repeated && npm_runs_it {
            run(&vanilla, false);
            let stderr = stderr_str(&run(&hooked, true));
            assert!(stderr.contains("\"recorded\":true"), "{label}: {stderr}");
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
    let folder = with_file_dependency_for_workspace(&old);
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
        repeated: label == "added",
    });
    assert_folder_scripts_edit_only_their_project(&h, &old, &cases);
}

#[test]
fn a_file_folders_scripts_edit_no_file_another_project_uses() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.workspace_files("gen-old", &[]);
    let added = h.workspace_files("gen-added", &[("added", "^1.0.0")]);
    let [folder, added] = [&old, &added].map(with_file_dependency_for_workspace);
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
