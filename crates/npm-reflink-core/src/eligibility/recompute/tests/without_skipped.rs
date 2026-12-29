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

fn planned_argv(dir: &Path, npm: &str, argv: &[&str]) -> Box<Plan> {
    let npm_dir = dir.join("npm");
    write(
        &npm_dir,
        "package.json",
        &json!({"name": "npm", "version": npm}),
    );
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    let decision = evaluate_dir_with_integrity_dirs(
        dir,
        None,
        &argv,
        Platform::new("linux", "x64", Some("glibc")),
        &BTreeMap::new(),
        None,
        Some(&NpmRuntime {
            node_exec_path: dir.join("node"),
            npm_dir,
            node_version: Some("v22.0.0".to_owned()),
        }),
        &IntegrityDirs::default(),
    )
    .decision;
    match decision {
        Eligibility::Eligible(plan) => plan,
        other => panic!("npm {npm} {argv:?}: {other:?}"),
    }
}

fn saved_with_omit(
    dir: &Path,
    npm: &str,
    omit: &str,
    packages: &Value,
    installed: &Value,
) -> (Box<Plan>, Vec<(&'static str, Value)>) {
    let lock = |pkgs: &Value| json!({"name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": pkgs});
    write(dir, "package-lock.json", &lock(packages));
    write(dir, HIDDEN_LOCKFILE_REL, &lock(installed));
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let hidden_raw = fs::read_to_string(dir.join(HIDDEN_LOCKFILE_REL)).unwrap();
    let hidden = Lockfile::parse(&hidden_raw).unwrap();
    let mut plan = planned_argv(dir, npm, &["install", omit]);
    assert!(
        plan.installed_bundles_differ(hidden.packages.as_ref().unwrap()),
        "npm {npm} {omit}: expected installed_bundles_differ"
    );
    plan.use_installed_bundles(dir, &raw, &manifests, None)
        .unwrap();
    plan.write_lockfile_saves(&raw, &manifests.root_format);
    let formatted_hidden =
        format_hidden_lockfile_with_mode(&raw, &plan, &manifests, HiddenBinMode::PreserveRaw)
            .unwrap();
    let saved = plan
        .noop_lockfile_save
        .as_ref()
        .map_or(raw, |save| save.contents.clone());
    let lockfiles = vec![
        ("package-lock.json", serde_json::from_str(&saved).unwrap()),
        (
            HIDDEN_LOCKFILE_REL,
            serde_json::from_str(&formatted_hidden).unwrap(),
        ),
    ];
    (plan, lockfiles)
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
            "version": "1.0.0",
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
            let (plan, lockfiles) = saved_with_omit(dir.path(), npm, omit, &packages, &installed);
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
    let root = json!({"name": "project", "version": "1.0.0", "workspaces": ["packages/*"]});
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
        let (plan, lockfiles) =
            saved_with_omit(dir.path(), npm, "--omit=optional", &packages, &installed);
        assert!(!plan.recomputed.forgets_skipped, "npm {npm}");
        for (file, lockfile) in lockfiles {
            assert_eq!(flags(&lockfile, INNER), ["peer"], "npm {npm}, {file}");
        }
    }
}
