use super::*;

#[test]
fn legacy_peer_deps_accepted_from_cli_rc_env_and_pre_command_flags() {
    let (raw_lock, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw_lock).unwrap();
    let cfg = NpmConfig::new(darwin());

    for argv in [
        &["--legacy-peer-deps"][..],
        &["--legacy-peer-deps=true"],
        &["--legacy-peer-deps=false"],
        &["--no-legacy-peer-deps"],
    ] {
        assert!(Eligibility::evaluate("ci", argv, &cfg, &lock, &manifests).is_eligible());
    }
    for bad in ["--legacy-peer-deps=maybe", "--legacy-peer-deps="] {
        assert!(matches!(
            Eligibility::evaluate("ci", &[bad], &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
        ));
    }
    assert!(
        Eligibility::evaluate(
            "ci",
            &[],
            &cfg_rc("legacy-peer-deps = true"),
            &lock,
            &manifests
        )
        .is_eligible()
    );
    assert!(
        Eligibility::evaluate(
            "install",
            &[],
            &cfg_rc("legacy-peer-deps = true"),
            &lock,
            &manifests
        )
        .is_eligible()
    );
    assert!(
        Eligibility::evaluate(
            "ci",
            &[],
            &cfg_env(&[
                ("npm_config_legacy_peer_deps", "true"),
                ("NPM_CONFIG_LEGACY_PEER_DEPS", "true")
            ]),
            &lock,
            &manifests
        )
        .is_eligible()
    );

    for vars in [
        &[
            ("npm_config_legacy_peer_deps", "true"),
            ("NPM_CONFIG_LEGACY_PEER_DEPS", "false"),
        ][..],
        &[
            ("npm_config_legacy_peer_deps", "true"),
            ("NPM_CONFIG_LEGACY_PEER_DEPS", "${PEER_MODE}"),
            ("PEER_MODE", ""),
        ],
    ] {
        assert_invalid_config(
            &Eligibility::evaluate("ci", &[], &cfg_env(vars), &lock, &manifests),
            "legacy-peer-deps",
        );
    }
    let dir = fixtures_dir().join("workspace-monorepo");
    assert!(
        eval_dir_rt(
            &dir,
            &["--legacy-peer-deps", "ci", "--no-audit"],
            darwin(),
            &empty_env(),
            Some(&no_npm_runtime())
        )
        .is_eligible()
    );
    assert!(matches!(
        eval_dir_rt(
            &dir,
            &["--legacy-peer-deps=", "ci"],
            darwin(),
            &empty_env(),
            Some(&no_npm_runtime())
        ),
        Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
    ));
}

#[test]
fn legacy_peer_deps_validates_flags_pruning_overrides_and_optional_set() {
    let rc_cfg = cfg_rc("legacy-peer-deps = true");
    let default_cfg = NpmConfig::new(darwin());

    assert!(eval_lock("ci", &[], &rc_cfg, &j(r#"{"name":"c1","version":"1.0.0","dependencies":{"peer-host":"1.0.0","peer-lib":"1.0.0"}}"#), json!({
        "node_modules/peer-host": reg_entry_extra("peer-host", "1.0.0", j(r#"{"peerDependencies":{"peer-lib":"^2.0.0","uninstalled":"^1.0.0"}}"#)),
        "node_modules/peer-lib": reg_entry("peer-lib", "1.0.0"),
    })).is_eligible());

    assert!(eval_lock("ci", &[], &rc_cfg, &j(r#"{"name":"c2","version":"1.0.0","dependencies":{"peer-host":"1.0.0"},"peerDependencies":{"peer-lib":"^1.0.0"}}"#), json!({
        "node_modules/peer-host": reg_entry("peer-host", "1.0.0"),
    })).is_eligible());

    assert!(matches!(
        eval_lock("ci", &[], &rc_cfg, &j(r#"{"name":"c3","version":"1.0.0","dependencies":{"peer-host":"1.0.0"}}"#), json!({
            "node_modules/peer-host": reg_entry_extra("peer-host", "1.0.0", j(r#"{"peerDependencies":{"peer-lib":"^1.0.0"}}"#)),
            "node_modules/peer-lib": reg_entry_extra("peer-lib", "1.0.0", j(r#"{"peer":true}"#)),
        })),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, ref detail, .. }) if key == "legacy-peer-deps" && detail.contains("prunes")
    ));
    assert!(matches!(
        eval_lock("ci", &[], &rc_cfg, &j(r#"{"name":"c4","version":"1.0.0","dependencies":{"prod-a":"1.0.0"},"devDependencies":{"dev-b":"1.0.0"}}"#), json!({
            "node_modules/prod-a": reg_entry_extra("prod-a", "1.0.0", j(r#"{"peerDependencies":{"shared":"^1.0.0"}}"#)),
            "node_modules/dev-b": reg_entry_extra("dev-b", "1.0.0", j(r#"{"dev":true,"dependencies":{"shared":"^1.0.0"}}"#)),
            "node_modules/shared": reg_entry("shared", "1.0.0"),
        })),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, ref detail, .. }) if key == "legacy-peer-deps" && detail.contains("dependency flags")
    ));

    assert!(eval_lock("ci", &[], &rc_cfg, &j(r#"{"name":"c5","version":"1.0.0","devDependencies":{"dev-b":"1.0.0"},"optionalDependencies":{"opt-c":"1.0.0"}}"#), json!({
        "node_modules/dev-b": reg_entry_extra("dev-b", "1.0.0", j(r#"{"dev":true,"dependencies":{"shared":"^1.0.0"}}"#)),
        "node_modules/opt-c": reg_entry_extra("opt-c", "1.0.0", j(r#"{"optional":true,"dependencies":{"shared":"^1.0.0"}}"#)),
        "node_modules/shared": reg_entry_extra("shared", "1.0.0", j(r#"{"devOptional":true}"#)),
    })).is_eligible());

    let ov_root = j(
        r#"{"name":"c6","version":"1.0.0","dependencies":{"peer-host":"1.0.0","peer-lib":"1.0.0"},"overrides":{"peer-host":{"peer-lib":"2.0.0"}}}"#,
    );
    let ov_pkgs = json!({
        "node_modules/peer-host": reg_entry_extra("peer-host", "1.0.0", j(r#"{"peerDependencies":{"peer-lib":"^1.0.0"}}"#)),
        "node_modules/peer-lib": reg_entry("peer-lib", "1.0.0"),
    });
    assert!(eval_lock("ci", &[], &rc_cfg, &ov_root, ov_pkgs.clone()).is_eligible());
    assert!(!eval_lock("ci", &[], &default_cfg, &ov_root, ov_pkgs).is_eligible());
}

#[test]
fn plan_prefetch_lists_nodes_the_hook_can_fetch_as_npm() {
    let root = j(
        r#"{"name":"app","version":"1.0.0","dependencies":{"foo":"1.0.0","alias":"npm:bar@1.0.0"}}"#,
    );
    let pkgs = |foo_url: &str, bar_url: &str| {
        json!({
            "node_modules/foo": {"version": "1.0.0", "resolved": foo_url, "integrity": ZERO_SRI},
            "node_modules/alias": {"name": "bar", "version": "1.0.0", "resolved": bar_url, "integrity": ZERO_SRI},
        })
    };
    let pub_pkgs = pkgs(
        "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz",
        "https://registry.npmjs.org/bar/-/bar-1.0.0.tgz",
    );
    let pf_for = |r: &Value, p: Value, rc: Option<&str>, major: u32| {
        let cfg = NpmConfig::from_sources(None, None, rc, &empty_env(), darwin())
            .with_npm_major(Some(major));
        let Eligibility::Eligible(plan) = eval_lock("ci", &[], &cfg, r, p) else {
            panic!("npm {major}")
        };
        plan.prefetch
    };
    let spec = |allow_remote_all| PrefetchSpec {
        rewritten: None,
        allow_remote_all,
        is_root: false,
        is_remote_tarball: false,
    };
    for (major, ar) in [(10, false), (11, true), (12, true)] {
        let pf = pf_for(&root, pub_pkgs.clone(), None, major);
        assert_eq!(
            (pf.get("node_modules/foo"), pf.get("node_modules/alias")),
            (Some(&spec(ar)), Some(&spec(ar)))
        );
    }

    let scoped_root = j(
        r#"{"name":"app","version":"1.0.0","dependencies":{"foo":"1.0.0","@corp/alias":"npm:bar@1.0.0"}}"#,
    );
    let scoped_pkgs = json!({
        "node_modules/foo": {"version": "1.0.0", "resolved": "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz", "integrity": ZERO_SRI},
        "node_modules/@corp/alias": {"name": "bar", "version": "1.0.0", "resolved": "https://registry.npmjs.org/bar/-/bar-1.0.0.tgz", "integrity": ZERO_SRI},
    });
    let pf = pf_for(
        &scoped_root,
        scoped_pkgs,
        Some("@corp:registry=https://npm.corp.example/\nallow-remote=all"),
        12,
    );
    assert_eq!(
        (
            pf.get("node_modules/foo"),
            pf.get("node_modules/@corp/alias")
        ),
        (Some(&spec(true)), None)
    );

    let pf = pf_for(
        &root,
        pub_pkgs,
        Some("registry=https://mirror.example/npm/\nreplace-registry-host=always"),
        11,
    );
    let moved = |url: &str| PrefetchSpec {
        rewritten: Some(url.to_owned()),
        ..spec(true)
    };
    assert_eq!(
        (pf.get("node_modules/foo"), pf.get("node_modules/alias")),
        (
            Some(&moved("https://mirror.example/npm/foo/-/foo-1.0.0.tgz")),
            Some(&moved("https://mirror.example/npm/bar/-/bar-1.0.0.tgz"))
        )
    );
    let mirror = pkgs(
        "https://mirror.example/npm/foo/-/foo-1.0.0.tgz",
        "https://mirror.example/npm/bar/-/bar-1.0.0.tgz",
    );
    assert_eq!(
        pf_for(
            &root,
            mirror,
            Some("registry=https://mirror.example/npm/"),
            11
        )
        .len(),
        2
    );
}

#[test]
fn bundled_dependencies_are_eligible_and_never_emit_false_missing_integrity() {
    let git_url =
        "git+https://example.test/org/bundler-git.git#0123456789abcdef0123456789abcdef01234567";
    let root = json!({
        "name": "app", "version": "1.0.0",
        "dependencies": {"bundler-reg": "1.0.0", "bundler-git": git_url, "normal-dep": "2.0.0"},
        "overrides": {"inner-a": "9.9.9"}
    });
    let pkgs = json!({
        "node_modules/bundler-reg": reg_entry_extra("bundler-reg", "1.0.0", j(r#"{"bundleDependencies":["inner-a","@demo/inner-b"],"dependencies":{"inner-a":"1.0.0","@demo/inner-b":"1.0.0","normal-dep":"1.0.0"}}"#)),
        "node_modules/bundler-reg/node_modules/inner-a": j(r#"{"version":"1.0.0","inBundle":true,"hasInstallScript":true,"bin":{"inner-a":"cli.js"},"dependencies":{"deep-leaf":"1.0.0"}}"#),
        "node_modules/bundler-reg/node_modules/inner-a/node_modules/deep-leaf": j(r#"{"version":"1.0.0","inBundle":true}"#),
        "node_modules/bundler-reg/node_modules/@demo/inner-b": {"version": "1.0.0", "resolved": "https://registry.npmjs.org/@demo/inner-b/-/inner-b-1.0.0.tgz", "integrity": SRI_C, "inBundle": true},
        "node_modules/bundler-reg/node_modules/normal-dep": reg_entry("normal-dep", "1.0.0"),
        "node_modules/bundler-git": {"version": "1.0.0", "resolved": git_url, "bundleDependencies": ["git-inner"], "dependencies": {"git-inner": "1.0.0"}},
        "node_modules/bundler-git/node_modules/git-inner": j(r#"{"version":"1.0.0","inBundle":true}"#),
        "node_modules/normal-dep": reg_entry("normal-dep", "2.0.0"),
    });
    let cfg = NpmConfig::new(darwin()).with_npm_major(Some(11));
    let Eligibility::Eligible(plan) = eval_lock("ci", &[], &cfg, &root, pkgs.clone()) else {
        panic!("expected eligible")
    };
    assert!(plan.rebuild_bundle);
    let by_path: BTreeMap<&str, _> = plan.nodes.iter().map(|n| (n.path.as_str(), n)).collect();
    assert!(
        by_path["node_modules/bundler-reg"].has_bundle_dependencies
            && !by_path["node_modules/bundler-reg"].in_bundle
    );
    assert!(
        matches!(&by_path["node_modules/bundler-reg/node_modules/inner-a"].kind, PlannedNodeKind::Bundled { bundler } if bundler == "node_modules/bundler-reg")
    );
    assert!(
        matches!(&by_path["node_modules/bundler-reg/node_modules/inner-a/node_modules/deep-leaf"].kind, PlannedNodeKind::Bundled { bundler, .. } if bundler == "node_modules/bundler-reg")
    );
    assert!(
        matches!(&by_path["node_modules/bundler-reg/node_modules/@demo/inner-b"].kind, PlannedNodeKind::Bundled { bundler } if bundler == "node_modules/bundler-reg")
    );
    assert!(
        matches!(&by_path["node_modules/bundler-git/node_modules/git-inner"].kind, PlannedNodeKind::Bundled { bundler, .. } if bundler == "node_modules/bundler-git")
    );
    assert!(
        !plan
            .prefetch
            .contains_key("node_modules/bundler-reg/node_modules/inner-a")
            && plan.prefetch.contains_key("node_modules/bundler-reg")
    );

    for (argv, rc, env) in [
        (&["--no-rebuild-bundle"][..], None, &[][..]),
        (&[], Some("rebuild-bundle=false\n"), &[]),
        (&[], None, &[("npm_config_rebuild_bundle", "false")]),
    ] {
        let c = NpmConfig::from_sources(None, None, rc, &env_map(env), darwin())
            .with_npm_major(Some(11));
        let Eligibility::Eligible(p) = eval_lock("ci", argv, &c, &root, pkgs.clone()) else {
            panic!("expected eligible")
        };
        assert!(!p.rebuild_bundle);
    }

    let dir = TempDir::new().unwrap();
    write_json(
        &dir.path().join("package.json"),
        &j(r#"{"name":"o","version":"1.0.0","dependencies":{"orphan-pkg":"1.0.0"}}"#),
    );
    write_json(
        &dir.path().join("package-lock.json"),
        &j(
            r#"{"name":"o","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"o","version":"1.0.0","dependencies":{"orphan-pkg":"1.0.0"}},"node_modules/orphan-pkg":{"version":"1.0.0","inBundle":true}}}"#,
        ),
    );
    let reasons = eval_all(
        dir.path(),
        &["ci"],
        Some(&npm_runtime_with_version("11.20.0").1),
    );
    assert!(
        reasons.len() == 1
            && matches!(&reasons[0], IneligibleReason::BundledDependency { path, .. } if path == "node_modules/orphan-pkg")
    );
}

#[test]
fn workspace_override_forwarding_tracks_arborist_runtime_and_clears_gutenberg_overrides() {
    for (ver, expected) in [
        ("10.9.11", false),
        ("11.14.0", false),
        ("11.17.0", false),
        ("11.18.0", true),
        ("12.2.3", true),
    ] {
        assert_eq!(
            npm_runtime_with_version(ver)
                .1
                .forwards_workspace_overrides(),
            expected,
            "npm {ver}"
        );
    }
    assert!(!no_npm_runtime().forwards_workspace_overrides());

    let probe = |ver: &str, link_js: &str, bit_js: Option<&str>| {
        let (_d, rt) = npm_runtime_with_version(ver);
        let lib = rt.npm_dir.join("node_modules/@npmcli/arborist/lib");
        fs::create_dir_all(lib.join("arborist")).unwrap();
        fs::write(lib.join("link.js"), link_js).unwrap();
        if let Some(bit) = bit_js {
            fs::write(lib.join("arborist/build-ideal-tree.js"), bit).unwrap();
        }
        rt.forwards_workspace_overrides()
    };
    assert!(!probe("11.21.3", "class Link extends Node {}", None));
    assert!(!probe(
        "11.21.3",
        "recalculateOutEdgesOverrides () { if (!overrideMatchesSubtree(this.overrides, this.target)) return }",
        Some("class IdealTreeBuilder { #resolveLinks () {} }")
    ));
    assert!(probe(
        "10.9.11",
        "recalculateOutEdgesOverrides () { if (!overrideMatchesSubtree(this.overrides, this.target)) return }",
        Some("if (link.overrides) { link.target.updateOverridesEdgeInAdded(link.overrides) }")
    ));

    let gutenberg_dir = fixtures_dir().join("gutenberg");
    assert!(eval_all(&gutenberg_dir, &["ci"], Some(&npm_runtime_with_version("10.9.11").1)).iter().any(|r| matches!(r, IneligibleReason::OverrideNotSatisfied { from, .. } if from == "node_modules/eslint-plugin-import")));
    for ver in ["11.21.3", "12.2.3"] {
        assert!(
            !eval_all(
                &gutenberg_dir,
                &["ci"],
                Some(&npm_runtime_with_version(ver).1)
            )
            .iter()
            .any(|r| matches!(
                r,
                IneligibleReason::OverrideNotSatisfied { .. }
                    | IneligibleReason::OverrideConflict { .. }
                    | IneligibleReason::UnsupportedOverride { .. }
            ))
        );
    }
}

#[test]
fn linked_bundled_dependencies_stay_inside_their_bundler_store_entry() {
    let (_npm, rt) = modern_linked_npm_runtime("12.2.3");
    let root = j(
        r#"{"name":"app","version":"1.0.0","dependencies":{"bundler":"1.0.0","normal-dep":"2.0.0"}}"#,
    );
    let plan_of = |mut packages: Value| {
        let dir = TempDir::new().unwrap();
        packages[""] = root.clone();
        write_json(&dir.path().join("package.json"), &root);
        write_json(
            &dir.path().join("package-lock.json"),
            &json!({"name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
        );
        fs::write(dir.path().join(".npmrc"), "install-strategy=linked\n").unwrap();
        eval_dir_rt(dir.path(), &["ci"], darwin(), &empty_env(), Some(&rt))
    };
    let bundler = |extra: &str| reg_entry_extra("bundler", "1.0.0", j(extra));
    let bundling = r#"{"bundleDependencies":["inner-a"],"dependencies":{"inner-a":"1.0.0","normal-dep":"1.0.0"}}"#;
    let inner_a = j(r#"{"version":"1.0.0","inBundle":true,"dependencies":{"deep-leaf":"1.0.0"}}"#);
    let deep_leaf = j(r#"{"version":"1.0.0","inBundle":true}"#);
    let lock = |bundler_entry: Value, extra: &[(&str, Value)]| {
        let mut packages = json!({
            "node_modules/bundler": bundler_entry,
            "node_modules/bundler/node_modules/normal-dep": reg_entry("normal-dep", "1.0.0"),
            "node_modules/normal-dep": reg_entry("normal-dep", "2.0.0"),
        });
        for (loc, entry) in extra {
            packages[*loc] = entry.clone();
        }
        packages
    };
    let in_bundle = [
        ("node_modules/bundler/node_modules/inner-a", inner_a.clone()),
        ("node_modules/bundler/node_modules/deep-leaf", deep_leaf),
    ];

    let bundler_store = "node_modules/.store/bundler@1.0.0-J9S_MZLhMqh9AyDo86qkcw/node_modules";
    let layout = BTreeSet::from([
        "node_modules/bundler".to_owned(),
        "node_modules/normal-dep".to_owned(),
        format!("{bundler_store}/bundler"),
        format!("{bundler_store}/normal-dep"),
        "node_modules/.store/normal-dep@1.0.0-f7IKlW7umDwMZIJ9RBQTVg/node_modules/normal-dep"
            .to_owned(),
        "node_modules/.store/normal-dep@2.0.0-Y-QMCdHrlpQY9ghiFbK5Pg/node_modules/normal-dep"
            .to_owned(),
    ]);
    for (label, packages) in [
        (
            "hoisted lockfile with inBundle entries",
            lock(bundler(bundling), &in_bundle),
        ),
        ("lockfile saved by linked npm", lock(bundler(bundling), &[])),
        (
            "same bundler without the bundled edge",
            lock(bundler(r#"{"dependencies":{"normal-dep":"1.0.0"}}"#), &[]),
        ),
    ] {
        let decision = plan_of(packages);
        assert!(
            matches!(decision, Eligibility::Eligible(_)),
            "{label}: {decision:?}"
        );
        assert_eq!(planned_paths(&decision), layout, "{label}");
    }

    let nested_consumer = (
        "node_modules/bundler/node_modules/consumer",
        reg_entry_extra(
            "consumer",
            "1.0.0",
            j(r#"{"dependencies":{"inner-a":"1.0.0"}}"#),
        ),
    );
    for (label, packages, path) in [
        (
            "bundleDependencies: true",
            lock(
                bundler(r#"{"bundleDependencies":true,"dependencies":{"normal-dep":"1.0.0"}}"#),
                &[],
            ),
            "node_modules/bundler",
        ),
        (
            "non-bundled package resolving to a bundled one",
            lock(
                bundler(
                    r#"{"bundleDependencies":["inner-a"],"dependencies":{"inner-a":"1.0.0","consumer":"1.0.0","normal-dep":"1.0.0"}}"#,
                ),
                &[
                    in_bundle[0].clone(),
                    in_bundle[1].clone(),
                    nested_consumer.clone(),
                ],
            ),
            "node_modules/bundler/node_modules/inner-a",
        ),
    ] {
        let decision = plan_of(packages);
        assert!(
            matches!(&decision, Eligibility::Ineligible(IneligibleReason::BundledDependency { path: p, .. }) if p == path),
            "{label}: {decision:?}"
        );
    }
}

#[test]
fn npm_10_bundle_load_requires_ancestors_of_non_optional_links() {
    let dir = TempDir::new().unwrap();
    let root = json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": {"zeta": "1.0.0"},
    });
    write_json(&dir.path().join("package.json"), &root);
    let bundler_entry = reg_entry_extra(
        "zeta",
        "1.0.0",
        json!({
            "bundleDependencies": ["lambda"],
            "optionalDependencies": {"lambda": "1.0.0"},
        }),
    );
    let lock = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": root,
            "node_modules/zeta": bundler_entry,
            "node_modules/zeta/node_modules/lambda": {
                "version": "1.0.0",
                "inBundle": true,
                "optional": true,
                "optionalDependencies": {"bad": "1.0.0"},
            },
            "node_modules/zeta/node_modules/lambda/node_modules/bad": {
                "version": "1.0.0",
                "inBundle": true,
                "optional": true,
                "os": ["win32"],
                "dependencies": {"zeta": "1.0.0"},
            },
            "node_modules/zeta/node_modules/lambda/node_modules/bad/node_modules/zeta": {
                "resolved": "node_modules/zeta",
                "link": true,
            },
        },
    });
    write_json(&dir.path().join("package-lock.json"), &lock);
    let decision = eval_with_npm(dir.path(), "10.9.11", &["ci"]);
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ),
        "non-optional link inside optional bundle clears optional on its incompatible ancestor: {decision:?}"
    );
}

#[test]
fn publish_times_are_not_asked_for_when_npm_removes_a_bundled_package() {
    let dir = TempDir::new().unwrap();
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {"bundler": "^1.0.0"}});
    let dirs = IntegrityDirs {
        store_dir: Some(dir.path().join("store")),
        cacache_dir: Some(dir.path().join("_cacache")),
        fetch_misses: true,
        ..IntegrityDirs::default()
    };
    write_json(&dir.path().join("package.json"), &root);
    fs::write(dir.path().join(".npmrc"), "before=2025-01-01\n").unwrap();
    for (npm, extraneous, has_script, is_asked) in [
        ("11.21.3", true, true, false),
        ("11.21.3", true, false, true),
        ("11.21.3", false, false, true),
        ("10.9.11", true, false, true),
    ] {
        let mut inner = json!({"version": "1.0.0", "inBundle": true, "license": "MIT"});
        let mut bundler = json!({"version": "1.0.0", "bundleDependencies": ["inner"]});
        if extraneous {
            inner["extraneous"] = json!(true);
        } else {
            bundler["dependencies"] = json!({"inner": "^1.0.0"});
        }
        if has_script {
            inner["hasInstallScript"] = json!(true);
        }
        write_json(
            &dir.path().join("package-lock.json"),
            &json!({
                "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {
                    "": root,
                    "node_modules/bundler": bundler,
                    "node_modules/bundler/node_modules/inner": inner,
                }
            }),
        );
        let (_npm, runtime) = npm_runtime_with_version(npm);
        let decision = evaluate_dir_with_integrity_dirs(
            dir.path(),
            None,
            &owned_args(&["ci"]),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&runtime),
            &dirs,
        )
        .decision;
        match &decision {
            Eligibility::Eligible(plan) if is_asked => {
                assert!(plan.integrity_fetches.contains_key("node_modules/bundler"));
            }
            Eligibility::Ineligible(reason) if !is_asked => {
                let reason = reason.to_string();
                assert!(
                    reason.contains("removes a package from its bundle"),
                    "{reason}"
                );
            }
            _ => panic!("npm {npm}, extraneous {extraneous}, script {has_script}: {decision:?}"),
        }
    }
}
