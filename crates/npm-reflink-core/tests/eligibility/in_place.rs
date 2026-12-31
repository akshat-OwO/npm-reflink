use super::*;

#[test]
fn resolvable_install_and_resolved_lockfile() {
    for env in [empty_env(), env_map(&[("npm_config_audit", "true")])] {
        let eval = |dir: &Path, argv: &[&str], resolved: Option<&str>| {
            evaluate_dir_with_integrity_dirs(
                dir,
                None,
                &owned_args(argv),
                darwin(),
                &env,
                None,
                Some(&no_npm_runtime()),
                &IntegrityDirs {
                    resolved_lockfile: resolved.map(Arc::from),
                    ..IntegrityDirs::default()
                },
            )
        };
        let oos = fixtures_dir().join("out-of-sync");
        let ev = eval(&oos, &["install"], None);
        assert!(
            matches!(
                ev.decision,
                Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
            ) && ev.resolvable
        );
        assert!(
            !eval(&oos, &["ci"], None).resolvable
                && !eval(&oos, &["install", "--force"], None).resolvable
                && !eval(&oos, &["install", "lodash@4"], None).resolvable
        );

        let tmp = typescript_copy();
        let lp = tmp.path().join("package-lock.json");
        let lock_raw = fs::read_to_string(&lp).unwrap();
        fs::remove_file(&lp).unwrap();
        let missing = eval(tmp.path(), &["install"], None);
        assert!(
            matches!(
                missing.decision,
                Eligibility::Ineligible(IneligibleReason::MissingLockfile { .. })
            ) && missing.resolvable
        );
        let resolved = eval(tmp.path(), &["install"], Some(&lock_raw));
        assert!(resolved.decision.is_eligible() && !resolved.resolvable && !lp.exists());

        let stale = fs::read_to_string(oos.join("package-lock.json")).unwrap();
        let again = eval(&oos, &["install"], Some(&stale));
        assert!(!again.decision.is_eligible() && !again.resolvable);
    }
}

#[test]
fn deprecated_layout_settings_wait_for_npm_to_print_their_warning() {
    let tmp = typescript_copy();
    let lp = tmp.path().join("package-lock.json");
    let lock_raw = fs::read_to_string(&lp).unwrap();
    for (command, key, value, installs_after_npm) in [
        ("install", "global-style", "false", true),
        ("install", "global-style", "true", true),
        ("install", "legacy-bundling", "false", true),
        ("install", "legacy-bundling", "true", false),
        ("ci", "global-style", "false", true),
        ("ci", "legacy-bundling", "true", false),
    ] {
        let case = format!("{command} {key}={value}");
        let out_of_sync = fixtures_dir().join("out-of-sync");
        let env = env_map(&[(&format!("npm_config_{}", key.replace('-', "_")), value)]);
        let eval = |dir: &Path, resolved: Option<&str>| {
            evaluate_dir_with_integrity_dirs(
                dir,
                None,
                &owned_args(&[command]),
                darwin(),
                &env,
                None,
                Some(&no_npm_runtime()),
                &IntegrityDirs {
                    resolved_lockfile: resolved.map(Arc::from),
                    ..IntegrityDirs::default()
                },
            )
        };
        let locked = eval(tmp.path(), None);
        assert_unsupported_config(&locked.decision, key);
        assert_eq!(locked.resolvable, installs_after_npm, "{case}: locked");
        let resolved = eval(tmp.path(), Some(&lock_raw)).decision;
        assert_eq!(
            resolved.is_eligible(),
            installs_after_npm,
            "{case}: {resolved:?}"
        );
        if command == "install" {
            let stale = eval(&out_of_sync, None);
            assert_eq!(stale.resolvable, installs_after_npm, "{case}: stale");
            fs::remove_file(&lp).unwrap();
            assert_eq!(
                eval(tmp.path(), None).resolvable,
                installs_after_npm,
                "{case}: no lockfile"
            );
            fs::write(&lp, &lock_raw).unwrap();
        }
    }

    let both = "global-style=false\nlegacy-bundling=false\n";
    fs::write(tmp.path().join(".npmrc"), both).unwrap();
    let reasons = eval_all(tmp.path(), &["ci"], Some(&no_npm_runtime()));
    let keys: Vec<&str> = reasons
        .iter()
        .map(|reason| match reason {
            IneligibleReason::UnsupportedConfigOption { key, value, .. } if value == "false" => {
                key.as_str()
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(keys, ["global-style", "legacy-bundling"]);

    for both in [
        "global-style=true\nlegacy-bundling=true\n",
        "legacy-bundling=true\nglobal-style=true\n",
    ] {
        fs::write(tmp.path().join(".npmrc"), both).unwrap();
        let resolved = evaluate_dir_with_integrity_dirs(
            tmp.path(),
            None,
            &owned_args(&["install"]),
            darwin(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs {
                resolved_lockfile: Some(Arc::from(lock_raw.as_str())),
                ..IntegrityDirs::default()
            },
        );
        assert_eq!(
            resolved.decision,
            Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
                strategy: "nested".to_owned()
            }),
            "{both}"
        );
    }
}

#[test]
fn in_place_blockers_keep_an_existing_tree_with_npm() {
    let eval = |dir: &Path| {
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &owned_args(&["install"]),
            darwin(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs::default(),
        )
    };
    const ORPHAN: &str = "node_modules/lost/node_modules/orphan";
    for (path, entry) in [
        (
            "node_modules/tool",
            reg_entry_extra("tool", "1.0.0", j(r#"{"bin":{"tool":"./cli.js"}}"#)),
        ),
        (ORPHAN, extraneous_entry("orphan", "1.0.0")),
    ] {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("out-of-sync"), tmp.path());
        let lp = tmp.path().join("package-lock.json");
        let mut lock: Value = serde_json::from_str(&fs::read_to_string(&lp).unwrap()).unwrap();
        lock["packages"][path] = entry.clone();
        write_json(&lp, &lock);
        assert!(eval(tmp.path()).resolvable);
        fs::create_dir(tmp.path().join("node_modules")).unwrap();
        assert!(eval(tmp.path()).resolvable);

        let hidden = tmp.path().join("node_modules/.package-lock.json");
        write_json(
            &hidden,
            &json!({"name": "x", "lockfileVersion": 3, "requires": true, "packages": {path: entry}}),
        );
        let listing = eval(tmp.path());
        assert_eq!(listing.resolvable, path != ORPHAN);
        write_json(
            &hidden,
            &j(r#"{"name":"x","lockfileVersion":3,"requires":true,"packages":{}}"#),
        );
        assert!(eval(tmp.path()).resolvable);
    }
}

#[test]
fn extraneous_packages_of_a_resolved_tree_are_installed_with_the_flags_npm_gave_them() {
    const SPARE: &str = "node_modules/spare";
    const ELSEWHERE: &str = "node_modules/spare-elsewhere";
    let tmp = TempDir::new().unwrap();
    let root = json!({"name": "root", "version": "1.0.0", "dependencies": {"needs": "1.0.0"}});
    write_json(&tmp.path().join("package.json"), &root);
    let needs = json!({"peerDependencies": {"spare": "1.0.0"}, "peerDependenciesMeta": {"spare": {"optional": true}}});
    let spare = json!({"extraneous": true, "optionalDependencies": {"spare-elsewhere": "1.0.0"}});
    let elsewhere = json!({"extraneous": true, "os": ["darwin"]});
    let lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "node_modules/needs": reg_entry_extra("needs", "1.0.0", needs),
            SPARE: reg_entry_extra("spare", "1.0.0", spare),
            ELSEWHERE: reg_entry_extra("spare-elsewhere", "1.0.0", elsewhere),
        },
    });
    let flags = |peer: bool| json!({"dev": false, "optional": true, "devOptional": false, "peer": peer, "extraneous": true});
    let extraneous: ExtraneousFlags =
        serde_json::from_value(json!({ SPARE: flags(true), ELSEWHERE: flags(false) })).unwrap();
    let dirs = IntegrityDirs {
        resolved_lockfile: Some(
            format!("{}\n", serde_json::to_string_pretty(&lock).unwrap()).into(),
        ),
        resolved_extraneous: Some(Arc::new(extraneous)),
        ..IntegrityDirs::default()
    };
    for npm in ["10.9.11", "11.21.3", "12.2.3"] {
        let (_npm, runtime) = npm_runtime_with_version(npm);
        for (omit, installs_spare) in [
            (None, true),
            (Some("--omit=dev"), true),
            (Some("--omit=peer"), false),
            (Some("--omit=optional"), false),
        ] {
            let case = format!("npm {npm} {omit:?}");
            let argv: Vec<&str> = std::iter::once("install").chain(omit).collect();
            let decision = evaluate_dir_with_integrity_dirs(
                tmp.path(),
                None,
                &owned_args(&argv),
                linux_glibc(),
                &empty_env(),
                None,
                Some(&runtime),
                &dirs,
            )
            .decision;
            let paths = planned_paths(&decision);
            assert_eq!(paths.contains(SPARE), installs_spare, "{case}: {paths:?}");
            assert!(!paths.contains(ELSEWHERE), "{case}: {paths:?}");
            assert!(
                matches!(&decision, Eligibility::Eligible(plan) if plan.lockfile_save.is_none() && plan.noop_lockfile_save.is_none()),
                "{case}: npm has the lockfile to save"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn in_place_reconcile_counts_new_listed_skips_and_keeps_existing_ideally_inert() {
    const KEPT: &str = "node_modules/kept";
    const ADDED: &str = "node_modules/added";
    const OLD_SKIP: &str = "node_modules/old-skip";
    const NEW_SKIP: &str = "node_modules/new-skip";
    let tmp = TempDir::new().unwrap();
    let root = json!({
        "name": "root",
        "version": "1.0.0",
        "dependencies": { "kept": "1.0.0", "added": "1.0.0" },
        "optionalDependencies": { "old-skip": "1.0.0", "new-skip": "1.0.0" },
    });
    write_json(&tmp.path().join("package.json"), &root);
    let kept = reg_entry("kept", "1.0.0");
    let added = reg_entry("added", "1.0.0");
    let old_skip = reg_entry_extra(
        "old-skip",
        "1.0.0",
        json!({ "optional": true, "os": ["darwin"] }),
    );
    let new_skip = reg_entry_extra(
        "new-skip",
        "1.0.0",
        json!({ "optional": true, "os": ["darwin"] }),
    );
    let lock = json!({
        "name": "root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": root,
            KEPT: kept,
            ADDED: added,
            OLD_SKIP: old_skip,
            NEW_SKIP: new_skip,
        },
    });
    fs::create_dir_all(tmp.path().join(KEPT)).unwrap();
    write_json(
        &tmp.path().join(KEPT).join("package.json"),
        &json!({ "name": "kept", "version": "1.0.0" }),
    );
    let mut old_skip_hidden = old_skip.clone();
    old_skip_hidden["ideallyInert"] = json!(true);
    let hidden = json!({
        "name": "root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            KEPT: kept,
            OLD_SKIP: old_skip_hidden,
        },
    });
    write_json(&tmp.path().join("node_modules/.package-lock.json"), &hidden);

    let (_npm, runtime) = npm_runtime_with_version("11.6.1");
    let dirs = IntegrityDirs {
        resolved_lockfile: Some(
            format!("{}\n", serde_json::to_string_pretty(&lock).unwrap()).into(),
        ),
        ..IntegrityDirs::default()
    };
    let decision = evaluate_dir_with_integrity_dirs(
        tmp.path(),
        None,
        &owned_args(&["install"]),
        linux_glibc(),
        &empty_env(),
        None,
        Some(&runtime),
        &dirs,
    )
    .decision;
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible plan, got {decision:?}");
    };
    let delta = npm_reflink_core::reconcile::plan_reconcile(tmp.path(), &plan).unwrap();
    assert_eq!(delta.added, BTreeSet::from([ADDED.to_owned()]));
    assert_eq!(
        delta.added_listed_skips,
        BTreeSet::from([NEW_SKIP.to_owned()])
    );
    assert!(delta.changed_listed_skips.is_empty(), "{delta:?}");
    assert!(delta.skip_bin_dirs.is_empty(), "{delta:?}");
    assert!(delta.removed.is_empty(), "{delta:?}");
    assert!(delta.changed.is_empty(), "{delta:?}");

    let old_skip_with_bin = reg_entry_extra(
        "old-skip",
        "1.0.0",
        json!({ "optional": true, "os": ["darwin"], "bin": { "skip-tool": "cli.js" } }),
    );
    let mut lock_with_bin = lock.clone();
    lock_with_bin["packages"][OLD_SKIP] = old_skip_with_bin.clone();
    let mut hidden_with_bin = hidden.clone();
    let mut old_skip_hidden_bin = old_skip_with_bin;
    old_skip_hidden_bin["ideallyInert"] = json!(true);
    hidden_with_bin["packages"][OLD_SKIP] = old_skip_hidden_bin;
    write_json(
        &tmp.path().join("node_modules/.package-lock.json"),
        &hidden_with_bin,
    );
    let dirs_with_bin = IntegrityDirs {
        resolved_lockfile: Some(
            format!(
                "{}\n",
                serde_json::to_string_pretty(&lock_with_bin).unwrap()
            )
            .into(),
        ),
        ..IntegrityDirs::default()
    };
    let Eligibility::Eligible(plan_with_bin) = evaluate_dir_with_integrity_dirs(
        tmp.path(),
        None,
        &owned_args(&["install"]),
        linux_glibc(),
        &empty_env(),
        None,
        Some(&runtime),
        &dirs_with_bin,
    )
    .decision
    else {
        panic!("expected eligible plan");
    };
    let missing_bin =
        npm_reflink_core::reconcile::plan_reconcile(tmp.path(), &plan_with_bin).unwrap();
    assert_eq!(missing_bin.added, BTreeSet::from([ADDED.to_owned()]));
    assert_eq!(
        missing_bin.added_listed_skips,
        BTreeSet::from([NEW_SKIP.to_owned()])
    );
    assert_eq!(
        missing_bin.changed_listed_skips,
        BTreeSet::from([OLD_SKIP.to_owned()])
    );
    assert_eq!(
        missing_bin.skip_bin_dirs,
        BTreeSet::from(["node_modules/.bin".to_owned()])
    );
    assert!(missing_bin.changed.is_empty(), "{missing_bin:?}");
    assert!(missing_bin.removed.is_empty(), "{missing_bin:?}");

    fs::create_dir_all(tmp.path().join("node_modules/.bin")).unwrap();
    fs::write(tmp.path().join("node_modules/.bin/skip-tool"), "").unwrap();
    write_json(
        &tmp.path().join("node_modules/.package-lock.json"),
        &hidden_with_bin,
    );
    let present_bin =
        npm_reflink_core::reconcile::plan_reconcile(tmp.path(), &plan_with_bin).unwrap();
    assert!(
        present_bin.changed_listed_skips.is_empty(),
        "{present_bin:?}"
    );
    assert!(present_bin.skip_bin_dirs.is_empty(), "{present_bin:?}");
}

#[test]
fn funding_with_listed_skips_tracks_funded_inert_entries_for_npm_11_6() {
    let tmp = TempDir::new().unwrap();
    let root = json!({
        "name": "root",
        "version": "1.0.0",
        "dependencies": { "kept": "1.0.0" },
        "optionalDependencies": { "skipped": "1.0.0" },
    });
    let lock = json!({
        "name": "root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": root,
            "node_modules/kept": reg_entry_extra(
                "kept",
                "1.0.0",
                json!({ "funding": { "url": "https://example.com/a" } }),
            ),
            "node_modules/skipped": reg_entry_extra(
                "skipped",
                "1.0.0",
                json!({
                    "optional": true,
                    "os": ["darwin"],
                    "funding": { "url": "https://example.com/b" },
                }),
            ),
        },
    });
    write_json(&tmp.path().join("package.json"), &root);
    write_json(&tmp.path().join("package-lock.json"), &lock);

    for (npm, argv, expected_base, expected_listed) in [
        ("11.6.1", &["install"][..], 1, Some(2)),
        ("11.6.1", &["install", "--omit=optional"][..], 1, None),
        ("11.6.2", &["install"][..], 1, None),
        ("10.9.11", &["install"][..], 1, None),
    ] {
        let (_npm, runtime) = npm_runtime_with_version(npm);
        let decision = evaluate_dir_with_integrity_dirs(
            tmp.path(),
            None,
            &owned_args(argv),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&runtime),
            &IntegrityDirs::default(),
        )
        .decision;
        let Eligibility::Eligible(plan) = decision else {
            panic!("npm {npm} {argv:?}: {decision:?}");
        };
        assert_eq!(plan.funding.count, expected_base, "npm {npm} {argv:?}");
        assert_eq!(
            plan.funding_with_listed_skips.as_ref().map(|f| f.count),
            expected_listed,
            "npm {npm} {argv:?}"
        );
    }
}

#[test]
fn overrides_only_npm_can_check_are_left_to_it() {
    let tmp = typescript_copy();
    let pkg = tmp.path().join("package.json");
    let lock = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let eval = |argv: &[&str], resolved: Option<&str>| {
        evaluate_dir_with_integrity_dirs(
            tmp.path(),
            None,
            &owned_args(argv),
            darwin(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs {
                resolved_lockfile: resolved.map(Arc::from),
                ..IntegrityDirs::default()
            },
        )
    };
    for overrides in [r#"{"has-flag":"latest"}"#, r#"{"has-flag":"3.0.0"}"#] {
        set_manifest_field(&pkg, "overrides", j(overrides));
        for command in ["ci", "install"] {
            let before = eval(&[command], None);
            assert!(
                !before.decision.is_eligible() && before.resolvable,
                "{overrides} {command}"
            );
            let resolved = eval(&[command], Some(&lock));
            assert!(resolved.decision.is_eligible(), "{overrides} {command}");
        }
    }

    set_manifest_field(&pkg, "overrides", j(r#"{"typescript":"5.0.0"}"#));
    for resolved in [None, Some(lock.as_str())] {
        let conflict = eval(&["ci"], resolved);
        assert!(
            matches!(
                conflict.decision,
                Eligibility::Ineligible(IneligibleReason::OverrideConflict { .. })
            ) && !conflict.resolvable
        );
    }
}
