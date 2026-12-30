use super::*;

fn project_with_skipped(
    dir: &Path,
    needed_by_skipped: &str,
    needs: Value,
    host_flags: &[&str],
) -> [Value; 2] {
    let root = json!({"name": "project", "workspaces": ["packages/*"]});
    let workspace = json!({
        "name": "w", "version": "1.0.0",
        "dependencies": {"needs": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
    });
    write(dir, "package.json", &root);
    write(dir, "packages/w/package.json", &workspace);
    let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let packages = json!({
        "": root,
        "packages/w": workspace,
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: with_flags(package("host", host), host_flags),
        INNER: with_flags(json!({"version": "1.0.0", "inBundle": true}), host_flags),
        "node_modules/needs": package("needs", needs),
        "node_modules/skipped": package("skipped", json!({
            "optional": true, "os": ["win32"], "dependencies": {needed_by_skipped: "1.0.0"},
        })),
    });
    let mut installed = packages.clone();
    for missing in ["", "packages/w", "node_modules/skipped"] {
        installed.as_object_mut().unwrap().remove(missing);
    }
    [packages, installed]
}

#[test]
fn an_unchanged_bundle_is_a_peer_when_only_a_skipped_package_depends_on_its_bundler() {
    for (npm, expected) in [
        (NPM_10, &["peer"][..]),
        ("11.6.1", &[]),
        (NPM_11_6_2, &[]),
        ("11.21.3", &["peer"]),
        (NPM_12, &["peer"]),
    ] {
        let dir = TempDir::new().unwrap();
        let needs = json!({"peerDependencies": {"host": "1.0.0"}});
        let packages = project_with_skipped(dir.path(), "host", needs, &[]);
        for (file, lockfile) in saved_by_install(dir.path(), npm, packages, None) {
            assert_eq!(flags(&lockfile, INNER), expected, "npm {npm}, {file}");
        }
    }
}

#[test]
fn a_repeated_install_reads_the_tree_only_when_leaving_out_skipped_packages_changes_a_flag() {
    let depends = json!({"dependencies": {"host": "1.0.0"}});
    let peers = json!({"peerDependencies": {"host": "1.0.0"}});
    for (needed_by_skipped, needs, host_flags, reads_tree) in [
        ("needs", &peers, &["peer"][..], false),
        ("host", &depends, &[], false),
        ("host", &peers, &[], true),
    ] {
        let dir = TempDir::new().unwrap();
        let [packages, installed] =
            project_with_skipped(dir.path(), needed_by_skipped, needs.clone(), host_flags);
        let lockfile = json!({
            "name": "project", "lockfileVersion": 3, "requires": true, "packages": packages,
        });
        write(dir.path(), "package-lock.json", &lockfile);
        let hidden = json!({"lockfileVersion": 3, "packages": installed}).to_string();
        let installed = Lockfile::parse(&hidden).unwrap().packages.unwrap();
        for npm in [NPM_10, NPM_12] {
            assert_eq!(
                planned(dir.path(), npm, "install").installed_bundles_differ(&installed),
                reads_tree,
                "npm {npm}, the skipped package needs `{needed_by_skipped}`, `needs` has {needs}"
            );
        }
    }
}

#[test]
fn a_repeated_install_keeps_the_hidden_lockfile_only_when_no_flag_in_it_is_old() {
    let depends = json!({"dependencies": {"host": "1.0.0"}});
    let lock = |packages: &Value| json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    for npm in [NPM_10, NPM_12] {
        for (installed_flags, is_current) in [(&[][..], true), (&["dev"], false)] {
            let dir = TempDir::new().unwrap();
            let dir = dir.path();
            let [packages, mut installed] = project_with_skipped(dir, "host", depends.clone(), &[]);
            installed["node_modules/needs"] =
                with_flags(installed["node_modules/needs"].take(), installed_flags);
            write(dir, "package-lock.json", &lock(&packages));
            write(dir, HIDDEN_LOCKFILE_REL, &lock(&installed));
            let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
            let manifests = ProjectManifests::load_from_dir(dir).unwrap();
            let mut plan = planned(dir, npm, "install");
            plan.use_installed_bundles(dir, &raw, &manifests, None)
                .unwrap();
            assert_eq!(
                plan.recomputed.is_in_hidden_lockfile, is_current,
                "npm {npm}, `needs` was installed with {installed_flags:?}"
            );
        }
    }
}

#[test]
fn a_dependency_on_a_skipped_copy_counts_for_the_installed_package_it_shadows() {
    const SKIPPED: &str = "node_modules/needs/node_modules";
    for (shadowed, reads_tree) in [("skipped", false), ("host", true)] {
        let dir = TempDir::new().unwrap();
        let dir = dir.path();
        let needs = json!({"optionalDependencies": {shadowed: "2.0.0"}});
        let [mut packages, mut installed] = project_with_skipped(dir, "needs", needs, &["dev"]);
        let workspace = json!({
            "name": "w", "version": "1.0.0",
            "dependencies": {"needs": "1.0.0"}, "devDependencies": {"tool": "1.0.0"},
        });
        write(dir, "packages/w/package.json", &workspace);
        packages["packages/w"] = workspace;
        packages["node_modules/skipped"]["dev"] = json!(true);
        let tool = json!({
            "dev": true,
            "dependencies": {"host": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
        });
        packages["node_modules/tool"] = package("tool", tool);
        installed["node_modules/tool"] = packages["node_modules/tool"].clone();
        let copy = json!({"version": "2.0.0", "optional": true, "os": ["win32"]});
        packages[format!("{SKIPPED}/{shadowed}")] = package(shadowed, copy);
        let lockfile = json!({
            "name": "project", "lockfileVersion": 3, "requires": true, "packages": packages,
        });
        write(dir, "package-lock.json", &lockfile);
        let hidden = json!({"lockfileVersion": 3, "packages": installed}).to_string();
        let installed = Lockfile::parse(&hidden).unwrap().packages.unwrap();
        for npm in [NPM_10, NPM_12] {
            let plan = planned(dir, npm, "install");
            assert!(
                plan.recomputed.flags.is_empty(),
                "npm {npm}: {:?}",
                plan.recomputed
            );
            assert_eq!(
                plan.installed_bundles_differ(&installed),
                reads_tree,
                "npm {npm}, the skipped copy shadows `{shadowed}`"
            );
        }
    }
}

#[test]
fn omitted_optional_or_peer_dependency_recomputes_bundled_dev_optional_to_dev() {
    let host = json!({
        "devOptional": true,
        "bundleDependencies": ["inner"],
        "dependencies": {"inner": "1.0.0"},
    });
    let cases = [
        (
            "--omit=optional",
            "optionalDependencies",
            "opt",
            json!({"optional": true, "dependencies": {"host": "1.0.0"}}),
        ),
        (
            "--omit=peer",
            "peerDependencies",
            "p",
            json!({"peer": true, "optionalDependencies": {"host": "1.0.0"}}),
        ),
    ];
    for (omit, section, omitted_name, omitted_entry) in cases {
        let root = json!({
            "name": "project",
            "dependencies": {"a": "1.0.0"},
            "devDependencies": {"a": "1.0.0", "host": "1.0.0"},
            section: {omitted_name: "1.0.0"},
        });
        let installed = json!({
            "node_modules/a": package("a", json!({})),
            HOST: package("host", host.clone()),
            INNER: {"version": "1.0.0", "inBundle": true, "devOptional": true},
        });
        let packages = with_fields(
            installed.clone(),
            json!({
                "": root,
                format!("node_modules/{omitted_name}"): package(omitted_name, omitted_entry),
            }),
        );
        for npm in [NPM_10, "11.6.1", "11.21.3", NPM_12] {
            let dir = TempDir::new().unwrap();
            write(dir.path(), "package.json", &root);
            let trees = [packages.clone(), installed.clone()];
            let (plan, lockfiles) =
                saved_by_install_with(dir.path(), npm, &["install", omit], trees, None);
            assert!(!plan.recomputed.forgets_skipped, "npm {npm} {omit}");
            for (file, lockfile) in lockfiles {
                assert_eq!(
                    flags(&lockfile, HOST),
                    ["devOptional"],
                    "npm {npm} {omit}, {file}"
                );
                assert_eq!(flags(&lockfile, INNER), ["dev"], "npm {npm} {omit}, {file}");
            }
        }
    }
}

#[test]
fn omitted_optional_dependency_marks_workspace_bundled_package_as_peer() {
    let root = json!({"name": "project", "workspaces": ["packages/*"]});
    let workspace = json!({
        "name": "w",
        "version": "1.0.0",
        "dependencies": {"needs": "1.0.0"},
        "optionalDependencies": {"opt": "1.0.0"},
    });
    let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let installed = json!({
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: package("host", host),
        INNER: {"version": "1.0.0", "inBundle": true},
        "node_modules/needs": package("needs", json!({"peerDependencies": {"host": "1.0.0"}})),
    });
    let packages = with_fields(
        installed.clone(),
        json!({
            "": root,
            "packages/w": workspace,
            "node_modules/opt": package("opt", json!({
                "optional": true,
                "dependencies": {"host": "1.0.0"},
            })),
        }),
    );
    for npm in [NPM_10, "11.21.3", NPM_12] {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        write(dir.path(), "packages/w/package.json", &workspace);
        let trees = [packages.clone(), installed.clone()];
        let (plan, lockfiles) = saved_by_install_with(
            dir.path(),
            npm,
            &["install", "--omit=optional"],
            trees,
            None,
        );
        assert!(!plan.recomputed.forgets_skipped, "npm {npm}");
        for (file, lockfile) in lockfiles {
            assert_eq!(flags(&lockfile, INNER), ["peer"], "npm {npm}, {file}");
        }
    }
}

#[test]
fn a_kept_bundle_saves_the_peer_flag_npm_resolved_for_its_host() {
    let root = json!({"name": "project", "dependencies": {"host": "1.0.0"}});
    let host = entry(
        "host",
        json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        }),
    );
    for peer in [false, true] {
        let dir = TempDir::new().unwrap();
        let dir = dir.path();
        let mut inner = json!({"version": "1.0.0", "inBundle": true});
        if !peer {
            inner["peerDependencies"] = json!({"host": "1.0.0"});
        }
        let mut packages = json!({"": root, HOST: host, INNER: inner});
        let mut installed = json!({HOST: host, INNER: inner});
        if peer {
            packages[HOST]["peer"] = json!(true);
        } else {
            installed[HOST]["peer"] = json!(true);
        }
        let lock = |packages| json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
        let raw = lock(packages).to_string();
        write(dir, "package.json", &root);
        write(dir, HIDDEN_LOCKFILE_REL, &lock(installed));
        let manifests = ProjectManifests::load_from_dir(dir).unwrap();
        let resolved = IntegrityDirs {
            resolved_lockfile: Some(raw.clone().into()),
            ..IntegrityDirs::default()
        };
        let mut plan = planned_with(dir, "11.6.1", "install", &resolved);
        assert!(
            plan.recomputed.changed_by_loading.contains_key(HOST),
            "peer={peer}"
        );
        plan.use_installed_bundles(dir, &raw, &manifests, None)
            .unwrap();
        assert!(!plan.recomputed.keeps_hidden_lockfile(true), "peer={peer}");
        let saved =
            format_hidden_lockfile_with_mode(&raw, &plan, &manifests, HiddenBinMode::PreserveRaw)
                .unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            saved["packages"][HOST].get("peer"),
            peer.then_some(&json!(true))
        );
    }
}
