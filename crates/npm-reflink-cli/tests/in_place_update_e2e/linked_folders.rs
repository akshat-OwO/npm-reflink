use std::os::unix::fs::MetadataExt as _;

use super::*;

const CLI: &str = "#!/usr/bin/env node\n";
const FOLDER: &str = "packages/ws";
const PLAIN: &str = "tools/plain";

fn project_with_folders(h: &Harness, name: &str, folder_deps: &Value) -> Files {
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": {
            "changer": "^2.0.0",
            "keep": "^1.0.0",
            "shared": "^2.0.0",
            "ws": format!("file:{FOLDER}"),
        },
        "devDependencies": { "@demo/plain": format!("./{PLAIN}") },
    });
    let folder = json!({
        "name": "ws",
        "version": "1.0.0",
        "bin": { "ws-tool": "cli.js" },
        "dependencies": folder_deps,
    });
    locked(
        h,
        name,
        vec![
            ("package.json".to_owned(), manifest.to_string()),
            (format!("{FOLDER}/package.json"), folder.to_string()),
            (format!("{FOLDER}/cli.js"), CLI.to_owned()),
            (
                format!("{PLAIN}/package.json"),
                json!({ "name": "@demo/plain", "type": "module" }).to_string(),
            ),
        ],
    )
}

fn locked(h: &Harness, name: &str, files: Files) -> Files {
    let dir = h.dir(name);
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let locked = ("package-lock.json".to_owned(), lockfile);
    files.into_iter().chain([locked]).collect()
}

struct Step<'a> {
    label: &'a str,
    files: &'a Files,
    before: fn(&Path),
    command: &'a str,
    path: &'a str,
}

#[test]
fn folders_with_their_own_packages_install_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = project_with_folders(&h, "old", &json!({ "shared": "^1.0.0" }));
    let new = project_with_folders(
        &h,
        "new",
        &json!({ "changer": "^1.0.0", "parent": "1.0.0", "shared": "^1.0.0" }),
    );
    let keep = |_: &Path| {};
    let steps = [
        Step {
            label: "fresh",
            files: &old,
            before: keep,
            command: "ci",
            path: "done",
        },
        Step {
            label: "folder tree left from before",
            files: &old,
            before: |dir| fs::remove_dir_all(dir.join("node_modules")).unwrap(),
            command: "install",
            path: "done",
        },
        Step {
            label: "unchanged",
            files: &old,
            before: keep,
            command: "install",
            path: "noop",
        },
        Step {
            label: "changed folder",
            files: &new,
            before: keep,
            command: "install",
            path: "done",
        },
        Step {
            label: "again",
            files: &new,
            before: keep,
            command: "ci",
            path: "done",
        },
        Step {
            label: "package npm didn't install",
            files: &new,
            before: |dir| {
                let stray = dir.join(FOLDER).join("node_modules/stray");
                fs::create_dir_all(&stray).unwrap();
                fs::write(stray.join("index.js"), "stray\n").unwrap();
            },
            command: "ci",
            path: "fallback",
        },
    ];
    run_as_npm_does(&h, "steps", &steps);
}

fn run_as_npm_does(h: &Harness, name: &str, steps: &[Step<'_>]) {
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{name}-{side}")));
    for step in steps {
        let label = step.label;
        let [plain, fast] = [(&vanilla, false), (&hooked, true)].map(|(dir, hook)| {
            write_project(dir, step.files);
            (step.before)(dir);
            h.npm(dir, hook, &[step.command])
        });
        let stderr = stderr_str(&fast);
        assert!(
            stderr.contains(&format!("fast-path status={}", step.path)),
            "{label}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {stderr}");
        assert_projects_match(&vanilla, &hooked);
        let mode = |file: &str| {
            [&hooked, &vanilla].map(|dir| {
                fs::metadata(dir.join(FOLDER).join(file))
                    .ok()
                    .map(|found| found.mode())
            })
        };
        for file in ["cli.js", "node_modules", "node_modules/shared"] {
            let [ours, npm] = mode(file);
            assert_eq!(ours, npm, "{label}: {file}");
        }
        assert!(!hooked.join(PLAIN).join("node_modules").exists(), "{label}");
    }
}

#[test]
fn packages_that_leave_a_linked_folder_end_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let nested = project_with_folders(&h, "nested", &json!({ "shared": "^1.0.0" }));
    let hoisted = project_with_folders(&h, "hoisted", &json!({ "shared": "^2.0.0" }));
    let keep = |_: &Path| {};
    let step = |label, files, command, path| Step {
        label,
        files,
        before: keep,
        command,
        path,
    };
    run_as_npm_does(
        &h,
        "ci",
        &[
            step("nested", &nested, "ci", "done"),
            step("hoisted", &hoisted, "ci", "done"),
            step("install after ci", &hoisted, "install", "fallback"),
        ],
    );
    run_as_npm_does(
        &h,
        "install",
        &[
            step("nested", &nested, "ci", "done"),
            step("hoisted", &hoisted, "install", "done"),
            step("repeat", &hoisted, "install", "noop"),
        ],
    );
}

#[test]
fn a_failing_script_leaves_a_linked_folder_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": { FRAGILE: "^1.0.0", "shared": "^2.0.0", "ws": format!("file:{FOLDER}") },
        "allowScripts": { FRAGILE: true },
    });
    let folder = json!({
        "name": "ws",
        "version": "1.0.0",
        "dependencies": { "keep": "^1.0.0", "shared": "^1.0.0" },
    });
    let files = locked(
        &h,
        "locked",
        vec![
            ("package.json".to_owned(), manifest.to_string()),
            (format!("{FOLDER}/package.json"), folder.to_string()),
        ],
    );
    let fail: fn(&Path) = |dir| fs::write(dir.join(FAIL), "").unwrap();
    let succeed: fn(&Path) = |dir| fs::remove_file(dir.join(FAIL)).unwrap();
    let step = |label, before, command, path| Step {
        label,
        files: &files,
        before,
        command,
        path,
    };
    let steps = [
        step("no tree yet", fail, "ci", "done"),
        step("nothing fails", succeed, "ci", "done"),
        step("folder has its tree", fail, "ci", "done"),
        step("again without a root tree", fail, "install", "done"),
        step(
            "folder lacks a package",
            |dir| fs::remove_dir_all(dir.join(FOLDER).join("node_modules/shared")).unwrap(),
            "ci",
            "fallback",
        ),
    ];
    let sides = [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
        let dir = h.dir(side);
        write_project(&dir, &files);
        (dir, hook)
    });
    for step in steps {
        let (label, path) = (step.label, step.path);
        let [plain, fast] = sides.each_ref().map(|(dir, hook)| {
            (step.before)(dir);
            h.npm_cmd(dir, *hook)
                .env("NPM_REFLINK_BUILD_CACHE", "0")
                .arg(step.command)
                .output()
                .unwrap()
        });
        let stderr = stderr_str(&fast);
        assert!(
            stderr.contains(&format!("fast-path status={path}")),
            "{label}: {stderr}"
        );
        assert_eq!(fast.status.code(), plain.status.code(), "{label}: {stderr}");
        let [(exists, npm), (kept, ours)] = sides.each_ref().map(|(dir, _)| {
            let tree = dir.join(FOLDER).join("node_modules");
            (tree.exists(), snapshot_tree(&tree))
        });
        assert_eq!(kept, exists, "{label}: {stderr}");
        assert_trees_match_npm(&npm, &ours);
    }
}

fn with_stale_entry(files: &Files, loc: &str, before: &str) -> Files {
    let mut files = files.clone();
    let (_, text) = files
        .iter_mut()
        .find(|(path, _)| path == "package-lock.json")
        .unwrap();
    let next = format!("    \"{before}\": {{\n");
    assert_eq!(text.matches(&next).count(), 1, "{text}");
    let entry = format!(
        r#"    "{loc}": {{
      "name": "three",
      "version": "0.161.0",
      "extraneous": true,
      "license": "MIT",
      "devDependencies": {{
        "chalk": "^5.2.0"
      }}
    }},
"#
    );
    *text = text.replace(&next, &format!("{entry}{next}"));
    files
}

#[test]
fn a_folder_without_a_manifest_installs_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": { "@demo/plain": format!("file:./{PLAIN}/"), "shared": "^2.0.0" },
    });
    let mut files = locked(
        &h,
        "locked",
        vec![
            ("package.json".to_owned(), manifest.to_string()),
            (format!("{PLAIN}/package.json"), "{}".to_owned()),
            (format!("{PLAIN}/index.js"), String::new()),
        ],
    );
    files.retain(|(path, _)| path != &format!("{PLAIN}/package.json"));
    let step = |label, before, command, path| Step {
        label,
        files: &files,
        before,
        command,
        path,
    };
    let keep = |_: &Path| {};
    run_as_npm_does(
        &h,
        "bare",
        &[
            step("fresh", keep, "ci", "done"),
            step("unchanged", keep, "install", "noop"),
            step(
                "without a tree",
                |dir| fs::remove_dir_all(dir.join("node_modules")).unwrap(),
                "install",
                "done",
            ),
            step("again", keep, "ci", "done"),
        ],
    );
}

#[test]
fn entries_of_folders_nothing_links_to_end_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = project_with_folders(&h, "locked", &json!({ "shared": "^1.0.0" }));
    let first = "node_modules/@demo/plain";
    let below = format!("{FOLDER}/gone");
    let nested = format!("{FOLDER}/node_modules/shared");
    for (name, loc, before) in [
        ("outside", "../gone", first),
        ("inside", "gone/x", first),
        ("below", &below, &nested),
    ] {
        let files = with_stale_entry(&files, loc, before);
        let step = |label, before, command, path| Step {
            label,
            files: &files,
            before,
            command,
            path,
        };
        let keep = |_: &Path| {};
        run_as_npm_does(
            &h,
            name,
            &[
                step("fresh", keep, "ci", "done"),
                step(
                    "without a tree",
                    |dir| fs::remove_dir_all(dir.join("node_modules")).unwrap(),
                    "install",
                    "done",
                ),
                step("again", keep, "ci", "done"),
            ],
        );
    }
}
