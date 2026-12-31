use super::*;

fn folder() -> Value {
    json!({"name": "three", "version": "0.161.0", "extraneous": true, "license": "MIT",
           "devDependencies": {"chalk": "^5.2.0"}})
}

fn project(extra: Value) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = json!({"name": "root", "version": "1.0.0", "dependencies": {"is-number": "7.0.0", "lib": "file:lib"}});
    write_json(&dir.path().join("package.json"), &root);
    write_json(
        &dir.path().join("lib/package.json"),
        &json!({"name": "lib", "version": "1.0.0"}),
    );
    let mut lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "lib": {"version": "1.0.0"},
            "node_modules/is-number": reg_entry("is-number", "7.0.0"),
            "node_modules/lib": {"resolved": "lib", "link": true},
        },
    });
    let packages = lock["packages"].as_object_mut().unwrap();
    packages.extend(extra.as_object().unwrap().clone());
    write_json(&dir.path().join("package-lock.json"), &lock);
    dir
}

fn kept_and_saved(dir: &TempDir, npm: &str, loc: &str) -> (bool, bool) {
    let Eligibility::Eligible(ci) = eval_with_npm(dir.path(), npm, &["ci"]) else {
        panic!("npm {npm} ci falls back for `{loc}`");
    };
    let Eligibility::Eligible(install) = eval_with_npm(dir.path(), npm, &["install"]) else {
        panic!("npm {npm} install falls back for `{loc}`");
    };
    assert!(ci.nodes.iter().all(|node| !node.path.starts_with(loc)));
    let in_tree = |plan: &Plan| plan.orphaned_extraneous == [loc];
    assert_eq!(in_tree(&ci), in_tree(&install), "npm {npm} `{loc}`");
    let saved = install
        .lockfile_save
        .as_ref()
        .is_none_or(|save| save.contents.contains(&format!("\"{loc}\"")));
    (in_tree(&ci), saved)
}

#[test]
fn entries_of_folders_nothing_links_to_follow_the_npm_version() {
    for (loc, npm, kept) in [
        ("../gone", "10.9.11", true),
        ("../gone", "11.14.1", true),
        ("../gone", "11.15.0", false),
        ("../gone", "12.2.3", false),
        ("gone/x", "10.9.11", true),
        ("gone/x", "11.16.0", false),
        ("gone/x", "12.2.3", false),
        ("lib/sub", "10.9.11", true),
        ("lib/sub", "11.16.0", false),
        ("lib/sub", "11.17.0", true),
        ("lib/sub", "12.2.3", true),
    ] {
        let dir = project(json!({loc: folder()}));
        assert_eq!(
            kept_and_saved(&dir, npm, loc),
            (kept, kept),
            "npm {npm} `{loc}`"
        );
    }
}

#[test]
fn packages_below_an_unlinked_folder_outside_the_project_are_never_planned() {
    let dir = project(json!({
        "../gone": folder(),
        "../gone/node_modules/is-odd": extraneous_entry("is-odd", "3.0.1"),
    }));
    for (npm, command) in [
        ("10.9.11", "ci"),
        ("10.9.11", "install"),
        ("11.11.0", "ci"),
        ("12.2.3", "ci"),
        ("12.2.3", "install"),
    ] {
        match eval_with_npm(dir.path(), npm, &[command]) {
            Eligibility::Eligible(plan) => {
                assert!(plan.nodes.iter().all(|node| !node.path.starts_with("..")));
                assert!(command == "install" || npm == "12.2.3", "npm {npm}");
            }
            Eligibility::Ineligible(reason) => {
                assert!(
                    matches!(reason, IneligibleReason::InvalidLocation { .. }),
                    "{reason:?}"
                );
            }
        }
    }
}

#[test]
fn a_linked_folder_outside_the_project_still_falls_back() {
    let mut linked = folder();
    linked.as_object_mut().unwrap().remove("extraneous");
    let dir = project(json!({"../gone": linked}));
    for npm in ["10.9.11", "12.2.3"] {
        assert!(matches!(
            eval_with_npm(dir.path(), npm, &["ci"]),
            Eligibility::Ineligible(_)
        ));
    }
}

#[test]
fn a_linked_folder_without_a_manifest_needs_an_empty_entry() {
    for (entry, eligible) in [(json!({}), true), (json!({"version": "1.0.0"}), false)] {
        let dir = project(json!({"lib": entry}));
        fs::remove_file(dir.path().join("lib/package.json")).unwrap();
        for command in ["ci", "install"] {
            let decision = eval_with_npm(dir.path(), "12.2.3", &[command]);
            assert_eq!(decision.is_eligible(), eligible, "{decision:?}");
        }
    }
}

#[test]
fn an_optional_folder_with_install_scripts_falls_back_when_they_would_run() {
    let ci = &["ci"][..];
    let ignored = &["ci", "--ignore-scripts"][..];
    let allowed = &["ci", "--dangerously-allow-all-scripts"][..];
    for (npm, event, optional, args, eligible) in [
        ("10.9.11", "postinstall", true, ci, false),
        ("11.21.3", "postinstall", true, ci, false),
        ("12.2.3", "postinstall", true, ci, true),
        ("12.2.3", "postinstall", true, allowed, false),
        ("10.9.11", "prepare", true, ci, false),
        ("11.21.3", "prepare", true, ci, false),
        ("12.2.3", "prepare", true, ci, true),
        ("11.21.3", "prepublish", true, ci, true),
        ("10.9.11", "postinstall", true, ignored, true),
        ("11.21.3", "postinstall", true, ignored, true),
        ("10.9.11", "prepare", true, ignored, false),
        ("11.21.3", "prepare", true, ignored, true),
        ("11.21.3", "postinstall", false, ci, true),
    ] {
        let mut entry = json!({"version": "1.0.0"});
        if event == "postinstall" {
            entry["hasInstallScript"] = json!(true);
        }
        let mut link = json!({"resolved": "lib", "link": true});
        let field = if optional {
            entry["optional"] = json!(true);
            link["optional"] = json!(true);
            "optionalDependencies"
        } else {
            "dependencies"
        };
        let dir = project(json!({"lib": entry, "node_modules/lib": link}));
        let mut root =
            json!({"name": "root", "version": "1.0.0", "dependencies": {"is-number": "7.0.0"}});
        root[field]["lib"] = json!("file:lib");
        write_json(&dir.path().join("package.json"), &root);
        set_lock_entry(&dir.path().join("package-lock.json"), "", root);
        let manifest = json!({"name": "lib", "version": "1.0.0", "scripts": {event: "node x.js"}});
        write_json(&dir.path().join("lib/package.json"), &manifest);
        let decision = eval_with_npm(dir.path(), npm, args);
        assert_eq!(
            decision.is_eligible(),
            eligible,
            "npm {npm} {event} {optional} {args:?}: {decision:?}"
        );
    }
}

#[test]
fn a_folder_whose_entry_repeats_its_name_or_is_deprecated_is_left_to_npm() {
    let named = json!({"name": "lib", "version": "1.0.0"});
    let deprecated = json!({"version": "1.0.0", "deprecated": "old"});
    for entry in [named, deprecated] {
        let mut manifest = entry.clone();
        manifest["name"] = json!("lib");
        let dir = project(json!({"lib": entry}));
        write_json(&dir.path().join("lib/package.json"), &manifest);
        for npm in ["10.9.11", "11.21.3", "12.2.3"] {
            for command in ["ci", "install"] {
                let decision = eval_with_npm(dir.path(), npm, &[command]);
                assert!(!decision.is_eligible(), "npm {npm} {command}: {decision:?}");
            }
        }
    }
}

fn set_lock_entry(path: &Path, loc: &str, entry: Value) {
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    lock["packages"][loc] = entry;
    write_json(path, &lock);
}

fn beside(folder: Value, entry: Value, extra: Value) -> (TempDir, PathBuf) {
    beside_at("lib-dir", folder, entry, extra)
}

fn beside_at(at: &str, folder: Value, entry: Value, extra: Value) -> (TempDir, PathBuf) {
    let target = format!("../{at}");
    let dir = TempDir::new().unwrap();
    let cwd = dir.path().join("app");
    let root = json!({"name": "root", "version": "1.0.0", "dependencies": {"lib": format!("file:{target}")}});
    write_json(&cwd.join("package.json"), &root);
    write_json(&dir.path().join(at).join("package.json"), &folder);
    let mut lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            &target: entry,
            "node_modules/lib": {"resolved": &target, "link": true},
        },
    });
    let packages = lock["packages"].as_object_mut().unwrap();
    packages.extend(extra.as_object().unwrap().clone());
    write_json(&cwd.join("package-lock.json"), &lock);
    (dir, cwd)
}

#[test]
fn a_folder_outside_the_project_is_linked_only_when_npm_leaves_it_alone() {
    let with = |patch: &str| {
        let mut value = json!({"name": "lib", "version": "1.0.0"});
        let patch = j(patch);
        value
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        value
    };
    let plain = "{}";
    let deps = r#"{"dependencies":{"is-odd":"1.0.0"},"devDependencies":{"is-number":"6.0.0"}}"#;
    let nested = json!({"../lib-dir/node_modules/is-odd": reg_entry("is-odd", "1.0.0")});
    for (label, folder, entry, extra, eligible) in [
        ("plain", plain, plain, json!({}), true),
        (
            "dependencies npm doesn't install",
            deps,
            deps,
            json!({}),
            true,
        ),
        ("packages of its own", plain, plain, nested, false),
        ("changed", r#"{"version":"1.0.1"}"#, plain, json!({}), false),
        ("changed dependencies", deps, plain, json!({}), false),
        ("other name", r#"{"name":"other"}"#, plain, json!({}), false),
        (
            "command",
            r#"{"bin":{"lib":"cli.js"}}"#,
            r#"{"bin":{"lib":"cli.js"}}"#,
            json!({}),
            false,
        ),
        (
            "folder of commands",
            r#"{"directories":{"bin":"bin"}}"#,
            plain,
            json!({}),
            false,
        ),
        (
            "script",
            r#"{"scripts":{"postinstall":"node x.js"}}"#,
            r#"{"hasInstallScript":true}"#,
            json!({}),
            false,
        ),
        (
            "prepare",
            r#"{"scripts":{"prepare":"node x.js"}}"#,
            plain,
            json!({}),
            false,
        ),
    ] {
        let (_dir, cwd) = beside(with(folder), with(entry), extra);
        for (npm, command) in [("10.9.11", "ci"), ("11.21.3", "install"), ("12.2.3", "ci")] {
            let decision = eval_with_npm(&cwd, npm, &[command]);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "{label}, npm {npm}: {decision:?}"
            );
        }
    }
}

#[test]
fn an_outside_folder_keeps_the_name_npm_saves() {
    for (at, name, saved, eligible) in [
        ("lib-dir", Some("lib-dir"), None, true),
        ("lib-dir", Some("lib-dir"), Some("lib-dir"), false),
        ("lib-dir", Some("lib"), Some("lib"), true),
        ("lib-dir", Some("renamed"), None, false),
        ("lib-dir", Some("renamed"), Some("lib"), false),
        ("lib-dir", None, None, true),
        ("lib-dir", None, Some("lib"), false),
        ("@scope/lib", Some("@scope/lib"), None, true),
        ("@scope/lib", Some("@scope/lib"), Some("@scope/lib"), false),
        ("@scope/lib", Some("lib"), Some("lib"), true),
        ("@scope/lib", Some("lib"), None, false),
    ] {
        let named = |name: Option<&str>| {
            let mut value = json!({"version": "1.0.0"});
            if let Some(name) = name {
                value["name"] = json!(name);
            }
            value
        };
        let (_dir, cwd) = beside_at(at, named(name), named(saved), json!({}));
        for (npm, command) in [("10.9.11", "ci"), ("11.21.3", "install"), ("12.2.3", "ci")] {
            let decision = eval_with_npm(&cwd, npm, &[command]);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "`{at}` {name:?} saved as {saved:?}, npm {npm}: {decision:?}"
            );
        }
        for file in ["package.json", "package-lock.json"] {
            let raw = fs::read_to_string(cwd.join(file)).unwrap();
            let raw = raw.replace("\"dependencies\"", "\"devDependencies\"");
            fs::write(cwd.join(file), raw).unwrap();
        }
        let lockfile = cwd.join("package-lock.json");
        for loc in [&format!("../{at}"), "node_modules/lib"] {
            let mut entry = j(&fs::read_to_string(&lockfile).unwrap())["packages"][loc].take();
            entry["dev"] = json!(true);
            set_lock_entry(&lockfile, loc, entry);
        }
        for npm in ["10.9.11", "11.21.3", "12.2.3"] {
            let decision = eval_with_npm(&cwd, npm, &["ci", "--omit=dev"]);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "omitted `{at}` {name:?} saved as {saved:?}, npm {npm}: {decision:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn an_outside_folder_behind_a_symlink_or_missing_falls_back() {
    let folder = json!({"name": "lib", "version": "1.0.0"});
    let (dir, cwd) = beside(folder.clone(), folder, json!({}));
    let lib = dir.path().join("lib-dir");
    let real = dir.path().join("real");
    fs::rename(&lib, &real).unwrap();
    assert!(!eval_with_npm(&cwd, "12.2.3", &["ci"]).is_eligible());
    std::os::unix::fs::symlink(&real, &lib).unwrap();
    assert!(!eval_with_npm(&cwd, "12.2.3", &["ci"]).is_eligible());
}
