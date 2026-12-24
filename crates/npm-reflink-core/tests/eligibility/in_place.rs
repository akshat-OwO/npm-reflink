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
