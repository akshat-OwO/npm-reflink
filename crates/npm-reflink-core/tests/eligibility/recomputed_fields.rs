use super::*;

const NPM_10: &str = "10.9.11";
const NPM_12: &str = "12.2.3";

struct Project {
    dir: TempDir,
    lock: Value,
}

impl Project {
    fn new(root: Value, packages: Value) -> Self {
        let dir = TempDir::new().unwrap();
        write_json(&dir.path().join("package.json"), &root);
        let mut lock = json!({
            "name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {"": root},
        });
        lock["packages"]
            .as_object_mut()
            .unwrap()
            .extend(packages.as_object().unwrap().clone());
        let project = Self { dir, lock };
        project.write_lockfile();
        project
    }

    fn write_lockfile(&self) {
        write_json(&self.dir.path().join("package-lock.json"), &self.lock);
    }

    fn plan(&self, npm: &str, argv: &[&str]) -> Box<Plan> {
        let mut plan = match eval_with_npm(self.dir.path(), npm, argv) {
            Eligibility::Eligible(plan) => plan,
            other => panic!("npm {npm} {argv:?}: {other:?}"),
        };
        let manifests = ProjectManifests::load_from_dir(self.dir.path()).unwrap();
        let raw = fs::read_to_string(self.dir.path().join("package-lock.json")).unwrap();
        plan.write_lockfile_saves(&raw, &manifests.root_format);
        plan
    }

    fn hidden(&self, npm: &str, argv: &[&str]) -> Value {
        let manifests = ProjectManifests::load_from_dir(self.dir.path()).unwrap();
        let raw = fs::read_to_string(self.dir.path().join("package-lock.json")).unwrap();
        j(&format_hidden_lockfile(&raw, &self.plan(npm, argv), &manifests).unwrap())
    }

    fn assert_recomputes(&self, npm: &str, changes: &[(&str, &str, Value)]) {
        let mut expected = self.lock.clone();
        for (loc, field, value) in changes {
            set_or_remove(&mut expected["packages"][*loc], field, value);
        }
        let plan = self.plan(npm, &["install"]);
        let saved = plan
            .lockfile_save
            .as_ref()
            .map_or_else(|| self.lock.clone(), |save| j(&save.contents));
        assert_eq!(saved, expected, "npm {npm} install");
        assert_eq!(plan.noop_lockfile_save, plan.lockfile_save);
        self.assert_hidden(npm, "install", changes);
    }

    fn assert_hidden(&self, npm: &str, command: &str, changes: &[(&str, &str, Value)]) {
        let hidden = self.hidden(npm, &[command]);
        for (loc, field, value) in changes {
            assert_eq!(
                hidden["packages"][loc].get(field),
                Some(value).filter(|v| !v.is_null()),
                "npm {npm} {command}: {loc} {field}"
            );
        }
        assert!(self.plan(npm, &["ci"]).lockfile_save.is_none());
    }
}

fn set_or_remove(entry: &mut Value, field: &str, value: &Value) {
    let entry = entry.as_object_mut().unwrap();
    if value.is_null() {
        entry.remove(field);
    } else {
        entry.insert(field.to_owned(), value.clone());
    }
}

fn root_with(fields: Value) -> Value {
    let mut root = json!({"name": "project", "version": "1.0.0"});
    root.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    root
}

#[test]
fn package_fields_are_saved_as_npm_normalizes_them() {
    let both = json!({"helper": "1.0.0", "other": "1.0.0"});
    let project = Project::new(
        root_with(json!({"dependencies": {"host": "1.0.0"}})),
        json!({
            "node_modules/helper": reg_entry_extra("helper", "1.0.0", json!({"funding": [], "optional": true})),
            "node_modules/host": reg_entry_extra("host", "1.0.0", json!({
                "dependencies": both,
                "funding": "https://example.com/host",
                "license": {"type": "MIT", "url": "https://example.com/license"},
                "optionalDependencies": {"helper": "1.0.0"},
            })),
            "node_modules/other": reg_entry("other", "1.0.0"),
        }),
    );
    let changes = [
        ("node_modules/helper", "funding", Value::Null),
        (
            "node_modules/host",
            "dependencies",
            json!({"other": "1.0.0"}),
        ),
        (
            "node_modules/host",
            "funding",
            json!({"url": "https://example.com/host"}),
        ),
        ("node_modules/host", "license", json!("MIT")),
    ];
    for npm in [NPM_10, NPM_12] {
        project.assert_recomputes(npm, &changes);
        project.assert_hidden(npm, "ci", &changes);
        assert!(
            project
                .plan(npm, &["install", "--no-save"])
                .lockfile_save
                .is_none()
        );
    }
}

#[test]
fn fields_npm_never_writes_empty_are_removed() {
    let entry = |extra: Value| {
        Project::new(
            root_with(json!({"dependencies": {"host": "1.0.0"}})),
            json!({"node_modules/host": reg_entry_extra("host", "1.0.0", extra)}),
        )
    };
    for (field, empty) in [
        ("dependencies", json!({})),
        ("optionalDependencies", json!({})),
        ("peerDependencies", json!({})),
        ("peerDependenciesMeta", json!({})),
        ("engines", json!({})),
        ("os", json!([])),
        ("bundleDependencies", json!([])),
        ("license", json!("")),
        ("funding", json!(false)),
        ("funding", json!(0)),
        ("deprecated", json!("")),
        ("deprecated", Value::Null),
        ("deprecated", json!(false)),
        ("deprecated", json!(-0.0)),
        ("deprecated", json!([])),
        ("deprecated", json!({})),
    ] {
        let changes = [("node_modules/host", field, Value::Null)];
        let project = entry(json!({field: empty}));
        project.assert_recomputes(NPM_12, &changes);
        project.assert_hidden(NPM_12, "ci", &changes);
    }
}

#[test]
fn recomputed_fields_are_saved_with_a_corrected_header_but_not_a_downgraded_one() {
    let mut project = Project::new(
        root_with(json!({"dependencies": {"host": "1.0.0"}})),
        json!({"node_modules/host": reg_entry_extra("host", "1.0.0", json!({"dev": true}))}),
    );
    let npmrc = project.dir.path().join(".npmrc");
    fs::write(&npmrc, "lockfile-version=2\n").unwrap();
    let decision = eval_with_npm(project.dir.path(), NPM_12, &["install"]);
    assert!(
        matches!(&decision, Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { detail }) if detail.contains("lockfile-version=2")),
        "{decision:?}"
    );
    fs::remove_file(npmrc).unwrap();
    project.lock.as_object_mut().unwrap().remove("requires");
    project.write_lockfile();
    project.lock["requires"] = json!(true);
    project.lock["packages"]["node_modules/host"]
        .as_object_mut()
        .unwrap()
        .remove("dev");
    let Eligibility::Eligible(plan) = eval_with_npm(project.dir.path(), NPM_12, &["install"])
    else {
        panic!("npm would save the lockfile")
    };
    let saved: Value = serde_json::from_str(&plan.lockfile_save.unwrap().contents).unwrap();
    assert_eq!(saved, project.lock);
}

#[test]
fn libc_is_saved_only_by_an_npm_that_records_it() {
    let project = Project::new(
        root_with(json!({"dependencies": {"host": "1.0.0"}})),
        json!({
            "node_modules/host": reg_entry_extra("host", "1.0.0", json!({"libc": ["glibc"], "os": ["linux"]})),
        }),
    );
    for (npm, libc) in [
        ("10.8.0", Value::Null),
        ("11.10.1", Value::Null),
        ("11.11.0", json!(["glibc"])),
        (NPM_12, json!(["glibc"])),
    ] {
        let changes = [("node_modules/host", "libc", libc)];
        project.assert_recomputes(npm, &changes);
        project.assert_hidden(npm, "ci", &changes);
    }
}

#[test]
fn the_root_name_and_version_come_from_package_json() {
    let mut project = Project::new(json!({"version": ""}), json!({}));
    project.lock["name"] = json!("original");
    set_or_remove(&mut project.lock, "version", &Value::Null);
    set_or_remove(&mut project.lock["packages"][""], "version", &Value::Null);
    project.write_lockfile();
    let folder = project.dir.path().file_name().unwrap().to_str().unwrap();
    for (command, name) in [("install", folder), ("ci", "original")] {
        let hidden = project.hidden(NPM_12, &[command]);
        assert_eq!(hidden["name"], name);
        assert_eq!(hidden.get("version"), None);
    }
    let plan = project.plan(NPM_12, &["install"]);
    assert_eq!(j(&plan.lockfile_save.unwrap().contents)["name"], folder);

    project.lock["version"] = Value::Null;
    project.write_lockfile();
    let plan = project.plan(NPM_12, &["install"]);
    let saved = j(&plan.lockfile_save.unwrap().contents);
    assert_eq!(saved["name"], folder);
    assert_eq!(saved.get("version"), Some(&Value::Null));
}

#[test]
fn an_outdated_version_at_the_top_is_saved_from_package_json() {
    let mut project = Project::new(root_with(json!({})), json!({}));
    for version in [json!("0.9.0"), json!(""), Value::Null] {
        set_or_remove(&mut project.lock, "version", &version);
        project.write_lockfile();
        for npm in ["10.9.11", "11.21.3", NPM_12] {
            let plan = project.plan(npm, &["install"]);
            for save in [&plan.lockfile_save, &plan.noop_lockfile_save] {
                let saved = j(&save.as_ref().unwrap().contents);
                assert_eq!(saved["version"], "1.0.0", "{npm} {version}");
            }
            assert_eq!(project.hidden(npm, &["install"])["version"], "1.0.0");
            for kept in [&["ci"][..], &["install", "--no-save"]] {
                assert!(project.plan(npm, kept).lockfile_save.is_none());
                let hidden = project.hidden(npm, kept);
                assert_eq!(
                    hidden.get("version"),
                    Some(&version).filter(|v| !v.is_null()),
                    "{npm} {kept:?}"
                );
            }
        }
    }
}

#[test]
fn a_saved_version_leaves_folder_names_where_npm_sorts_them() {
    let member = |name: &str| json!({"name": name, "version": "1.0.0"});
    let link = |folder: &str| json!({"resolved": folder, "link": true});
    let project = Project::new(
        root_with(json!({"workspaces": ["packages/*"]})),
        json!({
            "node_modules/accent": link("packages/ea"),
            "node_modules/zed": link("packages/z"),
            "packages/ea": member("accent"),
            "packages/z": member("zed"),
        }),
    );
    let lockfile = project.dir.path().join("package-lock.json");
    let by_npm = fs::read_to_string(&lockfile)
        .unwrap()
        .replace("packages/ea", "packages/\u{e9}");
    for (folder, name) in [("\u{e9}", "accent"), ("z", "zed")] {
        let manifest = project.dir.path().join("packages").join(folder);
        write_json(&manifest.join("package.json"), &member(name));
    }
    let outdated = by_npm.replacen("1.0.0", "0.9.0", 1);
    fs::write(&lockfile, &outdated).unwrap();
    let manifests = ProjectManifests::load_from_dir(project.dir.path()).unwrap();
    for npm in [NPM_10, "11.21.3", NPM_12] {
        let plan = project.plan(npm, &["install"]);
        for save in [&plan.lockfile_save, &plan.noop_lockfile_save] {
            assert_eq!(save.as_ref().unwrap().contents, by_npm, "{npm}");
        }
        for command in ["install", "ci"] {
            let plan = project.plan(npm, &[command]);
            let hidden = format_hidden_lockfile(&outdated, &plan, &manifests).unwrap();
            let at = |folder: &str| hidden.find(&format!("\"packages/{folder}\": {{"));
            assert!(at("\u{e9}") < at("z"), "{npm} {command}: {hidden}");
            assert!(at("\u{e9}").is_some(), "{npm} {command}: {hidden}");
        }
    }

    let sorted_by_another_tool = serde_json::to_string_pretty(&j(&by_npm)).unwrap();
    let at = |name: &str| sorted_by_another_tool.find(&format!("\n{name}"));
    assert!(at("  \"lockfileVersion\"") < at("  \"name\""));
    assert!(at("    \"packages/z\"") < at("    \"packages/\u{e9}\""));
    fs::write(&lockfile, &sorted_by_another_tool).unwrap();
    for npm in [NPM_10, "11.21.3", NPM_12] {
        let plan = project.plan(npm, &["install"]);
        for save in [&plan.lockfile_save, &plan.noop_lockfile_save] {
            assert_eq!(save.as_ref().unwrap().contents, by_npm, "{npm}");
        }
        let plan = project.plan(npm, &["ci"]);
        assert!(plan.lockfile_save.is_none());
        let hidden = format_hidden_lockfile(&sorted_by_another_tool, &plan, &manifests).unwrap();
        let at = |folder: &str| hidden.find(&format!("\"packages/{folder}\": {{"));
        assert!(
            at("\u{e9}").is_some() && at("\u{e9}") < at("z"),
            "{npm}: {hidden}"
        );
    }
}

fn project_with_a_dependency_reached_twice(root: Value) -> Project {
    let mut fields = json!({"dependencies": {"b": "1.0.0"}, "devDependencies": {"a": "1.0.0"}});
    fields
        .as_object_mut()
        .unwrap()
        .extend(root.as_object().unwrap().clone());
    Project::new(
        root_with(fields),
        json!({
            "node_modules/a": reg_entry_extra("a", "1.0.0", json!({"dependencies": {"r": "1.0.0"}, "dev": true})),
            "node_modules/b": reg_entry_extra("b", "1.0.0", json!({"optionalDependencies": {"q": "1.0.0"}})),
            "node_modules/q": reg_entry_extra("q", "1.0.0", json!({"dependencies": {"r": "1.0.0"}, "optional": true})),
            "node_modules/r": reg_entry_extra("r", "1.0.0", json!({"devOptional": true, "optionalDependencies": {"x": "1.0.0"}})),
            "node_modules/x": reg_entry_extra("x", "1.0.0", json!({"optional": true})),
        }),
    )
}

#[test]
fn npm_before_11_6_3_leaves_dev_on_an_optional_dependency_it_reached_through_dev_first() {
    let project = project_with_a_dependency_reached_twice(json!({}));
    for (npm, dev) in [
        ("10.8.0", json!(true)),
        ("11.6.2", json!(true)),
        ("11.6.3", Value::Null),
        (NPM_12, Value::Null),
    ] {
        project.assert_recomputes(npm, &[("node_modules/x", "dev", dev)]);
        project.assert_hidden(npm, "ci", &[("node_modules/x", "dev", Value::Null)]);
    }
}

#[test]
fn a_recorded_dev_optional_next_to_dev_or_optional_is_removed() {
    for (section, flag) in [
        ("devDependencies", "dev"),
        ("optionalDependencies", "optional"),
    ] {
        let project = Project::new(
            root_with(json!({section: {"a": "1.0.0"}})),
            json!({"node_modules/a": reg_entry_extra("a", "1.0.0", json!({flag: true, "devOptional": true}))}),
        );
        for npm in ["10.8.0", NPM_10, "11.6.2", "11.6.3", NPM_12] {
            project.assert_recomputes(npm, &[("node_modules/a", "devOptional", Value::Null)]);
        }
    }
}

#[test]
fn npm_ci_recomputes_flags_when_the_lockfile_reads_the_root_differently() {
    for (workspaces, dev) in [("packages/w", Value::Null), ("packages/w/", json!(true))] {
        let mut project =
            project_with_a_dependency_reached_twice(json!({"workspaces": [workspaces]}));
        write_json(
            &project.dir.path().join("packages/w/package.json"),
            &json!({"name": "w", "version": "1.0.0"}),
        );
        let packages = project.lock["packages"].as_object_mut().unwrap();
        packages.insert(
            "node_modules/w".to_owned(),
            json!({"resolved": "packages/w", "link": true}),
        );
        packages.insert("packages/w".to_owned(), json!({"version": "1.0.0"}));
        project.write_lockfile();
        project.assert_hidden(NPM_10, "ci", &[("node_modules/x", "dev", dev)]);
        project.assert_hidden(NPM_12, "ci", &[("node_modules/x", "dev", Value::Null)]);
    }
}

#[test]
fn links_that_never_reach_a_package_are_left_to_npm() {
    const A: &str = "node_modules/a";
    const B: &str = "node_modules/b";
    const C: &str = "node_modules/c";
    const W: &str = "packages/w";
    let link = |to: &str| json!({"resolved": to, "link": true});
    let needs_a = || root_with(json!({"dependencies": {"a": "file:node_modules/a"}}));
    let workspace = || root_with(json!({"workspaces": ["packages/*"]}));
    for (root, packages) in [
        (needs_a(), json!({A: link(A)})),
        (needs_a(), json!({A: link(B), B: link(A)})),
        (needs_a(), json!({A: link(B), B: link(C), C: link(B)})),
        (workspace(), json!({"node_modules/w": link(W), W: link(W)})),
    ] {
        let project = Project::new(root, packages);
        write_json(
            &project.dir.path().join("packages/w/package.json"),
            &json!({"name": "w", "version": "1.0.0"}),
        );
        for npm in ["10.8.0", NPM_10, "11.6.2", "11.6.3", NPM_12] {
            for command in ["install", "ci"] {
                let decision = eval_with_npm(project.dir.path(), npm, &[command]);
                assert!(
                    matches!(
                        decision,
                        Eligibility::Ineligible(
                            IneligibleReason::NonWorkspaceLink { .. }
                                | IneligibleReason::WorkspaceOutOfSync { .. }
                        )
                    ),
                    "npm {npm} {command} {}: {decision:?}",
                    project.lock["packages"]
                );
                let (_npm, runtime) = npm_runtime_with_version(npm);
                let reasons = eval_all(project.dir.path(), &[command], Some(&runtime));
                assert!(!reasons.is_empty(), "npm {npm} {command}");
            }
        }
    }
}

#[test]
fn long_and_deep_dependency_chains_fit_on_the_stack() {
    let depends_on = |name: String| json!({"dependencies": {name: "1.0.0"}});
    let mut packages = serde_json::Map::new();
    let mut nested = "node_modules/n0".to_owned();
    for i in 0..10_000 {
        let name = format!("p{i}");
        let entry = reg_entry_extra(&name, "1.0.0", depends_on(format!("p{}", i + 1)));
        packages.insert(format!("node_modules/{name}"), entry);
    }
    packages.insert(
        "node_modules/p10000".to_owned(),
        reg_entry_extra("p10000", "1.0.0", json!({})),
    );
    for i in 0..300 {
        let entry = reg_entry_extra(&format!("n{i}"), "1.0.0", depends_on(format!("n{}", i + 1)));
        packages.insert(nested.clone(), entry);
        nested = format!("{nested}/node_modules/n{}", i + 1);
    }
    packages.insert(nested, reg_entry_extra("n300", "1.0.0", json!({})));
    let project = Project::new(
        root_with(json!({"dependencies": {"n0": "1.0.0", "p0": "1.0.0"}})),
        Value::Object(packages),
    );
    for npm in [NPM_10, NPM_12] {
        assert_eq!(
            project.plan(npm, &["install"]).lockfile_save,
            None,
            "npm {npm}"
        );
    }
}

fn bundling_project(section: &str, host_flags: Value, child: Value) -> Project {
    let mut host = reg_entry_extra(
        "host",
        "1.0.0",
        json!({"bundleDependencies": ["child"], "dependencies": {"child": "1.0.0"}}),
    );
    host.as_object_mut()
        .unwrap()
        .extend(host_flags.as_object().unwrap().clone());
    let mut bundled = json!({"version": "1.0.0", "inBundle": true});
    bundled
        .as_object_mut()
        .unwrap()
        .extend(child.as_object().unwrap().clone());
    Project::new(
        root_with(json!({section: {"host": "1.0.0"}})),
        json!({"node_modules/host": host, "node_modules/host/node_modules/child": bundled}),
    )
}

#[test]
fn bundled_packages_are_saved_as_npm_reads_them_from_the_unpacked_bundler() {
    const CHILD: &str = "node_modules/host/node_modules/child";
    let from_registry = json!({"resolved": "https://registry.npmjs.org/child/-/child-1.0.0.tgz", "integrity": ZERO_SRI});
    for (section, host_flags, child, changes) in [
        (
            "dependencies",
            json!({}),
            from_registry,
            vec![
                (CHILD, "resolved", Value::Null),
                (CHILD, "integrity", Value::Null),
            ],
        ),
        (
            "dependencies",
            json!({}),
            json!({"peer": true}),
            vec![(CHILD, "peer", Value::Null)],
        ),
        (
            "optionalDependencies",
            json!({"optional": true}),
            json!({}),
            vec![(CHILD, "optional", json!(true))],
        ),
    ] {
        let project = bundling_project(section, host_flags, child);
        for npm in [NPM_10, "11.21.3"] {
            project.assert_recomputes(npm, &changes);
            project.assert_hidden(npm, "ci", &changes);
        }
    }
}

#[test]
fn a_linked_install_keeps_the_bundled_entries_of_the_lockfile() {
    let project = bundling_project(
        "dependencies",
        json!({}),
        json!({"resolved": "https://registry.npmjs.org/child/-/child-1.0.0.tgz", "integrity": ZERO_SRI}),
    );
    let argv = ["install", "--install-strategy=linked"].map(str::to_owned);
    for npm in ["11.21.3", NPM_12] {
        let (_npm, runtime) = modern_linked_npm_runtime(npm);
        let decision = evaluate_dir(
            project.dir.path(),
            &argv,
            linux_glibc(),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        );
        let Eligibility::Eligible(plan) = decision else {
            panic!("npm {npm}: {decision:?}")
        };
        assert_eq!(plan.lockfile_save, None, "npm {npm}");
        assert_eq!(plan.noop_lockfile_save, None, "npm {npm}");
    }
}

#[test]
fn the_legacy_dependencies_of_a_v2_lockfile_get_the_same_flags() {
    let mut project = bundling_project(
        "optionalDependencies",
        json!({"optional": true}),
        json!({"resolved": "https://registry.npmjs.org/child/-/child-1.0.0.tgz"}),
    );
    project.lock["lockfileVersion"] = json!(2);
    project.lock["dependencies"] = json!({
        "host": reg_entry_extra("host", "1.0.0", json!({
            "optional": true,
            "requires": {"child": "1.0.0"},
            "dependencies": {"child": {"version": "1.0.0", "bundled": true, "resolved": "https://registry.npmjs.org/child/-/child-1.0.0.tgz"}},
        })),
    });
    project.write_lockfile();
    let saved = project.plan(NPM_10, &["install"]).lockfile_save.unwrap();
    assert_eq!(
        j(&saved.contents)["dependencies"]["host"]["dependencies"]["child"],
        json!({"version": "1.0.0", "bundled": true, "optional": true})
    );
}
