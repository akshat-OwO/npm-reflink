use super::*;

const WS: &str = "packages/ws/package.json";

fn edit(files: &mut Files, path: &str, change: impl Fn(&mut Value)) {
    let (_, text) = files.iter_mut().find(|(rel, _)| rel == path).unwrap();
    let mut json: Value = serde_json::from_str(text).unwrap();
    change(&mut json);
    *text = serde_json::to_string_pretty(&json).unwrap() + "\n";
}

fn drop_dependencies(manifest: &mut Value, names: &[&str]) {
    let dependencies = manifest["dependencies"].as_object_mut().unwrap();
    dependencies.retain(|name, _| !names.contains(&name.as_str()));
}

fn move_and_widen_dependencies(manifest: &mut Value) {
    drop_dependencies(manifest, &["changer", "gone", "holder"]);
    manifest["dependencies"]["shared"] = json!(">=2.0.0");
    manifest["dependencies"]["leaf"] = json!("^1.0.0");
    manifest["devDependencies"] = json!({ "changer": "1", "holder": "^1.0.0" });
    manifest["optionalDependencies"] = json!({ "gone": "~1.0.0" });
}

fn messages(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|line| {
            !line.starts_with("[npm-reflink]")
                && !line.starts_with("npm-reflink: copy-on-write fallback for devices")
                && !line.contains("A complete log of this run")
                && !line.contains("-debug-0.log")
        })
        .map(str::to_owned)
        .collect()
}

fn root_files(h: &Harness) -> Files {
    h.project_files(
        "gen-root",
        &[
            ("changer", "1.0.0"),
            ("gone", "^1.0.0"),
            ("holder", "^1.0.0"),
            ("keep", "^1.0.0"),
            ("orderer", "^1.0.0"),
            ("parent", "1.0.0"),
            (SCRIPTED, "^1.0.0"),
            ("shared", "^2.0.0"),
        ],
    )
}

fn workspace_files(h: &Harness) -> Files {
    h.workspace_files_with(
        "gen-workspace",
        &[
            ("changer", "1.0.0"),
            ("gone", "^1.0.0"),
            ("holder", "^1.0.0"),
            ("shared", "^2.0.0"),
            ("orderer", "^1.0.0"),
        ],
        &[
            ("keep", "^1.0.0"),
            ("shared", "^1.0.0"),
            ("tool-a", "^1.0.0"),
        ],
    )
}

#[test]
fn ci_follows_manifests_that_npm_accepts_with_an_older_lockfile() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let (root, workspace) = (root_files(&h), workspace_files(&h));
    let with = |files: &Files, path: &str, change: &dyn Fn(&mut Value)| {
        let mut files = files.clone();
        edit(&mut files, path, change);
        files
    };
    let removed = with(&root, "package.json", &|manifest| {
        drop_dependencies(manifest, &["gone", "parent", SCRIPTED]);
    });
    let moved = with(&root, "package.json", &move_and_widen_dependencies);
    let moved_beside_workspace = with(&workspace, "package.json", &move_and_widen_dependencies);
    let mut stale_workspace = with(&workspace, WS, &|manifest| {
        manifest["version"] = json!("2.0.0");
        drop_dependencies(manifest, &["tool-a"]);
    });
    edit(&mut stale_workspace, "package-lock.json", |lock| {
        lock["packages"]["packages/ws"]["dependencies"]["keep"] = json!("undefined1.0.0");
    });
    let mut unnamed_workspace = with(&workspace, WS, &|manifest| {
        manifest["name"] = json!("");
        manifest["engines"] = json!({ "node": "0.10" });
        manifest["bin"] = json!("cli.js");
    });
    for (path, text) in &mut unnamed_workspace {
        if path == "package-lock.json" {
            let workspace_bin = ",\n      \"bin\": {\n        \"ws-tool\": \"cli.js\"\n      }";
            assert!(text.contains(workspace_bin), "{text}");
            *text = text.replace(workspace_bin, "");
        }
    }
    let nameless_workspace = with(&unnamed_workspace, WS, &|manifest| {
        manifest.as_object_mut().unwrap().remove("name");
    });

    let without_dev = ["ci", "--omit=dev"];
    for (case, strategy, files, args) in [
        ("removed", Strategy::Hoisted, &removed, &["ci"][..]),
        ("moved", Strategy::Hoisted, &moved, &["ci"]),
        ("moved-no-dev", Strategy::Hoisted, &moved, &without_dev),
        (
            "beside",
            Strategy::Hoisted,
            &moved_beside_workspace,
            &["ci"],
        ),
        ("stale", Strategy::Hoisted, &stale_workspace, &["ci"]),
        ("unnamed", Strategy::Hoisted, &unnamed_workspace, &["ci"]),
        (
            "unnamed-i",
            Strategy::Hoisted,
            &unnamed_workspace,
            &["install"],
        ),
        ("nameless", Strategy::Hoisted, &nameless_workspace, &["ci"]),
        ("linked-moved", Strategy::Linked, &moved, &["ci"]),
        ("linked-stale", Strategy::Linked, &stale_workspace, &["ci"]),
    ] {
        if strategy == Strategy::Linked && !active_npm_supports_linked_in_place() {
            continue;
        }
        let vanilla = h.dir_for(&format!("{case}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{case}-hooked"), strategy);
        for dir in [&vanilla, &hooked] {
            write_project(dir, files);
        }
        let plain = h.npm(&vanilla, false, args);
        let fast = h.npm(&hooked, true, args);
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            stderr.contains("[npm-reflink] fast-path status=done "),
            "{case} must take the Fast-Path:\n{stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case}");
        assert_eq!(messages(&fast), messages(&plain), "{case}");
        assert_projects_match(&vanilla, &hooked);
    }
}

#[test]
fn ci_reports_npms_own_error_when_the_lockfile_misses_a_dependency() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let workspace = workspace_files(&h);
    for (case, path, name, range) in [
        ("missing", "package.json", "added", "^1.0.0"),
        ("newer", "package.json", "changer", "^2.0.0"),
        ("in-workspace", WS, "tool-z", "^1.0.0"),
    ] {
        let mut files = workspace.clone();
        edit(&mut files, path, |manifest| {
            manifest["dependencies"][name] = json!(range);
            drop_dependencies(manifest, &["gone", "tool-a"]);
        });
        let vanilla = h.dir(&format!("{case}-vanilla"));
        let hooked = h.dir(&format!("{case}-hooked"));
        for dir in [&vanilla, &hooked] {
            write_project(dir, &files);
            fs::create_dir_all(dir.join("node_modules/kept")).unwrap();
        }
        let plain = h.npm_output(&vanilla, false, &["ci"]);
        let fast = h.npm_output(&hooked, true, &["ci"]);
        assert!(!plain.status.success(), "{case}");
        assert_eq!(fast.status.code(), plain.status.code(), "{case}");
        assert_eq!(messages(&fast), messages(&plain), "{case}");
        let left: Vec<_> = fs::read_dir(hooked.join("node_modules"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["kept"], "{case}");
    }
}
