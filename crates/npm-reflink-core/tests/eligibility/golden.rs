use super::*;

#[test]
fn golden_typescript_is_eligible_and_filters_platforms_deterministically() {
    let (raw, manifests) = load_fixture_lock_and_manifests("typescript");
    let lock = Lockfile::parse(&raw).unwrap();

    let (k, pkg) = lock
        .packages
        .as_ref()
        .unwrap()
        .get_key_value("node_modules/esbuild")
        .unwrap();
    assert!(matches!(k, Cow::Borrowed(_)));
    assert!(matches!(pkg.version, Some(Cow::Borrowed(_))));
    assert!(matches!(pkg.integrity, Some(Cow::Borrowed(_))));

    let cfg_darwin = NpmConfig::new(darwin()).with_node_version("v22.0.0");
    let Eligibility::Eligible(plan_darwin) =
        Eligibility::evaluate("ci", &[], &cfg_darwin, &lock, &manifests)
    else {
        panic!("expected TypeScript eligible on darwin/arm64");
    };
    assert_eq!(
        (
            plan_darwin.command,
            plan_darwin.lockfile_version,
            plan_darwin.nodes.len()
        ),
        (InstallCommand::Ci, 2, 337)
    );

    let darwin_paths: BTreeSet<&str> = plan_darwin.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(
        darwin_paths.contains("node_modules/fsevents")
            && darwin_paths.contains("node_modules/@esbuild/darwin-arm64")
    );
    assert!(
        !darwin_paths.contains("node_modules/@esbuild/linux-x64")
            && !darwin_paths.contains("node_modules/@esbuild/win32-x64")
    );
    let mutable: Vec<&str> = plan_darwin
        .nodes
        .iter()
        .filter(|n| n.mutable)
        .map(|n| n.path.as_str())
        .collect();
    assert_eq!(
        mutable,
        [
            "node_modules/dprint",
            "node_modules/esbuild",
            "node_modules/fsevents"
        ]
    );
    let esbuild = plan_darwin
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/esbuild")
        .unwrap();
    assert_eq!(
        esbuild.bins.get("esbuild").map(String::as_str),
        Some("bin/esbuild")
    );

    let again = Eligibility::evaluate("ci", &[], &cfg_darwin, &lock, &manifests);
    assert_eq!(
        serde_json::to_string(&Eligibility::Eligible(plan_darwin)).unwrap(),
        serde_json::to_string(&again).unwrap()
    );
    assert!(Eligibility::evaluate("install", &[], &cfg_darwin, &lock, &manifests).is_eligible());

    let cfg_linux = NpmConfig::new(linux_glibc()).with_node_version("v22.0.0");
    let linux_paths = planned_paths(&Eligibility::evaluate(
        "ci",
        &[],
        &cfg_linux,
        &lock,
        &manifests,
    ));
    assert!(
        !linux_paths.contains("node_modules/fsevents")
            && linux_paths.contains("node_modules/@esbuild/linux-x64")
    );
    assert!(!linux_paths.contains("node_modules/@esbuild/darwin-arm64"));
    assert!(Eligibility::evaluate("install", &[], &cfg_linux, &lock, &manifests).is_eligible());
}

fn gutenberg_checkout() -> (TempDir, serde_json::Map<String, Value>) {
    let src = fixtures_dir().join("gutenberg");
    let checkout = TempDir::new().unwrap();
    copy_dir_recursive(&src, checkout.path());
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(src.join("package-lock.json")).unwrap()).unwrap();
    let packages = lock["packages"].as_object().unwrap().clone();
    for (loc, entry) in &packages {
        if loc.is_empty() || loc.starts_with("node_modules/") || loc.contains("/node_modules/") {
            continue;
        }
        let mut manifest = entry.as_object().unwrap().clone();
        for k in ["hasInstallScript", "dev", "optional", "devOptional", "peer"] {
            manifest.remove(k);
        }
        write_json(
            &checkout.path().join(loc).join("package.json"),
            &Value::Object(manifest),
        );
    }
    (checkout, packages)
}

#[test]
fn golden_gutenberg_is_eligible_on_modern_linked_npm() {
    let (checkout, packages) = gutenberg_checkout();
    let store = checkout.path().join(".store");
    let memo = IntegrityMemo::new(&store);
    for entry in packages.values() {
        if let Some(sha1) = entry["integrity"]
            .as_str()
            .and_then(Sha1Digest::parse_sri_only)
        {
            memo.put(
                &MemoKey::Sha1(sha1),
                FoundIntegrity {
                    sha512: Integrity::from_sha512_bytes([7; 64]),
                    sha1: Some(sha1),
                },
            )
            .unwrap();
        }
    }
    let dirs = IntegrityDirs {
        store_dir: Some(store),
        ..IntegrityDirs::default()
    };

    for (ver, plat, argv) in [
        ("11.21.3", darwin(), &["ci"][..]),
        ("11.21.3", darwin(), &["install"]),
        ("11.21.3", darwin(), &["ci", "--omit=optional"]),
        ("12.2.3", linux_glibc(), &["ci"]),
        ("12.2.3", linux_glibc(), &["install"]),
    ] {
        let (_npm, rt) = modern_linked_npm_runtime(ver);
        let dec = evaluate_dir_with_integrity_dirs(
            checkout.path(),
            None,
            &owned_args(argv),
            plat,
            &empty_env(),
            None,
            Some(&rt),
            &dirs,
        )
        .decision;
        let Eligibility::Eligible(plan) = dec else {
            panic!("npm {ver} {argv:?}: {dec:?}")
        };
        let linked = plan.linked.as_deref().unwrap();
        assert!(!linked.store_containers.is_empty());
        assert!(linked.shared_source_paths["node_modules/.store/string-width@4.2.3-pOafJdpX49YZnEiEQKTeCw/node_modules/string-width"].contains("node_modules/string-width-cjs"));
        let paths: BTreeSet<&str> = plan.nodes.iter().map(|n| n.path.as_str()).collect();
        assert!(paths.contains("node_modules/@wordpress/scripts"));
        assert!(!paths.contains("packages/scripts/node_modules/@wordpress/env"));
        assert!(paths.contains("packages/wp-build/node_modules/@wordpress/theme"));
    }
}

#[test]
fn linked_optional_edges_to_workspaces_match_arborist() {
    let dir = TempDir::new().unwrap();
    let ws = [
        (
            "ws-a",
            j(r#"{"version":"1.0.0","optionalDependencies":{"ws-b":"*"}}"#),
        ),
        (
            "ws-b",
            j(r#"{"version":"2.0.0","bin":{"wsb":"bin/run.js"}}"#),
        ),
        (
            "ws-c",
            j(r#"{"version":"1.0.0","dependencies":{"ws-b":"*"}}"#),
        ),
        (
            "ws-d",
            j(
                r#"{"version":"1.0.0","peerDependencies":{"ws-b":"^2.0.0"},"peerDependenciesMeta":{"ws-b":{"optional":true}}}"#,
            ),
        ),
    ];
    let root = j(
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"],"dependencies":{"ext":"1.0.0"},"optionalDependencies":{"ws-b":"*"}}"#,
    );
    write_json(&dir.path().join("package.json"), &root);
    let mut packages = serde_json::Map::from_iter([
        (String::new(), root),
        (
            "node_modules/ext".to_owned(),
            reg_entry_extra(
                "ext",
                "1.0.0",
                j(r#"{"dependencies":{"ws-c":"^1.0.0"},"optionalDependencies":{"ws-b":"^2.0.0"}}"#),
            ),
        ),
    ]);
    for (name, entry) in ws {
        let mut manifest = entry.clone();
        manifest["name"] = json!(name);
        write_json(
            &dir.path().join(format!("packages/{name}/package.json")),
            &manifest,
        );
        packages.insert(
            format!("node_modules/{name}"),
            json!({"resolved": format!("packages/{name}"), "link": true}),
        );
        packages.insert(format!("packages/{name}"), entry);
    }
    write_json(
        &dir.path().join("package-lock.json"),
        &json!({"name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    fs::write(dir.path().join(".npmrc"), "install-strategy=linked\n").unwrap();

    let store = "node_modules/.store/ext@1.0.0-jE81bCUe7ign6nbGUNWrSw/node_modules";
    let layout = |omit_opt: bool| {
        let mut nodes = vec![
            (format!("{store}/ext"), None),
            (format!("{store}/ws-c"), Some("packages/ws-c".to_owned())),
            ("node_modules/ext".to_owned(), Some(format!("{store}/ext"))),
            (
                "packages/ws-c/node_modules/ws-b".to_owned(),
                Some("packages/ws-b".to_owned()),
            ),
        ];
        if !omit_opt {
            nodes.push((
                "node_modules/ws-b".to_owned(),
                Some("packages/ws-b".to_owned()),
            ));
        }
        nodes.sort();
        nodes
    };
    for ver in ["11.21.3", "12.2.3"] {
        let (_npm, rt) = modern_linked_npm_runtime(ver);
        for (argv, omit_opt) in [(&["ci"][..], false), (&["ci", "--omit=optional"], true)] {
            let Eligibility::Eligible(plan) =
                eval_dir_rt(dir.path(), argv, darwin(), &empty_env(), Some(&rt))
            else {
                panic!("npm {ver} {argv:?}")
            };
            let mut nodes: Vec<_> = plan
                .nodes
                .iter()
                .map(|n| match &n.kind {
                    PlannedNodeKind::Link { link_target } => {
                        (n.path.clone(), Some(link_target.clone()))
                    }
                    _ => (n.path.clone(), None),
                })
                .collect();
            nodes.sort();
            assert_eq!(nodes, layout(omit_opt), "npm {ver} {argv:?}");
            let decl: Vec<_> = plan
                .linked
                .as_deref()
                .unwrap()
                .workspaces
                .values()
                .map(|w| (w.name.as_str(), w.declared_at_root))
                .collect();
            assert_eq!(
                decl,
                [
                    ("ws-a", false),
                    ("ws-b", !omit_opt),
                    ("ws-c", false),
                    ("ws-d", false)
                ]
            );
        }
    }
}

#[test]
fn linked_store_entry_source_follows_arborist_traversal() {
    let source_of_leaf = |root: Value, extra_key: &str, extra_val: Value| {
        let dir = TempDir::new().unwrap();
        write_json(&dir.path().join("package.json"), &root);
        fs::write(dir.path().join(".npmrc"), "install-strategy=linked\n").unwrap();
        let packages = json!({
            "": root,
            "node_modules/leaf": reg_entry("leaf", "2.0.0"),
            "node_modules/x": reg_entry_extra("x", "1.0.0", j(r#"{"dependencies":{"leaf":"1.0.0"}}"#)),
            "node_modules/x/node_modules/leaf": reg_entry("leaf", "1.0.0"),
            "node_modules/y": reg_entry_extra("y", "1.0.0", j(r#"{"dependencies":{"leaf":"1.0.0"}}"#)),
            "node_modules/y/node_modules/leaf": reg_entry("leaf", "1.0.0"),
            extra_key: extra_val,
        });
        write_json(
            &dir.path().join("package-lock.json"),
            &json!({"lockfileVersion": 3, "requires": true, "packages": packages}),
        );
        let (_npm, rt) = modern_linked_npm_runtime("11.21.3");
        let Eligibility::Eligible(plan) =
            eval_dir_rt(dir.path(), &["ci"], darwin(), &empty_env(), Some(&rt))
        else {
            panic!("expected eligible")
        };
        plan.linked.unwrap().source_lockfile_paths["node_modules/.store/leaf@1.0.0-1JP792VP3kzaDVTxkyOKzw/node_modules/leaf"].clone()
    };

    assert_eq!(
        source_of_leaf(
            j(r#"{"name":"ra","version":"1.0.0","dependencies":{"host":"1.0.0","leaf":"2.0.0"}}"#),
            "node_modules/host",
            reg_entry_extra(
                "host",
                "1.0.0",
                j(r#"{"dependencies":{"x":"1.0.0","y":"1.0.0"},"peerDependencies":{"y":"1.0.0"}}"#)
            ),
        ),
        "node_modules/y/node_modules/leaf"
    );
    assert_eq!(
        source_of_leaf(
            j(
                r#"{"name":"rb","version":"1.0.0","dependencies":{"x":"1.0.0","y":"1.0.0","leaf":"2.0.0"},"optionalDependencies":{"plat":"1.0.0"}}"#
            ),
            "node_modules/plat",
            reg_entry_extra(
                "plat",
                "1.0.0",
                j(r#"{"optional":true,"os":["none"],"dependencies":{"x":"1.0.0"}}"#)
            ),
        ),
        "node_modules/x/node_modules/leaf"
    );
}

#[test]
fn golden_workspace_monorepo_is_eligible_with_links_bins_nested_and_platform_filter() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let Eligibility::Eligible(plan) = eval_ci(&dir) else {
        panic!("expected eligible")
    };
    let paths: Vec<&str> = plan.nodes.iter().map(|n| n.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "node_modules/@demo/pkg-a",
            "node_modules/@demo/pkg-b",
            "node_modules/left-pad",
            "node_modules/native-addon",
            "node_modules/shared-tool",
            "packages/pkg-b/node_modules/left-pad",
        ]
    );
    let pkg_a = plan
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/@demo/pkg-a")
        .unwrap();
    assert_eq!(
        pkg_a.kind,
        PlannedNodeKind::Link {
            link_target: "packages/pkg-a".to_owned()
        }
    );
    assert_eq!(
        pkg_a.bins.get("demo-a").map(String::as_str),
        Some("bin/cli.js")
    );
    assert!(!pkg_a.mutable);
    assert!(
        plan.nodes
            .iter()
            .find(|n| n.path == "node_modules/native-addon")
            .unwrap()
            .mutable
    );

    assert!(
        eval_dir_rt(
            &dir,
            &["install"],
            darwin(),
            &empty_env(),
            Some(&no_npm_runtime())
        )
        .is_eligible()
    );
    assert!(
        eval_dir_rt(
            &dir,
            &["install"],
            linux_glibc(),
            &empty_env(),
            Some(&no_npm_runtime())
        )
        .is_eligible()
    );
    let win = Platform::new("win32", "x64", None::<String>);
    assert!(
        planned_paths(&eval_dir_rt(
            &dir,
            &["ci"],
            win,
            &empty_env(),
            Some(&no_npm_runtime())
        ))
        .contains("node_modules/win-only-opt")
    );
}

#[test]
fn golden_out_of_sync_and_v1_lockfile_are_ineligible() {
    assert!(matches!(
        eval_ci(&fixtures_dir().join("out-of-sync")),
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
    ));
    assert_eq!(
        eval_ci(&fixtures_dir().join("v1-lockfile")),
        Eligibility::Ineligible(IneligibleReason::UnsupportedLockfileVersion { version: Some(1) })
    );
}

fn multi_blocker_reasons() -> Vec<IneligibleReason> {
    let git = "git+https://github.com/example/my-git-pkg.git#semver:^2.0.0";
    let mut expected = vec![
        IneligibleReason::UnsupportedConfigOption {
            key: "bin-links".to_owned(),
            value: "false".to_owned(),
            detail: "`bin-links=false` disables executable linking".to_owned(),
            path: None,
        },
        IneligibleReason::OverrideConflict {
            name: "left-pad".to_owned(),
            spec: "^1.3.0".to_owned(),
            override_spec: "1.1.0".to_owned(),
        },
        IneligibleReason::NonRegistryResolved {
            path: "node_modules/my-git-pkg".to_owned(),
            resolved: Some("git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567".to_owned()),
            detail: format!("incoming dependency spec `{git}` is a Git semver range the locked version may not satisfy"),
        },
    ];
    for c in 'a'..='g' {
        expected.push(IneligibleReason::MissingIntegrity {
            path: format!("node_modules/no-meta-{c}"),
            detail: "no integrity memo, and npm's cache directory is unknown".to_owned(),
        });
    }
    expected
}

#[test]
fn all_reasons_reports_every_independent_blocker_in_order() {
    let dir = fixtures_dir().join("multi-blocker");
    let expected = multi_blocker_reasons();
    assert_eq!(eval_ci(&dir), Eligibility::Ineligible(expected[0].clone()));
    assert_eq!(eval_all(&dir, &["ci"], Some(&no_npm_runtime())), expected);

    let ts = fixtures_dir().join("typescript");
    let (reasons, evaluated) = evaluate_dir_all_reasons(
        &ts,
        None,
        &owned_args(&["ci"]),
        darwin(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(reasons.is_empty() && evaluated.decision == eval_ci(&ts));

    assert_eq!(
        eval_all(&ts, &["run", "--audit", "extra"], Some(&no_npm_runtime())),
        vec![
            IneligibleReason::UnsupportedCommand {
                command: "run".to_owned()
            },
            IneligibleReason::UnsupportedFlag {
                flag: "--audit".to_owned()
            },
            IneligibleReason::PositionalArguments {
                args: vec!["extra".to_owned()]
            },
        ]
    );
    assert_eq!(
        eval_all(&dir, &["ci"], None),
        vec![IneligibleReason::UnknownNpmRuntime]
    );

    let opt_in = &[("NPM_REFLINK_UNTESTED_NPM", "1")][..];
    let too_old = IneligibleReason::NpmTooOld {
        version: "10.7.0".to_owned(),
    };
    for (version, vars, expected) in [
        (
            "99.0.0",
            &[][..],
            vec![IneligibleReason::UntestedNpmMajor { major: 99 }],
        ),
        ("99.0.0", opt_in, vec![]),
        ("10.7.0", &[][..], vec![too_old]),
        ("10.7.0", opt_in, vec![]),
        ("10.8.0", &[][..], vec![]),
    ] {
        let (_install, runtime) = npm_runtime_with_version(version);
        let (reasons, _) = evaluate_dir_all_reasons(
            &ts,
            None,
            &owned_args(&["ci"]),
            darwin(),
            &env_map(vars),
            None,
            Some(&runtime),
        );
        assert_eq!(reasons, expected, "npm {version}, {vars:?}");
    }
}

#[test]
fn group_reasons_counts_lockfile_paths_and_keeps_report_order() {
    let groups: Vec<String> = group_reasons(&multi_blocker_reasons())
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        groups,
        [
            "unsupported config `bin-links=false`: `bin-links=false` disables executable linking",
            "override `1.1.0` for `left-pad@^1.3.0` conflicts with a direct dependency (npm `EOVERRIDE`)",
            "non-registry resolved: incoming dependency spec `git+https://github.com/example/my-git-pkg.git#semver:^2.0.0` is a Git semver range the locked version may not satisfy: 1 lockfile entry: node_modules/my-git-pkg",
            "missing integrity: no integrity memo, and npm's cache directory is unknown: 7 lockfile entries: node_modules/no-meta-a, node_modules/no-meta-b, node_modules/no-meta-c, node_modules/no-meta-d, node_modules/no-meta-e, and 2 more",
        ]
    );
}
