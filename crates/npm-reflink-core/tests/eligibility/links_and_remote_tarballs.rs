use super::*;

#[test]
fn non_workspace_file_links_and_targets_outside_node_modules() {
    let base_lock = || {
        j(
            r#"{"name":"root","lockfileVersion":3,"requires":true,"packages":{"":{"name":"root","workspaces":["packages/*"]},"node_modules/@demo/api":{"resolved":"packages/api","link":true},"node_modules/@demo/code":{"resolved":"vendor/code","link":true},"packages/api":{"name":"@demo/api","version":"1.0.0","devDependencies":{"@demo/code":"file:../../vendor/code"}},"vendor/code":{"name":"@demo/code","version":"0.1.0","dev":true,"bin":{"demo-code":"bin/cli.js"}}}}"#,
        )
    };
    let setup = || {
        let tmp = TempDir::new().unwrap();
        write_json(
            &tmp.path().join("package.json"),
            &j(r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#),
        );
        write_json(
            &tmp.path().join("packages/api/package.json"),
            &j(
                r#"{"name":"@demo/api","version":"1.0.0","devDependencies":{"@demo/code":"file:../../vendor/code"}}"#,
            ),
        );
        write_json(
            &tmp.path().join("vendor/code/package.json"),
            &j(r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"}}"#),
        );
        fs::create_dir_all(tmp.path().join("vendor/code/bin")).unwrap();
        fs::write(
            tmp.path().join("vendor/code/bin/cli.js"),
            "#!/usr/bin/env node\n",
        )
        .unwrap();
        write_json(&tmp.path().join("package-lock.json"), &base_lock());
        tmp
    };
    let eval = |d: &Path, extra: &[&str]| {
        let mut args = vec!["ci", "--ignore-scripts"];
        args.extend_from_slice(extra);
        eval_dir_rt(d, &args, darwin(), &empty_env(), Some(&no_npm_runtime()))
    };

    let tmp = setup();
    let Eligibility::Eligible(plan) = eval(tmp.path(), &[]) else {
        panic!("expected eligible")
    };
    let link = plan
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/@demo/code")
        .unwrap();
    assert!(
        matches!(&link.kind, PlannedNodeKind::Link { link_target } if link_target == "vendor/code")
    );
    assert!(
        link.dev
            && link.bins.get("demo-code").map(String::as_str) == Some("bin/cli.js")
            && !plan.nodes.iter().any(|n| n.path == "vendor/code")
    );
    let Eligibility::Eligible(omit) = eval(tmp.path(), &["--omit=dev"]) else {
        panic!("expected eligible")
    };
    assert!(
        omit.omitted.contains("node_modules/@demo/code") && omit.omitted.contains("vendor/code")
    );

    for (patch, field) in [
        (r#"{"license":"MIT"}"#, "license"),
        (r#"{"funding":"https://x.test"}"#, "funding"),
        (r#"{"engines":{"node":">=18"}}"#, "engines"),
        (r#"{"scripts":{"postinstall":"x"}}"#, "hasInstallScript"),
        (r#"{"dependencies":{"extra":"1.0.0"}}"#, "dependencies"),
        (r#"{"name":"@demo/wrong"}"#, "name"),
        (r#"{"version":"0.2.0"}"#, "version"),
    ] {
        let t = setup();
        let mut m =
            j(r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"}}"#);
        m.as_object_mut()
            .unwrap()
            .extend(j(patch).as_object().unwrap().clone());
        write_json(&t.path().join("vendor/code/package.json"), &m);
        for args in [&[][..], &["--omit=dev"]] {
            assert!(
                matches!(eval(t.path(), args), Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, ref detail }) if path == "vendor/code" && detail.contains(field)),
                "{field}"
            );
        }
    }

    let t = setup();
    write_json(
        &t.path().join("vendor/code/package.json"),
        &j(
            r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"},"license":{"type":"MIT","url":"https://x.test"},"funding":"https://f.test","engines":{}}"#,
        ),
    );
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "vendor/code",
        "license",
        json!("MIT"),
    );
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "vendor/code",
        "funding",
        j(r#"{"url":"https://f.test"}"#),
    );
    assert!(eval(t.path(), &[]).is_eligible());

    let t = setup();
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "os",
        j(r#"["win32"]"#),
    );
    assert!(
        matches!(eval(t.path(), &[]), Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. }) if path == "vendor/code")
    );
    let t = setup();
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "engines",
        j(r#"{"node":">=999.0.0"}"#),
    );
    assert_incompatible_engine(&eval(t.path(), &["--engine-strict"]), "vendor/code");

    for (spec, ok) in [
        ("link:../../vendor/code", false),
        ("npm:@demo/code@file:../../vendor/code", false),
        ("file:../../vendor/other", false),
        ("FILE:../../vendor/code", true),
        ("../../vendor/code", true),
        ("./../../vendor//code/", true),
        ("../vendor/code", false),
    ] {
        let t = setup();
        set_manifest_field(
            &t.path().join("packages/api/package.json"),
            "devDependencies",
            json!({"@demo/code": spec}),
        );
        set_lock_entry_field(
            &t.path().join("package-lock.json"),
            "packages/api",
            "devDependencies",
            json!({"@demo/code": spec}),
        );
        assert_eq!(eval(t.path(), &[]).is_eligible(), ok, "{spec}");
    }

    let t = setup();
    let mut with_nm = base_lock();
    with_nm["packages"]["vendor/code"]["dependencies"] = j(r#"{"sub":"1.0.0"}"#);
    with_nm["packages"]["vendor/code/node_modules/sub"] =
        reg_entry_extra("sub", "1.0.0", j(r#"{"dev":true}"#));
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "dependencies",
        j(r#"{"sub":"1.0.0"}"#),
    );
    write_json(&t.path().join("package-lock.json"), &with_nm);
    let Eligibility::Eligible(plan) = eval(t.path(), &[]) else {
        panic!("a folder can have its own packages")
    };
    assert!(
        plan.nodes
            .iter()
            .any(|n| n.path == "vendor/code/node_modules/sub" && n.dev)
    );
    #[cfg(unix)]
    {
        fs::rename(t.path().join("vendor/code"), t.path().join("vendor/real")).unwrap();
        std::os::unix::fs::symlink("real", t.path().join("vendor/code")).unwrap();
        assert!(matches!(
            eval(t.path(), &[]),
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ));
    }

    for (contents, expected) in [
        (None, "its folder has no `package.json`"),
        (Some(b"\xff"), "its folder or `package.json` can't be read"),
    ] {
        let t = setup();
        let manifest = t.path().join("vendor/code/package.json");
        match contents {
            Some(contents) => fs::write(manifest, contents).unwrap(),
            None => fs::remove_file(manifest).unwrap(),
        }
        assert!(
            matches!(eval(t.path(), &[]), Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { ref detail, .. }) if detail == expected),
            "{expected}"
        );
    }

    let t = setup();
    let mut stray = base_lock();
    stray["packages"]["vendor/unlinked"] = j(r#"{"name":"stray","version":"1.0.0"}"#);
    write_json(&t.path().join("package-lock.json"), &stray);
    assert!(
        matches!(eval(t.path(), &[]), Eligibility::Ineligible(IneligibleReason::InvalidLocation { ref path, .. } | IneligibleReason::ExtraneousPackage { ref path, .. }) if path == "vendor/unlinked")
    );

    let t = setup();
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "node_modules/@demo/code",
        "resolved",
        json!("../outside/code"),
    );
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::InvalidLocation { .. })
    ));

    let t = setup();
    fs::remove_dir_all(t.path().join("vendor/code")).unwrap();
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    fs::write(t.path().join("vendor/code"), b"not-a-dir").unwrap();
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    #[cfg(unix)]
    {
        fs::remove_file(t.path().join("vendor/code")).unwrap();
        let outside = TempDir::new().unwrap();
        write_json(
            &outside.path().join("package.json"),
            &j(r#"{"name":"@demo/code","version":"0.1.0"}"#),
        );
        std::os::unix::fs::symlink(outside.path(), t.path().join("vendor/code")).unwrap();
        assert!(matches!(
            eval(t.path(), &[]),
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ));
    }

    let t = setup();
    write_json(
        &t.path().join("vendor/extra/package.json"),
        &j(r#"{"name":"extra","version":"2.0.0"}"#),
    );
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "devDependencies",
        j(r#"{"extra":"file:../extra"}"#),
    );
    set_manifest_field(
        &t.path().join("package.json"),
        "dependencies",
        j(r#"{"reg":"1.0.0"}"#),
    );
    let mut lock_dev = base_lock();
    lock_dev["packages"][""]["dependencies"] = j(r#"{"reg":"1.0.0"}"#);
    lock_dev["packages"]["node_modules/reg"] = reg_entry_extra(
        "reg",
        "1.0.0",
        j(r#"{"devDependencies":{"ghost":"1.0.0"}}"#),
    );
    lock_dev["packages"]["vendor/code"]["devDependencies"] = j(r#"{"extra":"file:../extra"}"#);
    lock_dev["packages"]["node_modules/extra"] = j(r#"{"resolved":"vendor/extra","link":true}"#);
    lock_dev["packages"]["vendor/extra"] = j(r#"{"version":"2.0.0","dev":true}"#);
    write_json(&t.path().join("package-lock.json"), &lock_dev);
    assert!(eval_with_npm(t.path(), "12.2.3", &["ci"]).is_eligible());
    fs::write(t.path().join(".npmrc"), "allow-directory=root\n").unwrap();
    assert_unsupported_config(
        &eval_with_npm(t.path(), "12.2.3", &["ci"]),
        "allow-directory",
    );
}

#[test]
fn remote_https_tarballs_with_sha512_respect_allow_remote_and_guards() {
    let url = "https://cdn.example.com/pkg/pkg-1.0.0.tgz";
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": url}});
    let pkgs =
        json!({"node_modules/pkg": {"version": "1.0.0", "resolved": url, "integrity": ZERO_SRI}});

    for (rc, ver, ok) in [
        ("", "12.2.3", false),
        ("allow-remote=none\n", "12.2.3", false),
        ("allow-remote=root\n", "12.2.3", true),
        ("allow-remote=all\n", "12.2.3", true),
        ("", "11.21.3", true),
        ("", "10.9.11", true),
    ] {
        let res = eval_lock(
            "ci",
            &[],
            &cfg_rc(rc).with_npm_version(ver),
            &root,
            pkgs.clone(),
        );
        if ok {
            let Eligibility::Eligible(p) = res else {
                panic!("rc={rc:?} npm={ver}")
            };
            let spec = p.prefetch.get("node_modules/pkg").unwrap();
            assert!(!spec.allow_remote_all && spec.is_root);
        } else {
            assert_unsupported_config(&res, "allow-remote");
        }
    }

    let tr_root =
        json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": url, "mid": "1.0.0"}});
    let tr_pkgs = json!({
        "node_modules/mid": reg_entry_extra("mid", "1.0.0", json!({"dependencies": {"pkg": url}})),
        "node_modules/pkg": {"version": "1.0.0", "resolved": url, "integrity": ZERO_SRI},
    });
    assert_unsupported_config(
        &eval_lock(
            "ci",
            &[],
            &cfg_rc("allow-remote=root\n").with_npm_version("12.2.3"),
            &tr_root,
            tr_pkgs.clone(),
        ),
        "allow-remote",
    );
    let cfg_all = cfg_rc("allow-remote=all\n").with_npm_version("12.2.3");
    assert!(eval_lock("ci", &[], &cfg_all, &tr_root, tr_pkgs).is_eligible());

    for (req, res_url, int, ok) in [
        (
            "http://cdn.example.com/p.tgz",
            "http://cdn.example.com/p.tgz",
            Some(ZERO_SRI),
            false,
        ),
        (url, url, None, false),
        (url, url, Some("sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA="), false),
        (
            "https://cdn.example.com/p.tgz#deadbeef",
            "https://cdn.example.com/p.tgz#deadbeef",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/p.git",
            "https://cdn.example.com/p.git",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/dl?v=2",
            "https://cdn.example.com/dl?v=1",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/dl?v=2",
            "https://cdn.example.com/dl?v=2",
            Some(ZERO_SRI),
            true,
        ),
        (
            "https://alice@cdn.example.com/p.tgz",
            "https://bob@cdn.example.com/p.tgz",
            Some(ZERO_SRI),
            false,
        ),
        (
            "npm:pkg@https://cdn.example.com/pkg/pkg-1.0.0.tgz",
            url,
            Some(ZERO_SRI),
            false,
        ),
    ] {
        let mut entry = json!({"version": "1.0.0", "resolved": res_url});
        if let Some(i) = int {
            entry["integrity"] = json!(i);
        }
        let r = json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": req}});
        assert_eq!(
            eval_lock("ci", &[], &cfg_all, &r, json!({"node_modules/pkg": entry})).is_eligible(),
            ok,
            "{req}"
        );
    }
}

#[test]
fn a_bundled_link_to_a_skipped_package_goes_to_npm_that_loses_the_package() {
    let root = json!({
        "name": "app",
        "version": "1.0.0",
        "optionalDependencies": {"skipped": "*"},
    });
    let link = "node_modules/skipped/node_modules/bundler/node_modules/copy/node_modules/skipped";
    let lock = |copy_needs: &str| {
        json!({
            "node_modules/leaf": reg_entry_extra("leaf", "1.0.0", j(r#"{"optional":true}"#)),
            "node_modules/skipped": reg_entry_extra("skipped", "2.0.0", j(
                r#"{"optional":true,"os":["!darwin"],"dependencies":{"bundler":"1.0.0","leaf":"1.0.0"}}"#,
            )),
            "node_modules/skipped/node_modules/bundler": reg_entry_extra("bundler", "1.0.0", j(
                r#"{"optional":true,"dependencies":{"copy":"1.0.0"},"bundleDependencies":["copy"]}"#,
            )),
            "node_modules/skipped/node_modules/bundler/node_modules/copy": {
                "version": "1.0.0",
                "inBundle": true,
                "optional": true,
                "optionalDependencies": {"skipped": copy_needs},
            },
            "node_modules/skipped/node_modules/bundler/node_modules/skipped": {
                "version": "1.0.0",
                "inBundle": true,
                "optional": true,
            },
        })
    };
    let mut linked = lock("^2.0.0");
    linked[link] = json!({"resolved": "node_modules/skipped", "link": true});
    let satisfied = lock("^1.0.0");
    let mut unbundled = lock("^1.0.0");
    let entries = unbundled.as_object_mut().unwrap();
    entries.retain(|loc, _| !loc.contains("/bundler/"));
    entries["node_modules/skipped/node_modules/bundler"] =
        reg_entry_extra("bundler", "1.0.0", j(r#"{"optional":true}"#));

    for (case, npm, packages, goes_to_npm) in [
        ("linked", "10.9.11", &linked, true),
        ("linked", "11.6.1", &linked, true),
        ("the bundle has the version", "10.9.11", &satisfied, false),
        ("the bundle has the version", "11.21.3", &satisfied, false),
        ("no bundle", "10.9.11", &unbundled, false),
    ] {
        let config = cfg_rc("").with_npm_version(npm);
        let decision = eval_lock("ci", &[], &config, &root, packages.clone());
        if goes_to_npm {
            assert!(
                matches!(&decision, Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { path, target, .. }) if path == link && target == "node_modules/skipped"),
                "{case}, npm {npm}: {decision:?}"
            );
        } else {
            assert!(decision.is_eligible(), "{case}, npm {npm}: {decision:?}");
        }
    }
}

#[test]
fn npm_before_11_3_does_not_list_the_package_a_skipped_one_links_to() {
    let dir = TempDir::new().unwrap();
    let root = json!({
        "name": "root", "version": "1.0.0",
        "dependencies": {"kept": "1.0.0"},
    });
    let kept = json!({"dependencies": {"looped": "1.0.0"}});
    let looped = json!({
        "dependencies": {"inside": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
    });
    let skipped = json!({
        "optional": true, "os": ["darwin"], "dependencies": {"looped": "1.0.0"},
    });
    let lockfile = json!({
        "lockfileVersion": 3, "name": "root", "version": "1.0.0", "requires": true,
        "packages": {
            "": root,
            "node_modules/kept": reg_entry_extra("kept", "1.0.0", kept),
            "node_modules/looped": reg_entry_extra("looped", "1.0.0", looped),
            "node_modules/looped/node_modules/inside":
                reg_entry("inside", "1.0.0"),
            "node_modules/looped/node_modules/skipped":
                reg_entry_extra("skipped", "1.0.0", skipped),
            "node_modules/looped/node_modules/skipped/node_modules/looped":
                {"resolved": "node_modules/looped", "link": true},
        },
    });
    write_json(&dir.path().join("package.json"), &root);
    write_json(&dir.path().join("package-lock.json"), &lockfile);
    let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
    let installed = [
        "node_modules/kept",
        "node_modules/looped",
        "node_modules/looped/node_modules/inside",
    ];
    for (npm, listed) in [
        ("10.9.11", &installed[..1]),
        ("11.2.0", &installed[..1]),
        ("11.3.0", &installed[..]),
        ("11.6.1", &installed[..]),
    ] {
        let decision = eval_with_npm(dir.path(), npm, &["ci"]);
        let planned = planned_paths(&decision);
        assert!(
            planned.iter().eq(installed.iter()),
            "npm {npm}: {planned:?}"
        );
        let Eligibility::Eligible(plan) = decision else {
            unreachable!()
        };
        let raw = lockfile.to_string();
        let hidden = j(&format_hidden_lockfile(&raw, &plan, &manifests).unwrap());
        let found = hidden["packages"].as_object().unwrap().keys();
        assert!(found.eq(listed.iter()), "npm {npm}: {hidden}");
    }
}

#[test]
fn a_link_back_to_a_package_does_not_keep_it_installed() {
    let dir = TempDir::new().unwrap();
    let root = json!({
        "name": "root", "version": "1.0.0",
        "dependencies": {"kept": "1.0.0"}, "optionalDependencies": {"skipped": "1.0.0"},
    });
    let skipped = json!({
        "optional": true, "os": ["darwin"], "dependencies": {"looped": "1.0.0"},
    });
    let skipped = reg_entry_extra("skipped", "1.0.0", skipped);
    let looped = json!({
        "optional": true, "dependencies": {"inside": "1.0.0"},
        "optionalDependencies": {"skipped": "1.0.0"},
    });
    let optional = json!({"optional": true});
    let lockfile = json!({
        "lockfileVersion": 3, "name": "root", "version": "1.0.0", "requires": true,
        "packages": {
            "": root,
            "node_modules/kept": reg_entry("kept", "1.0.0"),
            "node_modules/looped": reg_entry_extra("looped", "1.0.0", looped),
            "node_modules/looped/node_modules/inside":
                reg_entry_extra("inside", "1.0.0", optional),
            "node_modules/looped/node_modules/skipped": skipped,
            "node_modules/looped/node_modules/skipped/node_modules/looped":
                {"resolved": "node_modules/looped", "link": true},
            "node_modules/skipped": skipped,
        },
    });
    write_json(&dir.path().join("package.json"), &root);
    write_json(&dir.path().join("package-lock.json"), &lockfile);
    for npm in ["10.9.11", "11.6.1", "11.6.2", "11.21.3", "12.2.3"] {
        let planned = planned_paths(&eval_with_npm(dir.path(), npm, &["ci"]));
        assert!(
            planned.iter().eq(["node_modules/kept"].iter()),
            "npm {npm}: {planned:?}"
        );
    }
}
