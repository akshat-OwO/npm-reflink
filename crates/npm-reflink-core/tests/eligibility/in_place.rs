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
