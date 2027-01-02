use super::*;

const FOLDER: &str = "node_modules/back-target";

fn write_manifest(project: &Path, manifest: &Value) {
    fs::write(
        project.join("package.json"),
        serde_json::to_string_pretty(manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn a_package_that_a_skipped_one_links_back_to_gets_a_folder_as_in_npm() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    let h = LinkedHarness::new();
    let mut manifest = json!({
        "name": "linked-back",
        "version": "1.0.0",
        "dependencies": {
            "back-skipped": "2.0.0",
            "back-tool": "2.0.0",
            "back-user": "1.0.0",
        },
    });
    let projects = ["vanilla", "hooked"].map(|name| h.path(name));
    let [vanilla, hooked] = &projects;
    for project in &projects {
        h.write_npmrc_at(project, "install-strategy=linked\n");
        write_manifest(project, &manifest);
    }
    let install = ["install", "--no-audit", "--no-fund"];
    let ci = ["ci", "--no-audit", "--no-fund"];
    for (step, args, status) in [
        ("install without a lockfile", install, "status=fallback"),
        ("npm ci", ci, "status=done"),
        ("repeated install", install, "status=noop"),
        ("install of another package", install, "status=fallback"),
    ] {
        if step == "install of another package" {
            manifest["dependencies"]["shared-leaf"] = json!("1.0.0");
            for project in &projects {
                write_manifest(project, &manifest);
            }
        }
        h.vanilla(vanilla, &args);
        let out = h.hooked(hooked, &args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(status), "{step}:\n{stderr}");
        assert!(
            vanilla
                .join(FOLDER)
                .join("node_modules/.bin/back-tool")
                .exists()
                && !vanilla.join(FOLDER).join("package.json").exists(),
            "{step}: npm no longer makes `{FOLDER}` without its package"
        );
        assert_dir_parity(vanilla, hooked, step);
        let hidden = |project: &Path| {
            fs::read_to_string(project.join("node_modules/.package-lock.json")).unwrap()
        };
        assert_eq!(hidden(hooked), hidden(vanilla), "{step}: Hidden Lockfile");
    }

    h.vanilla(vanilla, &install);
    let npm_tree = snapshot_tree(&vanilla.join("node_modules"));
    let out = h.hooked(vanilla, &install);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("status=noop"), "over npm's tree:\n{stderr}");
    assert_eq!(snapshot_tree(&vanilla.join("node_modules")), npm_tree);
}

#[test]
fn a_failed_script_leaves_the_folder_of_a_linked_back_package_as_npm_does() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    for (case, dependency, workspace_script) in [
        ("a postinstall", Some("1.0.0"), "exit 0"),
        ("a preinstall", Some("2.0.0"), "exit 0"),
        ("a workspace", None, FAIL_IF_ASKED),
    ] {
        for over_a_tree in [false, true] {
            let case = format!("{case}, over a tree: {over_a_tree}");
            let h = LinkedHarness::new();
            let projects = ["vanilla", "hooked"].map(|name| h.path(name));
            let [vanilla, hooked] = &projects;
            let mut manifest = json!({
                "name": "linked-back",
                "version": "1.0.0",
                "workspaces": ["packages/w"],
                "allowScripts": { "back-fails": true },
                "dependencies": {
                    "back-skipped": "2.0.0",
                    "back-tool": "2.0.0",
                    "back-user": "1.0.0",
                },
            });
            if let Some(version) = dependency {
                manifest["dependencies"]["back-fails"] = json!(version);
            }
            for project in &projects {
                h.write_npmrc_at(project, "install-strategy=linked\n");
                write_manifest(project, &manifest);
                fs::create_dir_all(project.join("packages/w")).unwrap();
                write_manifest(
                    &project.join("packages/w"),
                    &json!({
                        "name": "w",
                        "version": "1.0.0",
                        "scripts": { "prepare": workspace_script },
                    }),
                );
                h.vanilla(
                    project,
                    &["install", "--package-lock-only", "--no-audit", "--no-fund"],
                );
                if over_a_tree {
                    fs::create_dir_all(project.join("node_modules/.cache")).unwrap();
                }
                fs::write(project.join("fails"), "").unwrap();
            }
            for (step, command, fails) in [
                ("npm ci", "ci", true),
                ("install after a failure", "install", true),
                ("install that works", "install", false),
            ] {
                let label = format!("{case}: {step}");
                if !fails {
                    for project in &projects {
                        fs::remove_file(project.join("fails")).unwrap();
                    }
                }
                let args = [command, "--no-audit", "--no-fund"];
                let npm = h.vanilla_output(vanilla, &args);
                let ours = h.hooked_output(hooked, &args);
                let stderr = String::from_utf8_lossy(&ours.stderr);
                let code = npm.status.code();
                let npm_runs_the_script = dependency.is_some() || code != Some(0);
                let fails = fails && npm_runs_the_script;
                assert_eq!(code, Some(if fails { 3 } else { 0 }), "{label}");
                assert_eq!(ours.status.code(), code, "{label}:\n{stderr}");
                let errors_in = |project: &Path, out: &Output| {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    npm_error_lines(&stderr.replace(project.to_str().unwrap(), "<project>"))
                };
                let errors = errors_in(vanilla, &npm);
                assert_eq!(errors_in(hooked, &ours), errors, "{label}");
                let failed = dependency.map_or("packages/w", |_| "node_modules/back-fails");
                assert_eq!(
                    errors.iter().any(|line| line.ends_with(failed)),
                    fails,
                    "{label}: {errors:?}"
                );
                assert!(
                    command != "ci" || stderr.contains("status=done"),
                    "{label}:\n{stderr}"
                );
                assert_eq!(
                    vanilla.join(FOLDER).exists(),
                    over_a_tree || !fails,
                    "{label}: npm no longer keeps `{FOLDER}` in a folder that was there"
                );
                assert_dir_parity(vanilla, hooked, &label);
            }
        }
    }
}

#[test]
fn an_override_that_conflicts_with_a_dependency_fails_before_a_broken_lockfile() {
    if !assert_npm_available() {
        return;
    }
    let conflict = json!({
        "name": "linked-conflict",
        "version": "1.0.0",
        "dependencies": { "z-branch": "^1.0.0" },
        "overrides": { "z-branch": "2.0.0" },
    });
    let broken = json!({
        "name": "linked-conflict",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "linked-conflict", "version": "1.0.0" },
            "node_modules/.store/gone/node_modules/z-branch": {
                "resolved": "node_modules/.store/missing/node_modules/z-branch",
                "link": true,
            },
        },
    });
    assert_fails_as_in_npm("linked", &conflict, Some(&broken), &["EOVERRIDE"]);
}

#[test]
fn a_wrong_workspaces_setting_fails_before_an_override_that_conflicts() {
    if !assert_npm_available() {
        return;
    }
    let conflict = json!({
        "name": "linked-conflict",
        "version": "1.0.0",
        "workspaces": 3,
        "dependencies": { "z-branch": "^1.0.0" },
        "overrides": { "z-branch": "2.0.0" },
    });
    for strategy in ["linked", "hoisted"] {
        assert_fails_as_in_npm(
            strategy,
            &conflict,
            None,
            &["EWORKSPACESCONFIG", "EOVERRIDE"],
        );
    }
}

fn assert_fails_as_in_npm(
    strategy: &str,
    manifest: &Value,
    lockfile: Option<&Value>,
    codes_of_npm: &[&str],
) {
    let h = LinkedHarness::new();
    let projects = ["vanilla", "hooked"].map(|name| h.path(name));
    for project in &projects {
        h.write_npmrc_at(project, &format!("install-strategy={strategy}\n"));
        write_manifest(project, manifest);
        if let Some(lockfile) = lockfile {
            fs::write(
                project.join("package-lock.json"),
                serde_json::to_string_pretty(lockfile).unwrap(),
            )
            .unwrap();
        }
        fs::create_dir(project.join("node_modules")).unwrap();
        fs::write(
            project.join("node_modules/.package-lock.json"),
            r#"{"lockfileVersion":3,"requires":true,"packages":{}}"#,
        )
        .unwrap();
    }
    let args = ["install", "--no-audit", "--no-fund"];
    let [npm, ours] = [
        h.vanilla_output(&projects[0], &args),
        h.hooked_output(&projects[1], &args),
    ]
    .map(|out| {
        (
            out.status.code(),
            npm_error_lines(&String::from_utf8_lossy(&out.stderr)),
        )
    });
    let reports = |(_, lines): &(Option<i32>, Vec<String>), code: &str| {
        lines.contains(&format!("npm error code {code}"))
    };
    let usual = codes_of_npm[0];
    assert!(reports(&ours, usual), "{strategy}: {ours:?}");
    assert!(
        codes_of_npm.iter().any(|code| reports(&npm, code)),
        "{strategy}: {npm:?}"
    );
    assert_eq!(ours.0, npm.0, "{strategy}");
    if reports(&npm, usual) {
        assert_eq!(ours, npm, "{strategy}");
    }
}
