use super::*;

const DROPPED: [&str; 6] = ["@gone/pkg", "added", "gone", "parent", SCRIPTED, "watcher"];

fn locked_with_unneeded_entries(h: &Harness) -> Files {
    let mut files = h.project_files(
        "gen-unneeded",
        &[
            ("@gone/pkg", "^1.0.0"),
            ("added", "^1.0.0"),
            ("gone", "^1.0.0"),
            ("keep", "^1.0.0"),
            (MAY_WATCH, "^1.0.0"),
            ("parent", "1.0.0"),
            (SCRIPTED, "^1.0.0"),
            ("shared", "^2.0.0"),
            ("watcher", "^1.0.0"),
            ("watches", "^1.0.0"),
        ],
    );
    let edit = |text: &mut String, change: &dyn Fn(&mut Value)| {
        let mut json: Value = serde_json::from_str(text).unwrap();
        change(&mut json);
        *text = serde_json::to_string_pretty(&json).unwrap() + "\n";
    };
    let drop_from = |manifest: &mut Value| {
        let dependencies = manifest["dependencies"].as_object_mut().unwrap();
        dependencies.retain(|name, _| !DROPPED.contains(&name.as_str()));
    };
    edit(&mut files[0].1, &drop_from);
    edit(&mut files[1].1, &|lock| {
        let packages = lock["packages"].as_object_mut().unwrap();
        drop_from(&mut packages[""]);
        let nested = packages.remove("node_modules/added").unwrap();
        packages.insert("node_modules/keep/node_modules/added".to_owned(), nested);
        packages["node_modules/@gone/pkg"]["peer"] = json!(true);
        packages["node_modules/gone"]["optional"] = json!(true);
        for unneeded in [
            "node_modules/@gone/pkg",
            "node_modules/gone",
            "node_modules/keep/node_modules/added",
            "node_modules/parent",
            "node_modules/parent/node_modules/shared",
            "node_modules/scripted",
            "node_modules/watcher",
            "node_modules/watcher-only",
        ] {
            assert!(packages.contains_key(unneeded), "{unneeded}: {packages:#?}");
        }
    });
    files
}

#[test]
fn unflagged_entries_nothing_depends_on_match_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = locked_with_unneeded_entries(&h);
    let ci_prunes = !npm_is_before([11, 11, 1]);
    for (strategy, tag, commands) in [
        (Strategy::Hoisted, "ci", &["ci", "install", "install"][..]),
        (Strategy::Hoisted, "install", &["install"]),
        (Strategy::Linked, "linked", &["ci", "install"]),
    ] {
        if strategy == Strategy::Linked && !(ci_prunes && active_npm_supports_linked_in_place()) {
            continue;
        }
        let vanilla = h.dir_for(&format!("{tag}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{tag}-hooked"), strategy);
        for dir in [&vanilla, &hooked] {
            write_project(dir, &files);
        }
        for (step, command) in commands.iter().enumerate() {
            let label = format!("{tag}, step {step}: npm {command}");
            let plain = h.npm(&vanilla, false, &[command]);
            let fast = h.npm(&hooked, true, &[command]);
            let stderr = String::from_utf8_lossy(&fast.stderr);
            let is_up_to_date = npm_summary(&plain).starts_with("up to date");
            let status = if is_up_to_date { "noop" } else { "done" };
            assert!(
                step == 2 || stderr.contains(&format!("[npm-reflink] fast-path status={status}")),
                "{label} must take the Fast-Path:\n{stderr}"
            );
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}");
            assert_eq!(
                scripts_to_review(&fast),
                scripts_to_review(&plain),
                "{label}"
            );
            assert_projects_match(&vanilla, &hooked);
            let is_installed = vanilla.join("node_modules/parent").exists();
            assert_eq!(is_installed, *command == "ci" && !ci_prunes, "{label}");
            let lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
            assert_eq!(
                lock.contains("node_modules/parent"),
                *command == "ci",
                "{label}"
            );
        }
    }
}
