use super::*;

#[test]
fn linked_fast_path_matches_vanilla_across_complex_graph() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("template");
    fs::create_dir_all(template.join("packages/ws-declared/bin")).unwrap();
    fs::create_dir_all(template.join("packages/ws-undeclared")).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-monorepo",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "diamond-top": "^1.0.0",
                "cyc-a": "^1.0.0",
                "opt-consumer": "^1.0.0",
                "opt-peer": "^1.0.0",
                "my-alias": "npm:real-pkg@^1.0.0",
                "scripted-consumer": "^1.0.0",
                "ws-declared": "*"
            },
            "devDependencies": {
                "dev-tool": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-declared/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws-declared",
            "version": "1.0.0",
            "bin": { "ws-bin": "bin/run.js" },
            "dependencies": { "@scope/cli": "^1.0.0" },
            "scripts": {
                "postinstall": "node -e \"require('fs').writeFileSync('ws-declared.ok', '1')\""
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-declared/bin/run.js"),
        "#!/usr/bin/env node\nconsole.log('ws');\n",
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-undeclared/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws-undeclared",
            "version": "1.0.0",
            "dependencies": {
                "@scope/cli": "^1.0.0",
                "ws-declared": "*"
            },
            "scripts": {
                "postinstall": "node -e \"require('fs').writeFileSync('ws-undeclared.ok', '1')\""
            }
        }))
        .unwrap(),
    )
    .unwrap();

    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let vanilla = h.path("vanilla");
    copy_dir_recursive(&template, &vanilla);
    let v_out = h.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    assert!(
        vanilla.join("node_modules/.store").is_dir(),
        "vanilla npm must create node_modules/.store"
    );

    let cold = h.path("cold");
    copy_dir_recursive(&template, &cold);
    let cold_out = h.hooked(&cold, &["ci", "--no-audit", "--no-fund"]);
    let cold_err = String::from_utf8_lossy(&cold_out.stderr);
    if modern {
        assert!(
            cold_err.contains("fast-path status=prefetch")
                && cold_err.contains("fast-path status=done"),
            "expected cold linked Fast-Path prefetch+done:\n{cold_err}"
        );
        assert_eq!(
            npm_summary(&cold_out),
            npm_summary(&v_out),
            "added summary count mismatch"
        );
    } else {
        assert!(
            cold_err.contains("fast-path status=fallback")
                && cold_err.contains("unsupported install-strategy"),
            "expected npm 10 fallback:\n{cold_err}"
        );
    }
    assert_dir_parity(&vanilla, &cold, "cold linked ci");
    assert_ws_nm_parity(&vanilla, &cold, "packages/ws-declared", "cold linked ci");
    assert_ws_nm_parity(&vanilla, &cold, "packages/ws-undeclared", "cold linked ci");
    for marker in [
        "packages/ws-declared/ws-declared.ok",
        "packages/ws-undeclared/ws-undeclared.ok",
    ] {
        assert_eq!(
            cold.join(marker).is_file(),
            vanilla.join(marker).is_file(),
            "cold linked ci: {marker}"
        );
    }

    let warm = h.path("warm");
    copy_dir_recursive(&template, &warm);
    let warm_out = h.hooked(&warm, &["ci", "--no-audit", "--no-fund"]);
    let warm_err = String::from_utf8_lossy(&warm_out.stderr);
    if modern {
        assert!(
            warm_err.contains("fast-path status=done")
                && !warm_err.contains("fast-path status=prefetch"),
            "expected warm linked Fast-Path done without prefetch:\n{warm_err}"
        );
    }
    assert_dir_parity(&vanilla, &warm, "warm linked ci");
    assert_ws_nm_parity(&vanilla, &warm, "packages/ws-declared", "warm linked ci");
    assert_ws_nm_parity(&vanilla, &warm, "packages/ws-undeclared", "warm linked ci");

    let noop_out = h.hooked(&warm, &["install", "--no-audit", "--no-fund"]);
    let noop_err = String::from_utf8_lossy(&noop_out.stderr);
    if modern {
        assert!(
            noop_err.contains("fast-path status=noop"),
            "expected repeat linked npm install noop:\n{noop_err}"
        );
    }
    assert_dir_parity(&vanilla, &warm, "repeat linked install noop");

    for ws in ["packages/ws-declared", "packages/ws-undeclared"] {
        assert!(
            warm.join(ws).join("node_modules").is_dir(),
            "expected existing workspace tree at {ws}/node_modules before replacement ci"
        );
    }
    let replace_out = h.hooked(
        &warm,
        &["ci", "--ignore-scripts", "--no-audit", "--no-fund"],
    );
    let replace_err = String::from_utf8_lossy(&replace_out.stderr);
    if modern {
        assert!(
            replace_err.contains("fast-path status=done"),
            "expected warm replacement linked Fast-Path done:\n{replace_err}"
        );
    }
    let mtime = |rel: &str| fs::metadata(warm.join(rel)).unwrap().modified().unwrap();
    for ws in ["packages/ws-declared", "packages/ws-undeclared"] {
        assert!(
            mtime(ws) <= mtime("node_modules/.package-lock.json"),
            "{ws} is newer than the Hidden Lockfile after replacing its node_modules"
        );
    }
    let after_replace_out = h.hooked(
        &warm,
        &["install", "--ignore-scripts", "--no-audit", "--no-fund"],
    );
    let after_replace_err = String::from_utf8_lossy(&after_replace_out.stderr);
    if modern {
        assert!(
            after_replace_err.contains("fast-path status=noop"),
            "expected repeat linked npm install noop after workspace replacement:\n{after_replace_err}"
        );
    }

    let omit_vanilla = h.path("omit-vanilla");
    let omit_hooked = h.path("omit-hooked");
    copy_dir_recursive(&template, &omit_vanilla);
    copy_dir_recursive(&template, &omit_hooked);
    if h.vanilla_unless_npm_fails(
        &omit_vanilla,
        &["ci", "--omit=dev", "--no-audit", "--no-fund"],
        "npm error Cannot read properties of undefined (reading 'isProjectRoot')",
    )
    .is_none()
    {
        return;
    }
    let omit_out = h.hooked(
        &omit_hooked,
        &["ci", "--omit=dev", "--no-audit", "--no-fund"],
    );
    let omit_err = String::from_utf8_lossy(&omit_out.stderr);
    if modern {
        assert!(
            omit_err.contains("fast-path status=done"),
            "expected linked --omit=dev Fast-Path done:\n{omit_err}"
        );
    }
    assert_dir_parity(&omit_vanilla, &omit_hooked, "linked ci --omit=dev");
    assert_ws_nm_parity(
        &omit_vanilla,
        &omit_hooked,
        "packages/ws-declared",
        "linked ci --omit=dev",
    );
    assert_ws_nm_parity(
        &omit_vanilla,
        &omit_hooked,
        "packages/ws-undeclared",
        "linked ci --omit=dev",
    );
}

#[test]
fn linked_omit_keeps_omitted_transitive_deps_in_store_keys() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("omit-template");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-omit",
            "version": "1.0.0",
            "dependencies": {
                "opt-host": "^1.0.0",
                "peer-host": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    for flag in ["--omit=optional", "--omit=peer"] {
        let label = format!("linked ci {flag}");
        let tag = flag.trim_start_matches("--omit=");
        let vanilla = h.path(&format!("omit-{tag}-vanilla"));
        let hooked = h.path(&format!("omit-{tag}-hooked"));
        copy_dir_recursive(&template, &vanilla);
        copy_dir_recursive(&template, &hooked);
        h.vanilla(&vanilla, &["ci", flag, "--no-audit", "--no-fund"]);
        let out = h.hooked(&hooked, &["ci", flag, "--no-audit", "--no-fund"]);
        let err = String::from_utf8_lossy(&out.stderr);
        if modern {
            assert!(
                err.contains("fast-path status=done"),
                "expected {label} Fast-Path done:\n{err}"
            );
        }
        assert_dir_parity(&vanilla, &hooked, &label);

        let npm_tree = snapshot_tree(&vanilla.join("node_modules"));
        let npm_lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
        let repeat = h.hooked(&vanilla, &["install", flag, "--no-audit", "--no-fund"]);
        let repeat_err = String::from_utf8_lossy(&repeat.stderr);
        if modern {
            assert!(
                repeat_err.contains("fast-path status=noop"),
                "expected repeat {label} over npm's tree to be a no-op:\n{repeat_err}"
            );
        }
        assert_eq!(
            snapshot_tree(&vanilla.join("node_modules")),
            npm_tree,
            "repeat {label} must leave npm's tree unchanged"
        );
        assert_eq!(
            fs::read_to_string(vanilla.join("package-lock.json")).unwrap(),
            npm_lock,
            "repeat {label} must leave package-lock.json unchanged"
        );
    }
}

#[test]
fn linked_and_hoisted_strategy_switching_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("switch-template");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "switch-app",
            "version": "1.0.0",
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "shared-leaf": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let proj2 = h.path("switch-ci");
    copy_dir_recursive(&template, &proj2);
    let out = h.hooked(&proj2, &["ci", "--no-audit", "--no-fund"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("fast-path status=done"),
        "initial hoisted ci should take Fast-Path"
    );
    assert!(!proj2.join("node_modules/.store").exists());
    let ci_linked = h.hooked(
        &proj2,
        &["ci", "--install-strategy=linked", "--no-audit", "--no-fund"],
    );
    let ci_err = String::from_utf8_lossy(&ci_linked.stderr);
    if modern {
        assert!(
            ci_err.contains("fast-path status=done"),
            "npm ci --install-strategy=linked should take Fast-Path:\n{ci_err}"
        );
    }

    let vanilla_linked = h.path("vanilla-linked");
    copy_dir_recursive(&template, &vanilla_linked);
    h.vanilla(
        &vanilla_linked,
        &["ci", "--install-strategy=linked", "--no-audit", "--no-fund"],
    );
    assert_dir_parity(&vanilla_linked, &proj2, "ci --install-strategy=linked");

    let back_install = h.hooked(&proj2, &["install", "--no-audit", "--no-fund"]);
    let back_err = String::from_utf8_lossy(&back_install.stderr);
    assert!(
        !back_err.contains("fast-path status=noop"),
        "switching linked -> hoisted via npm install must not noop:\n{back_err}"
    );
    if modern {
        assert!(
            !proj2.join("node_modules/.store").exists(),
            "switched hoisted tree must not retain .store"
        );
    }

    if modern {
        let stale = h.path("stale-store");
        copy_dir_recursive(&template, &stale);
        h.write_npmrc(&stale, "install-strategy=linked\n");
        h.hooked(&stale, &["ci", "--no-audit", "--no-fund"]);
        fs::create_dir_all(stale.join("node_modules/.store/orphan@1.0.0-abc/node_modules/orphan"))
            .unwrap();
        let after = h.hooked(&stale, &["install", "--no-audit", "--no-fund"]);
        let after_err = String::from_utf8_lossy(&after.stderr);
        assert!(
            !after_err.contains("fast-path status=noop"),
            "orphaned .store dir must invalidate linked noop:\n{after_err}"
        );
        let expected = if active_npm_supports_linked_in_place() {
            "fast-path status=done"
        } else {
            "fast-path status=fallback"
        };
        assert!(after_err.contains(expected), "{expected}:\n{after_err}");
        assert!(
            !stale.join("node_modules/.store/orphan@1.0.0-abc").exists(),
            "the install should remove orphaned .store dir"
        );
    }
}

#[cfg(unix)]
#[test]
fn linked_git_dependency_uses_fast_path_and_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let git_url = bare_git_dependency(
        h.tmp.path(),
        "linked-git-dep",
        &[
            (
                "package.json",
                r#"{"name":"linked-git-dep","version":"1.0.0","main":"index.js"}"#,
            ),
            ("index.js", "module.exports = 'from-git';\n"),
        ],
    );

    let tpl = h.path("git-tpl");
    fs::create_dir_all(&tpl).unwrap();
    h.write_npmrc(&tpl, "install-strategy=linked\nallow-git=all\n");
    fs::write(
        tpl.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-git-app",
            "version": "1.0.0",
            "dependencies": {
                "linked-git-dep": git_url,
                "shared-leaf": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &tpl,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let vanilla = h.path("git-vanilla");
    let first = h.path("git-first");
    let second = h.path("git-second");
    for d in [&vanilla, &first, &second] {
        copy_dir_recursive(&tpl, d);
    }

    h.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    let first_out = h.hooked(&first, &["ci", "--no-audit", "--no-fund"]);
    let first_err = String::from_utf8_lossy(&first_out.stderr);
    if modern {
        assert!(
            first_err.contains("fast-path status=done"),
            "expected linked Git dep first install to finish on Fast-Path:\n{first_err}"
        );
    }
    assert_dir_parity(&vanilla, &first, "linked git dep first ci");

    let second_out = h.hooked(&second, &["ci", "--no-audit", "--no-fund"]);
    let second_err = String::from_utf8_lossy(&second_out.stderr);
    if modern {
        assert!(
            second_err.contains("fast-path status=done")
                && !second_err.contains("fast-path status=prefetch"),
            "expected linked Git dep warm install to hit Git Memo without prefetch:\n{second_err}"
        );
    }
    assert_dir_parity(&vanilla, &second, "linked git dep warm ci");
}

#[test]
fn ci_keeps_locked_root_metadata_and_runs_current_manifest_scripts() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("template");
    h.write_npmrc_at(&template, "");
    let mut manifest = json!({
        "name": "original", "version": "1.0.0",
        "dependencies": {"@scope/cli": "1.0.0"},
        "scripts": {"postinstall": "node -p \"process.env.npm_package_name + '@' + process.env.npm_package_version\""}
    });
    write_json_file(&template.join("package.json"), &manifest);
    let args = ["ci", "--no-audit", "--no-fund"];
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(template.join("package-lock.json")).unwrap()).unwrap();
    let warm = h.path("warm");
    copy_dir_recursive(&template, &warm);
    h.hooked(&warm, &args);

    for (case, name, version) in [
        ("name", "renamed", "1.0.0"),
        ("version", "original", "2.0.0"),
        ("both", "renamed", "2.0.0"),
        ("missing-entry-name", "renamed", "2.0.0"),
        ("missing-header", "renamed", "2.0.0"),
        ("null-header", "renamed", "2.0.0"),
        ("linked", "renamed", "2.0.0"),
    ] {
        let plain = h.path(&format!("{case}-plain"));
        let hooked = h.path(&format!("{case}-hooked"));
        copy_dir_recursive(&template, &plain);
        manifest["name"] = json!(name);
        manifest["version"] = json!(version);
        write_json_file(&plain.join("package.json"), &manifest);
        let mut input = lock.clone();
        if case == "missing-entry-name" {
            input["packages"][""]
                .as_object_mut()
                .unwrap()
                .remove("name");
        }
        if case == "null-header" {
            input["name"] = Value::Null;
            input["version"] = Value::Null;
        }
        if case == "missing-header" {
            let header = input.as_object_mut().unwrap();
            header.remove("name");
            header.remove("version");
        }
        if case == "linked" {
            h.write_npmrc(&plain, "install-strategy=linked\n");
        }
        write_json_file(&plain.join("package-lock.json"), &input);
        copy_dir_recursive(&plain, &hooked);
        let expected = h.vanilla(&plain, &args);
        let actual = h.hooked(&hooked, &args);
        let status = if case == "linked" && !active_npm_supports_modern_linked_layout() {
            "fast-path status=fallback"
        } else {
            "fast-path status=done"
        };
        let stderr = stderr_str(&actual);
        assert!(stderr.contains(status), "{case}: {stderr}");
        assert_dir_parity(&plain, &hooked, case);
        let hidden =
            |dir: &Path| fs::read_to_string(dir.join("node_modules/.package-lock.json")).unwrap();
        assert_eq!(hidden(&hooked), hidden(&plain), "{case}");
        let output = |out: &Output| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(strip_npm_summary_duration)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(output(&actual), output(&expected), "{case}");
        assert!(
            output(&expected).contains(&format!("{name}@{version}")),
            "{case}"
        );
        let messages = |out: &Output| {
            stderr_str(out)
                .lines()
                .filter(|line| {
                    !line.starts_with("[npm-reflink]")
                        && !line.starts_with("npm-reflink: copy-on-write fallback for devices")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(messages(&actual), messages(&expected), "{case}");
    }
}
