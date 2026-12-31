use super::*;

const LINK: &str = "node_modules/self";

struct Project {
    dir: TempDir,
}

impl Project {
    fn new(root: &Value, extra: Value) -> Self {
        let dir = TempDir::new().unwrap();
        let mut packages = json!({ LINK: {"resolved": "", "link": true} });
        packages[""] = root.clone();
        packages
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let lockfile = json!({
            "name": "self", "version": "1.2.3", "lockfileVersion": 3, "requires": true,
            "packages": packages,
        });
        write_json(&dir.path().join("package.json"), root);
        write_json(&dir.path().join("package-lock.json"), &lockfile);
        Self { dir }
    }

    fn evaluate(&self, npm: &str, argv: &[&str]) -> Eligibility {
        eval_with_npm(self.dir.path(), npm, argv)
    }
}

fn root_with(fields: Value) -> Value {
    let mut root = json!({"name": "self", "version": "1.2.3"});
    root.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    root
}

fn assert_names_the_link(decision: &Eligibility, link: &str, case: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { path, target, .. }) if path == link && target.is_empty()),
        "{case}: {decision:?}"
    );
}

#[test]
fn a_project_can_depend_on_itself_through_any_spec_that_leads_to_its_folder() {
    for (spec, eligible) in [
        ("file:.", true),
        ("file:./", true),
        ("file:", true),
        (".", true),
        ("./", true),
        ("file:..", false),
        ("file:packages", false),
        ("link:.", false),
        ("npm:self@file:.", false),
        ("^1.0.0", false),
    ] {
        for section in ["dependencies", "devDependencies", "optionalDependencies"] {
            let mut root = root_with(json!({"bin": "./cli.js"}));
            root[section] = json!({"self": spec});
            let project = Project::new(&root, json!({}));
            let decision = project.evaluate("11.21.3", &["ci"]);
            let case = format!("{section} {spec}");
            if !eligible {
                assert!(!decision.is_eligible(), "{case}");
                continue;
            }
            let Eligibility::Eligible(plan) = decision else {
                panic!("{case}: {decision:?}");
            };
            let [link] = plan.nodes.as_slice() else {
                panic!("{case}: {:?}", plan.nodes);
            };
            assert!(
                matches!(&link.kind, PlannedNodeKind::Link { link_target } if link_target.is_empty()),
                "{case}"
            );
            assert_eq!(link.path, LINK, "{case}");
            assert_eq!(link.bins["self"], "cli.js", "{case}");
        }
    }
}

#[test]
fn other_packages_must_accept_the_version_of_the_project_they_get() {
    let root = root_with(json!({"dependencies": {"plugin": "1.0.0", "self": "file:."}}));
    for (range, eligible) in [
        ("^1.0.0", true),
        ("*", true),
        ("^2.0.0", false),
        ("latest", false),
    ] {
        let plugin = reg_entry_extra(
            "plugin",
            "1.0.0",
            json!({"peerDependencies": {"self": range}}),
        );
        let project = Project::new(&root, json!({"node_modules/plugin": plugin}));
        let decision = project.evaluate("11.21.3", &["ci"]);
        assert_eq!(decision.is_eligible(), eligible, "{range}: {decision:?}");
    }
}

#[test]
fn nested_links_from_workspaces_to_the_root_are_planned() {
    let root = root_with(json!({"workspaces": ["packages/*"]}));
    let workspace = json!({
        "name": "app", "version": "1.0.0", "dependencies": {"self": "file:../.."},
    });
    let nested = "packages/app/node_modules/self";
    let project = Project::new(
        &root,
        json!({
            LINK: reg_entry("self", "0.9.0"),
            "node_modules/app": {"resolved": "packages/app", "link": true},
            "packages/app": workspace,
            nested: {"resolved": "", "link": true},
        }),
    );
    let mut root = root;
    root["dependencies"] = json!({"self": "0.9.0"});
    write_json(&project.dir.path().join("package.json"), &root);
    set_lock_entry_field(
        &project.dir.path().join("package-lock.json"),
        "",
        "dependencies",
        json!({"self": "0.9.0"}),
    );
    write_json(
        &project.dir.path().join("packages/app/package.json"),
        &workspace,
    );
    let planned = planned_paths(&project.evaluate("11.21.3", &["ci"]));
    assert!(planned.contains(nested), "{planned:?}");
}

#[test]
fn unsupported_links_to_the_root_go_to_npm_with_a_reason_that_names_the_link() {
    let itself = json!({"dependencies": {"self": "file:."}});
    let project = Project::new(&root_with(itself.clone()), json!({}));
    let (_install, runtime) = modern_linked_npm_runtime("12.2.3");
    let decision = eval_dir_rt(
        project.dir.path(),
        &["ci", "--install-strategy=linked"],
        linux_glibc(),
        &empty_env(),
        Some(&runtime),
    );
    assert_names_the_link(&decision, LINK, "linked");

    for mode in ["none", "root", "all"] {
        fs::write(
            project.dir.path().join(".npmrc"),
            format!("allow-directory={mode}\n"),
        )
        .unwrap();
        let decision = project.evaluate("12.2.3", &["ci"]);
        if mode == "none" {
            assert_unsupported_config(&decision, "allow-directory");
        } else {
            assert!(decision.is_eligible(), "{mode}: {decision:?}");
        }
    }

    let mut bundling = root_with(itself);
    bundling["bundleDependencies"] = json!(["self"]);
    let decision = Project::new(&bundling, json!({})).evaluate("11.21.3", &["ci"]);
    assert!(
        matches!(&decision, Eligibility::Ineligible(IneligibleReason::BundledDependency { path, .. }) if path == LINK),
        "{decision:?}"
    );
}

#[test]
fn omitting_the_link_follows_the_flags_npm_gives_the_link() {
    let dev = root_with(json!({"devDependencies": {"self": "file:."}}));
    let optional = root_with(json!({"optionalDependencies": {"self": "file:."}}));
    let both = root_with(json!({
        "dependencies": {"self": "file:."}, "peerDependencies": {"self": "*"},
    }));
    let twice = root_with(json!({
        "dependencies": {"self": "file:."}, "devDependencies": {"self": "file:."},
    }));
    enum Npm {
        Omits,
        Keeps,
        FlagsTheRoot,
    }
    use Npm::{FlagsTheRoot, Keeps, Omits};
    for (case, root, npm, argv, expected) in [
        ("dev", &dev, "12.2.3", ["ci", "--omit=dev"], Omits),
        ("dev", &dev, "11.21.3", ["ci", "--omit=dev"], Omits),
        ("dev", &dev, "11.21.3", ["install", "--omit=dev"], Omits),
        ("dev", &dev, "11.21.3", ["ci", "--omit=optional"], Keeps),
        ("dev", &dev, "10.9.11", ["ci", "--omit=dev"], Keeps),
        ("dev", &dev, "10.9.11", ["install", "--omit=peer"], Keeps),
        (
            "dev",
            &dev,
            "10.9.11",
            ["install", "--omit=dev"],
            FlagsTheRoot,
        ),
        (
            "optional",
            &optional,
            "12.2.3",
            ["ci", "--omit=optional"],
            Omits,
        ),
        (
            "optional",
            &optional,
            "11.21.3",
            ["install", "--omit=dev"],
            Keeps,
        ),
        (
            "optional",
            &optional,
            "10.9.11",
            ["ci", "--omit=dev"],
            Keeps,
        ),
        (
            "optional",
            &optional,
            "10.9.11",
            ["install", "--omit=dev"],
            FlagsTheRoot,
        ),
        ("dependency", &both, "12.2.3", ["ci", "--omit=dev"], Keeps),
        ("twice", &twice, "12.2.3", ["ci", "--omit=dev"], Omits),
        (
            "twice",
            &twice,
            "10.9.11",
            ["ci", "--omit=dev"],
            FlagsTheRoot,
        ),
    ] {
        let case = format!("{case}, npm {npm} {argv:?}");
        let decision = Project::new(root, json!({})).evaluate(npm, &argv);
        match expected {
            Omits => assert!(planned_paths(&decision).is_empty(), "{case}"),
            Keeps => assert!(planned_paths(&decision).contains(LINK), "{case}"),
            FlagsTheRoot => assert_names_the_link(&decision, LINK, &case),
        }
    }
}

#[test]
fn npm_handles_an_optional_link_whose_scripts_may_fail() {
    let scripts = json!({"postinstall": "exit 1"});
    let optional = json!({"optionalDependencies": {"self": "file:."}, "scripts": scripts});
    let dev = json!({"devDependencies": {"self": "file:."}, "scripts": scripts});
    for (fields, npm, argv, falls_back) in [
        (&optional, "11.21.3", vec!["ci"], true),
        (&optional, "11.21.3", vec!["ci", "--ignore-scripts"], false),
        (&optional, "10.9.11", vec!["ci"], false),
        (&optional, "12.2.3", vec!["ci"], false),
        (
            &optional,
            "12.2.3",
            vec!["ci", "--dangerously-allow-all-scripts"],
            true,
        ),
        (&dev, "11.21.3", vec!["ci"], false),
    ] {
        let case = format!("{fields}, npm {npm} {argv:?}");
        let decision = Project::new(&root_with(fields.clone()), json!({})).evaluate(npm, &argv);
        if falls_back {
            assert_names_the_link(&decision, LINK, &case);
        } else {
            assert!(decision.is_eligible(), "{case}: {decision:?}");
        }
    }
}

#[test]
fn flags_npm_10_saved_for_the_root_leave_its_dependencies_unflagged() {
    let mut root = root_with(json!({
        "dependencies": {"kept": "1.0.0"}, "devDependencies": {"self": "file:."},
    }));
    let project = Project::new(
        &root,
        json!({"node_modules/kept": reg_entry("kept", "1.0.0")}),
    );
    root["dev"] = json!(true);
    let path = project.dir.path().join("package-lock.json");
    let mut lockfile = j(&fs::read_to_string(&path).unwrap());
    lockfile["dev"] = json!(true);
    lockfile["packages"][""] = root;
    write_json(&path, &lockfile);

    let Eligibility::Eligible(plan) = project.evaluate("10.9.11", &["ci"]) else {
        panic!("npm installs a project whose lockfile has root flags");
    };
    assert!(plan.nodes.iter().all(|node| !node.dev), "{:?}", plan.nodes);
    let manifests = ProjectManifests::load_from_dir(project.dir.path()).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    let hidden = j(&format_hidden_lockfile(&raw, &plan, &manifests).unwrap());
    let expected = json!({
        "name": "self", "version": "1.2.3", "lockfileVersion": 3, "requires": true, "dev": true,
        "packages": {
            "node_modules/kept": reg_entry("kept", "1.0.0"),
            LINK: {"resolved": "", "link": true},
        },
    });
    assert_eq!(hidden, expected);
}

#[test]
fn a_link_to_the_root_that_nothing_depends_on_is_left_to_npm() {
    let leaf = || json!({"node_modules/leaf": reg_entry("leaf", "1.0.0")});
    for (label, extra) in [("only the link", json!({})), ("a leaf too", leaf())] {
        let project = Project::new(&root_with(json!({"bin": {"self": "cli.js"}})), extra);
        for npm in ["10.9.11", "11.11.0", "11.11.1", "12.2.3"] {
            for command in ["ci", "install"] {
                let decision = project.evaluate(npm, &[command]);
                assert!(
                    matches!(
                        &decision,
                        Eligibility::Ineligible(
                            IneligibleReason::ExtraneousPackage { path, .. }
                                | IneligibleReason::NonWorkspaceLink { path, .. }
                        ) if path == LINK
                    ),
                    "npm {npm} {command}, {label}: {decision:?}"
                );
            }
        }
    }
    let root = root_with(json!({"bin": {"self": "cli.js"}, "devDependencies": {"self": "file:."}}));
    let project = Project::new(&root, leaf());
    for (argv, expected) in [
        (&["install"][..], &[LINK][..]),
        (&["install", "--omit=dev", "--ignore-scripts"], &[]),
    ] {
        let decision = project.evaluate("11.21.3", argv);
        let Eligibility::Eligible(plan) = decision else {
            panic!("{argv:?}: {decision:?}");
        };
        let planned: Vec<&str> = plan.nodes.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(planned, expected, "{argv:?}");
    }
}
