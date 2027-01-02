use std::os::unix::fs::MetadataExt as _;

use super::{linked_folder_scripts::npmrc_with_recording_shell, *};

const CLI: &str = "#!/usr/bin/env node\n";
pub(super) const FOLDER: &str = "packages/ws";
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

pub(super) fn locked(h: &Harness, name: &str, files: Files) -> Files {
    let dir = h.dir(name);
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    if !active_npm_saves_link_target_name() {
        h.npm(&dir, false, &["install", "--package-lock-only"]);
    }
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let locked = ("package-lock.json".to_owned(), lockfile);
    files.into_iter().chain([locked]).collect()
}

type LabeledStep = (&'static str, fn(&Path), &'static str, &'static str);

pub(super) struct Step<'a> {
    pub(super) label: &'a str,
    pub(super) files: &'a Files,
    pub(super) before: fn(&Path),
    pub(super) command: &'a str,
    pub(super) path: &'a str,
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
            label: "folder moved to devDependencies, lockfile left behind",
            files: &new,
            before: |dir| {
                let path = dir.join("package.json");
                let mut manifest: Value =
                    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                let moved = manifest["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("ws")
                    .unwrap();
                manifest["devDependencies"]["ws"] = moved;
                fs::write(path, manifest.to_string()).unwrap();
            },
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

pub(super) fn run_as_npm_does(h: &Harness, name: &str, steps: &[Step<'_>]) {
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
        for file in ["", "cli.js", "node_modules", "node_modules/shared"] {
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

#[test]
fn a_folder_outside_the_project_stays_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let outer = json!({
        "name": "outer",
        "version": "2.0.0",
        "license": "MIT",
        "scripts": { "test": "true" },
        "dependencies": { "shared": "^1.0.0" },
        "devDependencies": { "keep": "^1.0.0" },
    });
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": {
            "outer": "file:..",
            "shared": "^2.0.0",
            "sibling": "file:../libs/sibling",
        },
    });
    let sibling =
        json!({ "name": "sibling", "version": "1.0.0", "devDependencies": { "nope": "1.0.0" } });
    let files: Files = vec![
        ("package.json".to_owned(), outer.to_string()),
        ("index.js".to_owned(), String::new()),
        ("libs/sibling/package.json".to_owned(), sibling.to_string()),
        ("app/package.json".to_owned(), manifest.to_string()),
    ];
    let lay_out = |name: &str| {
        let dir = h.dir(name);
        write_project(&dir, &files);
        fs::rename(dir.join(".npmrc"), dir.join("app/.npmrc")).unwrap();
        dir
    };
    let locked = lay_out("locked");
    let app = locked.join("app");
    let saves_target_name = active_npm_saves_link_target_name();
    h.npm(&app, false, &["install", "--package-lock-only"]);
    if !saves_target_name {
        h.npm(&app, false, &["install", "--package-lock-only"]);
    }
    let lockfile = fs::read_to_string(app.join("package-lock.json")).unwrap();
    assert!(lockfile.contains("\"..\": {"), "{lockfile}");
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| {
        let dir = lay_out(side);
        fs::write(dir.join("app/package-lock.json"), &lockfile).unwrap();
        dir
    });
    let add = |dir: &Path, file: &str| {
        let file = dir.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "{}").unwrap();
    };
    let after_fresh_resolve = if saves_target_name {
        "done"
    } else {
        "fallback"
    };
    let steps: [LabeledStep; 5] = [
        ("fresh", |_| {}, "ci", "done"),
        ("unchanged", |_| {}, "install", "noop"),
        (
            "without a tree",
            |dir| fs::remove_dir_all(dir.join("app/node_modules")).unwrap(),
            "install",
            "done",
        ),
        (
            "without a lockfile",
            |dir| {
                fs::remove_dir_all(dir.join("app/node_modules")).unwrap();
                fs::remove_file(dir.join("app/package-lock.json")).unwrap();
            },
            "install",
            after_fresh_resolve,
        ),
        ("again", |_| {}, "ci", after_fresh_resolve),
    ];
    for with_packages in [false, true] {
        for (label, before, command, path) in &steps {
            let [plain, fast] = [(&vanilla, false), (&hooked, true)].map(|(dir, hook)| {
                if with_packages {
                    add(dir, "node_modules/shared/package.json");
                    add(dir, "libs/sibling/node_modules/other/package.json");
                }
                before(dir);
                h.npm(&dir.join("app"), hook, &[command])
            });
            let stderr = stderr_str(&fast);
            if !with_packages {
                let taken = format!("fast-path status={path}");
                assert!(stderr.contains(&taken), "{label}: {stderr}");
            }
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {stderr}");
            assert_projects_match(&vanilla.join("app"), &hooked.join("app"));
            for folder in ["libs", "node_modules"] {
                assert_trees_match_npm(
                    &snapshot_tree(&vanilla.join(folder)),
                    &snapshot_tree(&hooked.join(folder)),
                );
            }
            assert_eq!(hooked.join("node_modules").exists(), with_packages);
        }
    }
}

#[test]
fn an_omitted_folder_loses_its_redundant_name_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": { "keep": "^1.0.0" },
        "devDependencies": { "ws": format!("file:{FOLDER}") },
    });
    let folder = json!({ "name": "ws", "version": "1.0.0" });
    let files = vec![
        ("package.json".to_owned(), manifest.to_string()),
        (format!("{FOLDER}/package.json"), folder.to_string()),
    ];
    let files = locked(&h, "named", files);
    let unnamed = format!("\"{FOLDER}\": {{\n");
    let named: Files = files
        .into_iter()
        .map(|(file, text)| {
            let with_name = text.replace(&unnamed, &format!("{unnamed}      \"name\": \"ws\",\n"));
            assert_eq!(with_name != text, file == "package-lock.json", "{text}");
            (file, with_name)
        })
        .collect();
    let [vanilla, hooked] = ["named-vanilla", "named-hooked"].map(|side| h.dir(side));
    for (args, path) in [
        (["ci", "--omit=dev"], "done"),
        (["install", "--omit=dev"], "noop"),
    ] {
        for dir in [&vanilla, &hooked] {
            write_project(dir, &named);
        }
        let plain = h.npm(&vanilla, false, &args);
        let fast = h.npm(&hooked, true, &args);
        let stderr = stderr_str(&fast);
        assert!(
            stderr.contains(&format!("fast-path status={path}")),
            "{args:?}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{args:?}");
        assert_projects_match(&vanilla, &hooked);
    }
}

#[test]
fn deprecated_folders_and_workspaces_warn_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let folder = |name: &str, deprecated: Value| {
        json!({ "name": name, "version": "1.0.0", "deprecated": deprecated }).to_string()
    };
    let workspaces = vec![
        (
            "packages/used/package.json".to_owned(),
            folder("used", json!("first line\nsecond line")),
        ),
        (
            "packages/other/package.json".to_owned(),
            folder("@demo/other", json!("old")),
        ),
    ];
    let manifest = |more: Value| {
        let mut manifest = json!({
            "name": "in-place",
            "version": "1.0.0",
            "deprecated": "the project too",
            "workspaces": ["packages/*"],
            "dependencies": { "keep": "^1.0.0", "used": "1.0.0" },
        });
        for (name, spec) in more.as_object().unwrap() {
            manifest["dependencies"][name] = spec.clone();
        }
        ("package.json".to_owned(), manifest.to_string())
    };
    let links = json!({ "lib": format!("file:{PLAIN}"), "self": "file:." });
    let unnamed = json!({ "deprecated": true }).to_string();
    let hoisted = [
        vec![manifest(links), (format!("{PLAIN}/package.json"), unnamed)],
        workspaces.clone(),
    ];
    let linked = [vec![manifest(json!({}))], workspaces];

    let warnings = |out: &Output| {
        let mut lines: Vec<String> = stderr_str(out)
            .lines()
            .filter(|line| line.starts_with("npm warn"))
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };
    let run = |strategy: Strategy, files: Files, steps: &[(&str, &str, usize)]| {
        let name = format!("{strategy:?}");
        let files = locked(&h, &format!("{name}-lock"), files);
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| {
            let dir = h.dir_for(&format!("{name}-{side}"), strategy);
            write_project(&dir, &files);
            dir
        });
        for (command, path, lines) in steps {
            let plain = warnings(&h.npm(&vanilla, false, &[command]));
            let fast = h.npm(&hooked, true, &[command]);
            let log = stderr_str(&fast);
            assert!(
                log.contains(&format!("fast-path status={path}")),
                "{name} {command}: {log}"
            );
            assert_eq!(plain.len(), *lines, "{name} {command}: {plain:?}");
            assert_eq!(warnings(&fast), plain, "{name} {command}: {log}");
            assert_projects_match(&vanilla, &hooked);
        }
    };
    run(
        Strategy::Hoisted,
        hoisted.concat(),
        &[("ci", "done", 5), ("install", "noop", 0)],
    );
    if active_npm_supports_modern_linked_layout() {
        run(
            Strategy::Linked,
            linked.concat(),
            &[("ci", "done", 1), ("install", "noop", 1)],
        );
    }
}

#[test]
fn folders_with_unreviewed_scripts_warn_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let folder = json!({
        "name": "@demo/tool",
        "version": "1.0.0",
        "scripts": { "postinstall": "node -e 0", "prepare": "node -e 1" },
    });
    let links = json!({ "first": "file:tools/dir", "second": "file:tools/dir" });
    let project = |name: &str, section: &str| {
        let manifest = json!({ "name": "in-place", "version": "1.0.0", section: links });
        let files = vec![
            (".npmrc".to_owned(), npmrc_with_recording_shell(&h)),
            ("package.json".to_owned(), manifest.to_string()),
            ("tools/dir/package.json".to_owned(), folder.to_string()),
            ("tools/dir/binding.gyp".to_owned(), "{}\n".to_owned()),
        ];
        locked(&h, name, files)
    };
    for (name, files, args, scripts) in [
        (
            "linked",
            project("linked", "dependencies"),
            vec!["ci"],
            "install: node-gyp rebuild; postinstall: node -e 0; prepare: node -e 1",
        ),
        (
            "omitted",
            project("omitted", "devDependencies"),
            vec!["ci", "--omit=dev"],
            "postinstall: node -e 0; prepare: node -e 1; install: node-gyp rebuild",
        ),
    ] {
        let [plain, fast] = [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
            let dir = h.dir(&format!("{name}-{side}"));
            write_project(&dir, &files);
            h.npm(&dir, hook, &args)
        });
        let stderr = stderr_str(&fast);
        assert!(stderr.contains("fast-path status=done"), "{name}: {stderr}");
        assert_eq!(
            scripts_to_review(&fast),
            scripts_to_review(&plain),
            "{name}"
        );
        assert_eq!(
            stderr.contains(&format!("dir@1.0.0 ({scripts})")),
            active_npm_has_script_policy(),
            "{name}: {stderr}"
        );
    }
}
