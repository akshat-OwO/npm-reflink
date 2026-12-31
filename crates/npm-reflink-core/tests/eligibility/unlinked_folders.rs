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
fn a_linked_folders_prepublish_script_is_no_install_script() {
    for (event, eligible) in [
        ("prepublish", true),
        ("prepare", false),
        ("postinstall", false),
    ] {
        let dir = project(
            json!({"lib": {"version": "1.0.0", "hasInstallScript": event == "postinstall"}}),
        );
        let manifest = json!({"name": "lib", "version": "1.0.0", "scripts": {event: "node x.js"}});
        write_json(&dir.path().join("lib/package.json"), &manifest);
        let decision = eval_with_npm(dir.path(), "12.2.3", &["ci"]);
        assert_eq!(decision.is_eligible(), eligible, "{event}: {decision:?}");
    }
}
