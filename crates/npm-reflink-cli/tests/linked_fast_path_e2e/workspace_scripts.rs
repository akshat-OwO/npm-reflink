use super::*;

#[test]
fn linked_optional_workspace_dependencies_match_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("optws-template");
    h.write_npmrc_at(&template, "install-strategy=linked\n");
    let log_script = |name: &str| {
        format!(
            "node -e \"require('fs').appendFileSync(require('path').join(process.env.INIT_CWD, 'scripts.log'), '{name}\\n')\""
        )
    };
    let write_json = |rel: &str, value: Value| write_json_file(&template.join(rel), &value);
    write_json(
        "package.json",
        json!({
            "name": "linked-optional-workspaces",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "ws-needer": "^1.0.0" },
            "optionalDependencies": { "ws-opt": "*" }
        }),
    );
    write_json(
        "packages/ws-opt/package.json",
        json!({
            "name": "ws-opt",
            "version": "2.0.0",
            "bin": { "ws-opt": "bin/run.js" },
            "scripts": { "postinstall": log_script("ws-opt") }
        }),
    );
    fs::create_dir_all(template.join("packages/ws-opt/bin")).unwrap();
    fs::write(
        template.join("packages/ws-opt/bin/run.js"),
        "#!/usr/bin/env node\nconsole.log('ws-opt');\n",
    )
    .unwrap();
    write_json(
        "packages/ws-plain/package.json",
        json!({
            "name": "ws-plain",
            "version": "1.0.0",
            "scripts": { "postinstall": log_script("ws-plain") }
        }),
    );
    write_json(
        "packages/ws-optional-consumer/package.json",
        json!({
            "name": "ws-optional-consumer",
            "version": "1.0.0",
            "optionalDependencies": { "ws-opt": "*" },
            "scripts": { "postinstall": log_script("ws-optional-consumer") }
        }),
    );
    write_json(
        "packages/ws-peer-consumer/package.json",
        json!({
            "name": "ws-peer-consumer",
            "version": "1.0.0",
            "peerDependencies": { "ws-opt": "^2.0.0" },
            "peerDependenciesMeta": { "ws-opt": { "optional": true } },
            "scripts": { "postinstall": log_script("ws-peer-consumer") }
        }),
    );
    if h.vanilla_unless_npm_fails(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
        "npm error Cannot read properties of undefined (reading 'binPaths')",
    )
    .is_none()
    {
        return;
    }
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(template.join("package-lock.json")).unwrap())
            .unwrap();
    assert_eq!(
        lock["packages"]["node_modules/ws-needer"]["optionalDependencies"]["ws-opt"],
        json!("^2.0.0"),
        "ws-needer's optional dependency must resolve to the workspace link"
    );
    assert!(
        lock["packages"]
            .get("node_modules/ws-needer/node_modules/ws-opt")
            .is_none()
    );

    let workspaces = [
        "packages/ws-opt",
        "packages/ws-plain",
        "packages/ws-optional-consumer",
        "packages/ws-peer-consumer",
    ];
    let assert_parity = |vanilla: &Path, hooked: &Path, label: &str| {
        assert_dir_parity(vanilla, hooked, label);
        for ws in workspaces {
            assert_ws_nm_parity(vanilla, hooked, ws, label);
        }
        assert_eq!(
            fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).ok(),
            fs::read_to_string(hooked.join("node_modules/.package-lock.json")).ok(),
            "{label}: Hidden Lockfile"
        );
        let scripts = |dir: &Path| {
            let log = fs::read_to_string(dir.join("scripts.log")).unwrap_or_default();
            let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(scripts(vanilla), scripts(hooked), "{label}: scripts run");
    };

    for flags in [&[][..], &["--omit=optional"]] {
        let tag = if flags.is_empty() {
            "all"
        } else {
            "omit-optional"
        };
        let label = format!("linked optional workspace deps ({tag})");
        let ci: Vec<&str> = ["ci"]
            .iter()
            .chain(flags)
            .chain(&["--no-audit", "--no-fund"])
            .copied()
            .collect();

        let vanilla = h.path(&format!("optws-{tag}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        let v_out = h.vanilla(&vanilla, &ci);
        let store_siblings = vanilla.join("node_modules/ws-needer/..");
        assert!(store_siblings.join("ws-plain").is_symlink(), "{label}");
        assert_eq!(
            vanilla.join("node_modules/ws-opt").is_symlink(),
            flags.is_empty(),
            "{label}"
        );
        for unlinked in [
            store_siblings.join("ws-opt"),
            vanilla.join("packages/ws-optional-consumer/node_modules/ws-opt"),
            vanilla.join("packages/ws-peer-consumer/node_modules/ws-opt"),
        ] {
            assert!(!unlinked.exists(), "{label}: {}", unlinked.display());
        }

        let hooked = h.path(&format!("optws-{tag}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        let err = String::from_utf8_lossy(&out.stderr);
        if modern {
            assert!(
                err.contains("fast-path status=done"),
                "{label}: expected Fast-Path done:\n{err}"
            );
            assert_eq!(npm_summary(&out), npm_summary(&v_out), "{label}: summary");
        }
        assert_eq!(out.status.code(), v_out.status.code(), "{label}: exit code");
        assert_parity(&vanilla, &hooked, &label);

        let mut install: Vec<&str> = vec!["install"];
        install.extend(flags);
        install.extend(["--no-audit", "--no-fund"]);
        let npm_tree = snapshot_tree(&vanilla.join("node_modules"));
        let repeat = h.hooked(&vanilla, &install);
        let repeat_err = String::from_utf8_lossy(&repeat.stderr);
        if modern {
            assert!(
                repeat_err.contains("fast-path status=noop"),
                "{label}: expected repeat install no-op:\n{repeat_err}"
            );
        }
        assert_eq!(
            snapshot_tree(&vanilla.join("node_modules")),
            npm_tree,
            "{label}: repeat install must leave npm's tree unchanged"
        );
    }
}

fn read_scripts_log(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("scripts.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

#[test]
fn linked_store_linked_workspace_scripts_match_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("wsscripts-template");
    h.write_npmrc_at(&template, "install-strategy=linked\n");
    let all_scripts = json!({
        "preinstall": SCRIPT_ENV_LOGGER,
        "prepare": SCRIPT_ENV_LOGGER,
        "install": SCRIPT_ENV_LOGGER,
        "postinstall": SCRIPT_ENV_LOGGER,
    });
    write_json_file(
        &template.join("package.json"),
        &json!({
            "name": "linked-workspace-scripts",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "scripts": { "dependencies": SCRIPT_ENV_LOGGER },
            "dependencies": { "ws-scripted": "*", "ws-scripted-user": "^1.0.0" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-scripted/package.json"),
        &json!({
            "name": "ws-scripted",
            "version": "1.0.0",
            "bin": { "ws-scripted": "cli.js" },
            "scripts": all_scripts,
        }),
    );
    fs::write(
        template.join("packages/ws-scripted/cli.js"),
        "#!/usr/bin/env node\nconsole.log('ws-scripted');\n",
    )
    .unwrap();
    write_json_file(
        &template.join("packages/ws-required-consumer/package.json"),
        &json!({
            "name": "ws-required-consumer",
            "version": "1.0.0",
            "dependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-optional-consumer/package.json"),
        &json!({
            "name": "ws-optional-consumer",
            "version": "1.0.0",
            "optionalDependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-undeclared-scripted/package.json"),
        &json!({
            "name": "ws-undeclared-scripted",
            "version": "1.0.0",
            "scripts": { "prepare": SCRIPT_ENV_LOGGER, "postinstall": SCRIPT_ENV_LOGGER }
        }),
    );
    if h.vanilla_unless_npm_fails(
        &template,
        &[
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
        "npm error Cannot read properties of undefined (reading 'binPaths')",
    )
    .is_none()
    {
        return;
    }

    let workspaces = [
        "packages/ws-scripted",
        "packages/ws-required-consumer",
        "packages/ws-optional-consumer",
        "packages/ws-undeclared-scripted",
    ];
    let assert_parity = |vanilla: &Path, hooked: &Path, label: &str| {
        assert_dir_parity(vanilla, hooked, label);
        for ws in workspaces {
            assert_ws_nm_parity(vanilla, hooked, ws, label);
        }
    };
    let status = |out: &Output| {
        let err = String::from_utf8_lossy(&out.stderr);
        ["done", "noop", "fallback"]
            .into_iter()
            .find(|s| err.contains(&format!("fast-path status={s}")))
            .map(str::to_owned)
    };

    for (tag, extra) in [
        ("default", &[][..]),
        ("allow-all", &["--dangerously-allow-all-scripts"][..]),
    ] {
        let label = format!("linked workspace scripts ({tag})");
        let with = |args: &[&'static str]| -> Vec<&'static str> {
            args.iter()
                .chain(extra)
                .chain(&["--no-audit", "--no-fund"])
                .copied()
                .collect()
        };
        let ci = with(&["ci", "--foreground-scripts"]);

        let vanilla = h.path(&format!("wsscripts-{tag}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        let v_out = h.vanilla(&vanilla, &ci);
        let v_log = read_scripts_log(&vanilla);
        if modern && !extra.is_empty() {
            let events = |name: &str| -> Vec<String> {
                v_log
                    .iter()
                    .filter_map(|line| {
                        let entry: Value = serde_json::from_str(line).unwrap();
                        (entry[1] == name).then(|| entry[0].as_str().unwrap().to_owned())
                    })
                    .collect()
            };
            assert_eq!(
                events("ws-scripted"),
                ["preinstall", "install", "postinstall"]
                    .iter()
                    .flat_map(|event| [*event; 3])
                    .collect::<Vec<_>>(),
                "{label}: npm's runs of a store-linked workspace"
            );
            assert_eq!(
                events("ws-undeclared-scripted"),
                ["prepare", "postinstall"],
                "{label}: npm's runs of an undeclared workspace"
            );
        }

        let hooked = h.path(&format!("wsscripts-{tag}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        if modern {
            assert_eq!(
                status(&out).as_deref(),
                Some("done"),
                "{label}: expected Fast-Path done:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_eq!(out.status.code(), v_out.status.code(), "{label}");
        assert_parity(&vanilla, &hooked, &label);
        assert_eq!(
            read_scripts_log(&hooked),
            v_log,
            "{label}: scripts run, their order and environment"
        );

        let install = with(&["install"]);
        let h_repeat = h.path(&format!("wsscripts-{tag}-repeat"));
        copy_dir_recursive(&template, &h_repeat);
        h.vanilla(&h_repeat, &ci);
        for dir in [&vanilla, &h_repeat] {
            fs::remove_file(dir.join("scripts.log")).ok();
        }
        h.vanilla(&vanilla, &install);
        let out = h.hooked(&h_repeat, &install);
        if modern {
            assert_eq!(
                status(&out).as_deref(),
                Some("noop"),
                "{label} repeat install: expected a no-op:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_parity(&vanilla, &h_repeat, &format!("{label} repeat install"));
        assert_eq!(
            sorted(read_scripts_log(&h_repeat)),
            sorted(read_scripts_log(&vanilla)),
            "{label} repeat install: scripts run"
        );
    }
}

#[test]
fn repeat_install_relinks_bins_between_scripts_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    const BIN_OBSERVER: &str = r#"node -e "const fs = require('fs'), p = require('path'), nm = p.join(process.env.INIT_CWD, 'node_modules'); let target = null; try { target = fs.readlinkSync(p.join(nm, '.bin/tool')); } catch {} fs.appendFileSync(p.join(process.env.INIT_CWD, 'bins.log'), JSON.stringify([process.env.npm_lifecycle_event, target]) + '\n')""#;
    let h = LinkedHarness::new();
    let template = h.path("binphase-template");
    h.write_npmrc_at(&template, "install-strategy=hoisted\n");
    write_json_file(
        &template.join("package.json"),
        &json!({
            "name": "bin-phase",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "bin-host": "1.0.0", "ws-tool": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-tool/package.json"),
        &json!({
            "name": "ws-tool",
            "version": "1.0.0",
            "bin": { "tool": "cli.js" },
            "scripts": { "preinstall": BIN_OBSERVER, "install": BIN_OBSERVER },
        }),
    );
    let cli = template.join("packages/ws-tool/cli.js");
    fs::write(&cli, "#!/usr/bin/env node\nconsole.log('ws-tool');\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o644)).unwrap();
    }
    h.vanilla(
        &template,
        &[
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
    );

    let vanilla = h.path("binphase-vanilla");
    let hooked = h.path("binphase-hooked");
    for dir in [&vanilla, &hooked] {
        copy_dir_recursive(&template, dir);
        h.vanilla(
            dir,
            &["ci", "--foreground-scripts", "--no-audit", "--no-fund"],
        );
        fs::remove_file(dir.join("bins.log")).ok();
    }
    let install_args = ["install", "--foreground-scripts", "--no-audit", "--no-fund"];
    let v_out = h.vanilla_output(&vanilla, &install_args);
    let h_out = h.hooked_output(&hooked, &install_args);
    if active_npm_has_lifecycle_api() {
        let err = String::from_utf8_lossy(&h_out.stderr);
        assert!(
            err.contains("fast-path status=noop"),
            "expected repeat install noop:\n{err}"
        );
    }
    assert_eq!(h_out.status.code(), v_out.status.code());
    assert_dir_parity(&vanilla, &hooked, "bin phase repeat install");
    let v_log = fs::read_to_string(vanilla.join("bins.log")).unwrap_or_default();
    assert_eq!(
        fs::read_to_string(hooked.join("bins.log")).unwrap_or_default(),
        v_log,
        "bin targets observed by scripts differ from vanilla npm"
    );
    let seen: Vec<(String, String)> = v_log
        .lines()
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            (
                entry[0].as_str().unwrap().to_owned(),
                entry[1].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let target = |event: &str| {
        seen.iter()
            .find(|(ev, _)| ev == event)
            .map(|(_, at)| at.as_str())
            .unwrap_or_default()
    };
    assert!(
        target("preinstall").contains("bin-host") && target("install").contains("ws-tool"),
        "expected scripts to observe bin switch between preinstall and install: {seen:?}"
    );
}

#[test]
fn workspaces_without_packages_get_a_tree_only_where_npm_makes_one() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("nothing-template");
    h.write_npmrc_at(&template, "install-strategy=linked\n");
    write_json_file(
        &template.join("package.json"),
        &json!({ "name": "nothing", "version": "1.0.0", "workspaces": ["packages/*"] }),
    );
    write_json_file(
        &template.join("packages/alone/package.json"),
        &json!({ "name": "alone", "version": "1.0.0" }),
    );
    let lock_only = ["install", "--package-lock-only", "--no-audit", "--no-fund"];
    h.vanilla(&template, &lock_only);
    let [vanilla, hooked] = ["nothing-vanilla", "nothing-hooked"].map(|side| h.path(side));
    for dir in [&vanilla, &hooked] {
        copy_dir_recursive(&template, dir);
    }
    for (command, path) in [("ci", "done"), ("install", "noop")] {
        let args = [command, "--no-audit", "--no-fund"];
        let plain = h.vanilla(&vanilla, &args);
        let fast = h.hooked_output(&hooked, &args);
        assert_ok(&fast, command);
        let stderr = String::from_utf8_lossy(&fast.stderr);
        if active_npm_supports_modern_linked_layout() {
            assert!(
                stderr.contains(&format!("fast-path status={path}")),
                "{command}: {stderr}"
            );
            assert!(!vanilla.join("node_modules").exists(), "{command}");
        }
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{command}");
        assert_eq!(
            hooked.join("node_modules").exists(),
            vanilla.join("node_modules").exists(),
            "{command}"
        );
        assert_dir_parity(&vanilla, &hooked, command);
    }
}

#[test]
fn linked_unreviewed_warnings_match_npm_for_aliases_and_transitive_deps() {
    if !assert_npm_available()
        || !active_npm_supports_modern_linked_layout()
        || !active_npm_has_script_policy()
        || !active_npm_has_lifecycle_api()
    {
        return;
    }

    let warn_lines = |out: &Output| -> Vec<String> {
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter(|line| line.starts_with("npm warn install-scripts"))
            .map(str::to_owned)
            .collect()
    };

    let h = LinkedHarness::new();
    #[cfg(unix)]
    let npmrc_extra = {
        use std::os::unix::fs::PermissionsExt as _;
        let shell = h.path("noop-shell.sh");
        fs::write(&shell, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
        format!(
            "install-strategy=linked\nscript-shell={}\n",
            shell.display()
        )
    };
    #[cfg(not(unix))]
    let npmrc_extra = "install-strategy=linked\n".to_owned();
    let cases = [
        (
            "aliases-and-transitive",
            if cfg!(unix) {
                json!({
                    "alias-a": "npm:scripted-leaf@1.0.0",
                    "alias-b": "npm:scripted-leaf@1.0.0",
                    "scripted-wrapper": "1.0.0",
                    "gyp-scripted": "1.0.0"
                })
            } else {
                json!({
                    "alias-a": "npm:scripted-leaf@1.0.0",
                    "alias-b": "npm:scripted-leaf@1.0.0",
                    "scripted-wrapper": "1.0.0"
                })
            },
        ),
        ("transitive-only", json!({ "scripted-wrapper": "1.0.0" })),
    ];

    for (case, deps) in cases {
        for strip_resolved in [false, true] {
            let tag = format!(
                "{case}-{}",
                if strip_resolved {
                    "no-resolved"
                } else {
                    "resolved"
                }
            );
            let template = h.path(&format!("{tag}-template"));
            h.write_npmrc_at(&template, &npmrc_extra);
            write_json_file(
                &template.join("package.json"),
                &json!({
                    "name": tag,
                    "version": "1.0.0",
                    "dependencies": deps
                }),
            );
            h.vanilla(
                &template,
                &[
                    "install",
                    "--package-lock-only",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                ],
            );
            if strip_resolved {
                let lock_path = template.join("package-lock.json");
                let mut lock: Value =
                    serde_json::from_slice(&fs::read(&lock_path).unwrap()).unwrap();
                if let Some(pkgs) = lock["packages"].as_object_mut() {
                    for entry in pkgs.values_mut() {
                        if let Some(obj) = entry.as_object_mut()
                            && obj.get("link") != Some(&json!(true))
                        {
                            obj.remove("resolved");
                        }
                    }
                }
                write_json_file(&lock_path, &lock);
            }

            let vanilla = h.path(&format!("{tag}-vanilla"));
            let hooked = h.path(&format!("{tag}-hooked"));
            copy_dir_recursive(&template, &vanilla);
            copy_dir_recursive(&template, &hooked);
            if strip_resolved {
                let warm = h.path(&format!("{tag}-warm"));
                copy_dir_recursive(&template, &warm);
                h.hooked(
                    &warm,
                    &["ci", "--ignore-scripts", "--no-audit", "--no-fund"],
                );
            }

            for (cmd, expected_path) in [("ci", "done"), ("install", "noop")] {
                let args = [cmd, "--no-audit", "--no-fund"];
                let v_out = h.vanilla(&vanilla, &args);
                let h_out = h.hooked(&hooked, &args);
                let h_stderr = String::from_utf8_lossy(&h_out.stderr);
                assert!(
                    h_stderr.contains(&format!("fast-path status={expected_path}")),
                    "{tag} {cmd}: expected {expected_path}:\n{h_stderr}"
                );
                let v_lines = warn_lines(&v_out);
                let h_lines = warn_lines(&h_out);
                assert!(
                    !v_lines.is_empty(),
                    "{tag} {cmd}: expected warning from plain npm"
                );
                assert_eq!(h_lines, v_lines, "{tag} {cmd}: warning must match npm");
            }
        }
    }
}
