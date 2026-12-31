use super::*;

#[test]
fn engine_strict_enforces_root_workspace_and_dependency_engines() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let base_cfg = || {
        cfg_rc("engine-strict = true\n")
            .with_node_version("v24.18.0")
            .with_npm_version("11.20.0")
    };
    let (lock_raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&lock_raw).unwrap();
    assert!(Eligibility::evaluate("ci", &[], &base_cfg(), &lock, &manifests).is_eligible());

    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&dir, tmp.path());
    let lp = tmp.path().join("package-lock.json");
    let eval_mod = |argv: &[&str], cfg: &NpmConfig, engines: Value| {
        set_lock_entry_field(&lp, "node_modules/shared-tool", "engines", engines);
        let raw = fs::read_to_string(&lp).unwrap();
        Eligibility::evaluate(
            "ci",
            argv,
            cfg,
            &Lockfile::parse(&raw).unwrap(),
            &ProjectManifests::load_from_dir(tmp.path()).unwrap(),
        )
    };

    let bad = j(r#"{"node":">=30.0.0"}"#);
    assert_incompatible_engine(
        &eval_mod(&[], &base_cfg(), bad.clone()),
        "node_modules/shared-tool",
    );
    assert!(
        Eligibility::evaluate(
            "ci",
            &["--no-engine-strict"],
            &base_cfg(),
            &lock,
            &manifests
        )
        .is_eligible()
    );
    assert_incompatible_engine(
        &eval_mod(&["--no-engine-strict"], &base_cfg(), bad.clone()),
        "node_modules/shared-tool",
    );
    let non_strict = NpmConfig::new(darwin())
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0");
    assert!(eval_mod(&[], &non_strict, bad.clone()).is_eligible());
    assert_incompatible_engine(
        &eval_mod(&["--engine-strict"], &non_strict, bad.clone()),
        "node_modules/shared-tool",
    );
    assert!(
        eval_mod(
            &["--omit=dev"],
            &base_cfg().with_skips_omitted_engine_checks(true),
            bad.clone()
        )
        .is_eligible()
    );
    assert_incompatible_engine(
        &eval_mod(
            &["--omit=dev"],
            &base_cfg().with_skips_omitted_engine_checks(false),
            bad,
        ),
        "node_modules/shared-tool",
    );
    assert!(
        !npm_runtime_with_version("11.0.0")
            .1
            .skips_omitted_engine_checks()
    );
    assert!(
        split_npm_argv(&owned_args(&["--engine-strict", "ci"])).is_ok()
            && split_npm_argv(&owned_args(&["--no-engine-strict", "ci"])).is_ok()
    );

    let cfg_pre = cfg_rc("engine-strict = true\n")
        .with_node_version("v24.18.0")
        .with_npm_version("12.0.0-alpha.0");
    assert!(!eval_mod(&[], &cfg_pre, j(r#"{"npm":">=12.0.0"}"#)).is_eligible());
    assert!(eval_mod(&[], &cfg_pre, j(r#"{"npm":">=12"}"#)).is_eligible());
    assert!(!eval_mod(&[], &cfg_pre, j(r#"{"npm":"~12.0"}"#)).is_eligible());

    for (val, ok) in [
        (j(r#"["node >= 999.0.0"]"#), true),
        (j(r#"{"node":null,"npm":""}"#), true),
        (j(r#"{"node":false,"npm":0}"#), true),
        (j(r#"{"node":18}"#), false),
        (j(r#"{"node":"01.2.3"}"#), false),
    ] {
        assert_eq!(eval_mod(&[], &base_cfg(), val).is_eligible(), ok);
    }

    let ws = TempDir::new().unwrap();
    copy_dir_recursive(&dir, ws.path());
    set_manifest_field(
        &ws.path().join("package.json"),
        "engines",
        j(r#"{"node":">=30.0.0"}"#),
    );
    let ws_lock_raw = fs::read_to_string(ws.path().join("package-lock.json")).unwrap();
    let ws_lock = Lockfile::parse(&ws_lock_raw).unwrap();
    assert_incompatible_engine(
        &Eligibility::evaluate(
            "ci",
            &[],
            &base_cfg(),
            &ws_lock,
            &ProjectManifests::load_from_dir(ws.path()).unwrap(),
        ),
        "",
    );
    set_manifest_field(
        &ws.path().join("package.json"),
        "engines",
        j(r#"{"node":">=20.0.0"}"#),
    );
    set_manifest_field(
        &ws.path().join("packages/pkg-a/package.json"),
        "engines",
        j(r#"{"npm":">=99.0.0"}"#),
    );
    let ws_m2 = ProjectManifests::load_from_dir(ws.path()).unwrap();
    assert_incompatible_engine(
        &Eligibility::evaluate("ci", &[], &base_cfg(), &ws_lock, &ws_m2),
        "packages/pkg-a",
    );
    assert_incompatible_engine(
        &Eligibility::evaluate(
            "ci",
            &[],
            &cfg_rc("engine-strict = true\n").with_npm_version("11.20.0"),
            &ws_lock,
            &ws_m2,
        ),
        "",
    );

    let gb = fixtures_dir().join("gutenberg");
    let (_d1, mut rt_ok) = npm_runtime_with_version("12.2.3");
    rt_ok.node_version = Some("v26.14.0".to_owned());
    assert!(
        !eval_all(&gb, &["ci"], Some(&rt_ok))
            .iter()
            .any(|r| matches!(
                r,
                IneligibleReason::IncompatibleEngine { .. }
                    | IneligibleReason::IncompatibleDevEngine { .. }
            ))
    );
    let (_d2, mut rt_old) = npm_runtime_with_version("11.21.3");
    rt_old.node_version = Some("v22.0.0".to_owned());
    assert!(eval_all(&gb, &["ci"], Some(&rt_old)).iter().any(|r| matches!(r, IneligibleReason::IncompatibleDevEngine { engine, .. } if engine == "runtime")));
}

#[test]
fn dev_engines_parity_on_all_fast_path_installs() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let lock_raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let lock = Lockfile::parse(&lock_raw).unwrap();
    let eval_patch = |patch: Value, cfg: &NpmConfig| {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&dir, tmp.path());
        let mut root_pkg: Value =
            serde_json::from_str(&fs::read_to_string(tmp.path().join("package.json")).unwrap())
                .unwrap();
        root_pkg
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        write_json(&tmp.path().join("package.json"), &root_pkg);
        Eligibility::evaluate(
            "ci",
            &[],
            cfg,
            &lock,
            &ProjectManifests::load_from_dir(tmp.path()).unwrap(),
        )
    };
    let cfg = NpmConfig::new(darwin())
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0")
        .with_dev_engines(true);
    let strict_cfg = cfg_rc("engine-strict = true\n")
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0")
        .with_dev_engines(true);

    assert!(eval_patch(j(r#"{"engines":{"node":">=99.0.0"},"devEngines":{"runtime":[{"name":"bun","version":">=1.0.0"},{"name":"node","version":">=24.18.0"}],"packageManager":{"name":"npm","version":">=11.18.0","onFail":"error"},"os":{"name":"darwin"},"cpu":{"name":"arm64"}}}"#), &strict_cfg).is_eligible());

    let old_strict = cfg_rc("engine-strict = true\n")
        .with_node_version("v24.18.0")
        .with_npm_version("10.8.2")
        .with_dev_engines(false);
    assert_incompatible_engine(
        &eval_patch(
            j(
                r#"{"engines":{"node":">=99.0.0"},"devEngines":{"runtime":{"name":"node","version":">=20.0.0"}}}"#,
            ),
            &old_strict,
        ),
        "",
    );

    assert!(eval_patch(j(r#"{"devEngines":{"runtime":{"name":"node","version":">=99.0.0","onFail":"ignore"}}}"#), &cfg).is_eligible());
    for on_fail in [None, Some("error"), Some("download")] {
        let mut rule = j(r#"{"name":"node","version":">=99.0.0"}"#);
        if let Some(m) = on_fail {
            rule["onFail"] = json!(m);
        }
        assert!(
            matches!(eval_patch(json!({"devEngines": {"runtime": rule}}), &cfg), Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { ref engine, .. }) if engine == "runtime")
        );
    }
    for (case, dev_engines, warns) in [
        (
            "npm warns and installs",
            r#"{"packageManager":{"name":"npm","version":"^12","onFail":"warn"}}"#,
            Some(true),
        ),
        (
            "the last alternative's onFail counts",
            r#"{"runtime":[{"name":"bun","onFail":"error"},{"name":"node","version":">=99","onFail":"warn"}]}"#,
            Some(true),
        ),
        (
            "one alternative matches",
            r#"{"runtime":[{"name":"bun"},{"name":"node","onFail":"warn"}]}"#,
            Some(false),
        ),
        (
            "another engine still stops npm",
            r#"{"packageManager":{"name":"npm","version":"^12","onFail":"warn"},"cpu":{"name":"x64"}}"#,
            None,
        ),
        (
            "npm rejects the entry before it can warn",
            r#"{"packageManager":{"name":"npm","version":"^12","onFail":"warn"},"runtime":{"onFail":"warn"}}"#,
            None,
        ),
    ] {
        let warned = match eval_patch(json!({"devEngines": j(dev_engines)}), &cfg) {
            Eligibility::Eligible(plan) => Some(plan.engine_warnings.dev_engines),
            Eligibility::Ineligible(_) => None,
        };
        assert_eq!(warned, warns, "{case}");
    }
    let pre = NpmConfig::new(darwin())
        .with_node_version("v24.18.1-alpha.1")
        .with_npm_version("11.20.0")
        .with_dev_engines(true);
    assert!(
        matches!(eval_patch(j(r#"{"devEngines":{"runtime":{"name":"node","version":">=24.18.0"}}}"#), &pre), Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { ref engine, .. }) if engine == "runtime")
    );

    for bad in [
        "null",
        r#"{"unknown":{"name":"x"}}"#,
        r#"{"runtime":{"name":"node","bogus":true}}"#,
        r#"{"runtime":{"version":">=20"}}"#,
        r#"{"runtime":{"name":"node","onFail":"nope"}}"#,
        r#"{"os":{"name":"darwin","version":">=20.0.0"}}"#,
        r#"{"libc":{"name":"glibc"}}"#,
    ] {
        assert!(
            matches!(
                eval_patch(json!({"devEngines": j(bad)}), &cfg),
                Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { .. })
            ),
            "{bad}"
        );
    }
}

#[test]
fn optional_dependency_engine_mismatch_prunes_optional_set() {
    let root = j(
        r#"{"name":"opt-eng","version":"1.0.0","dependencies":{"shared":"^1.0.0"},"optionalDependencies":{"opt-parent":"^1.0.0"}}"#,
    );
    let pkgs = json!({
        "node_modules/shared": reg_entry("shared", "1.0.0"),
        "node_modules/opt-parent": reg_entry_extra("opt-parent", "1.0.0", j(r#"{"optional":true,"engines":{"node":">=30.0.0"},"dependencies":{"opt-only-child":"^1.0.0","shared":"^1.0.0"}}"#)),
        "node_modules/opt-only-child": reg_entry_extra("opt-only-child", "1.0.0", j(r#"{"optional":true}"#)),
    });
    assert_eq!(
        planned_paths(&eval_lock(
            "ci",
            &[],
            &NpmConfig::new(darwin()).with_node_version("v22.0.0"),
            &root,
            pkgs.clone()
        )),
        BTreeSet::from(["node_modules/shared".to_owned()])
    );
    assert_eq!(
        planned_paths(&eval_lock(
            "ci",
            &[],
            &NpmConfig::new(darwin()).with_node_version("v30.0.0"),
            &root,
            pkgs
        ))
        .len(),
        3
    );
}

#[test]
fn engine_warnings_follow_arborist_inventory_without_engine_strict() {
    let eng = r#""engines":{"node":">=99"}"#;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    for sub in ["packages/w", "packages/nv", "vendor/l"] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(root.join("package.json"), format!(r#"{{"name":"p","version":"1.0.0",{eng},"workspaces":["packages/*"],"dependencies":{{"x":"npm:y@1.0.0","b":"1.0.0","l":"file:vendor/l"}},"devDependencies":{{"d":"1.0.0"}},"optionalDependencies":{{"o":"1.0.0"}}}}"#)).unwrap();
    fs::write(
        root.join("packages/w/package.json"),
        format!(r#"{{"name":"w","version":"2.0.0",{eng}}}"#),
    )
    .unwrap();
    fs::write(
        root.join("packages/nv/package.json"),
        format!(r#"{{"name":"nv",{eng}}}"#),
    )
    .unwrap();
    fs::write(
        root.join("vendor/l/package.json"),
        r#"{"name":"l","version":"3.0.0","engines":{"node":">=98"}}"#,
    )
    .unwrap();
    let pkg = |name: &str, extra: &str| {
        format!(
            r#""version":"1.0.0","resolved":"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz","integrity":"{ZERO_SRI}"{extra}"#
        )
    };
    fs::write(root.join("package-lock.json"), format!(
        r#"{{"name":"p","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{{"":{{"name":"p","version":"1.0.0","workspaces":["packages/*"],{eng},"dependencies":{{"x":"npm:y@1.0.0","b":"1.0.0","l":"file:vendor/l"}},"devDependencies":{{"d":"1.0.0"}},"optionalDependencies":{{"o":"1.0.0"}}}},"node_modules/x":{{"name":"y",{x}}},"node_modules/b":{{{b}}},"node_modules/d":{{{d}}},"node_modules/o":{{{o}}},"node_modules/w":{{"resolved":"packages/w","link":true}},"node_modules/nv":{{"resolved":"packages/nv","link":true}},"node_modules/l":{{"resolved":"vendor/l","link":true}},"packages/w":{{"version":"2.0.0",{eng}}},"packages/nv":{{{eng}}},"vendor/l":{{"version":"3.0.0","engines":{{"node":">=98"}}}}}}}}"#,
        x = pkg("y", r#","engines":{"npm":">=1","node":">=99"}"#),
        b = pkg("b", r#","engines":["node >=99"]"#),
        d = pkg("d", &format!(r#","dev":true,{eng}"#)),
        o = pkg("o", &format!(r#","optional":true,{eng}"#)),
    )).unwrap();

    let warnings = |rt: &NpmRuntime, argv: &[&str]| -> Vec<(Option<String>, String)> {
        let Eligibility::Eligible(plan) =
            eval_dir_rt(root, argv, linux_glibc(), &empty_env(), Some(rt))
        else {
            panic!("expected eligible")
        };
        assert!(
            plan.engine_warnings
                .packages
                .iter()
                .all(|w| w.node.as_deref() == Some("v22.0.0"))
        );
        plan.engine_warnings
            .packages
            .into_iter()
            .map(|w| (w.id, w.required_json))
            .collect()
    };
    let n99 = r#"{"node":">=99"}"#.to_owned();
    let expected = |with_dev: bool| {
        let mut out = vec![
            (Some("p@1.0.0".into()), n99.clone()),
            (
                Some("y@1.0.0".into()),
                r#"{"npm":">=1","node":">=99"}"#.into(),
            ),
        ];
        if with_dev {
            out.push((Some("d@1.0.0".into()), n99.clone()));
        }
        for _ in 0..2 {
            out.extend([
                (Some("w@2.0.0".into()), n99.clone()),
                (None, n99.clone()),
                (Some("l@3.0.0".into()), r#"{"node":">=98"}"#.into()),
            ]);
        }
        out
    };
    let (_old, old_npm) = npm_runtime_with_version("10.9.4");
    assert_eq!(warnings(&old_npm, &["ci"]), expected(true));
    assert_eq!(warnings(&old_npm, &["ci", "--omit=dev"]), expected(true));
    let (_new, new_npm) = npm_runtime_with_version("11.21.3");
    let arb = new_npm
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arb).unwrap();
    fs::write(arb.join("build-ideal-tree.js"), "async #checkEngineAndPlatform () { if (!node.optional && !node.shouldOmit(omitSet)) {} }\n").unwrap();
    assert_eq!(warnings(&new_npm, &["ci"]), expected(true));
    assert_eq!(warnings(&new_npm, &["ci", "--omit=dev"]), expected(false));
    assert!(matches!(
        eval_dir_rt(
            root,
            &["ci", "--engine-strict"],
            linux_glibc(),
            &empty_env(),
            Some(&new_npm)
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { .. })
    ));
}

#[test]
fn installs_npm_rejects_for_platform_or_engines_go_to_npm() {
    const INSIDE_SKIPPED: &str = "node_modules/skipped/node_modules/inside";
    let project = |at: &str, limits: &Value| {
        let limited = |own: &str| {
            let mut own = j(own);
            own.as_object_mut()
                .unwrap()
                .extend(limits.as_object().unwrap().clone());
            own
        };
        let root = r#"{"name":"rejected","version":"1.0.0","devDependencies":{"dev":"1.0.0"},"optionalDependencies":{"skipped":"1.0.0"}}"#;
        let dev = r#"{"dev":true}"#;
        let inside = r#"{"version":"1.0.0","extraneous":true}"#;
        let own = |path: &str, fields: &str| {
            if path == at {
                limited(fields)
            } else {
                j(fields)
            }
        };
        (
            own("", root),
            json!({
                "node_modules/dev": reg_entry_extra("dev", "1.0.0", own("node_modules/dev", dev)),
                "node_modules/skipped": reg_entry_extra("skipped", "1.0.0", j(r#"{"optional":true,"os":["win32"],"bundleDependencies":["absent"]}"#)),
                INSIDE_SKIPPED: own(INSIDE_SKIPPED, inside),
            }),
        )
    };
    for (npm, checks_omitted, prunes_extraneous) in [
        ("10.8.0", true, false),
        ("10.9.11", true, false),
        ("11.6.1", false, false),
        ("11.12.1", false, true),
        ("12.2.3", false, true),
    ] {
        for (limit, strict) in [
            (r#"{"os":["linux"]}"#, false),
            (r#"{"cpu":["s390x"]}"#, false),
            (r#"{"libc":["glibc"]}"#, false),
            (r#"{"engines":{"node":"<1"}}"#, true),
            (r#"{"engines":{"node":"<1"}}"#, false),
        ] {
            let cfg = cfg_rc(if strict { "engine-strict = true\n" } else { "" })
                .with_node_version("v24.18.0")
                .with_npm_version(npm)
                .with_skips_omitted_engine_checks(!checks_omitted);
            let limits = j(limit);
            let only_warns = limits.get("engines").is_some() && !strict;
            for (at, argv, npm_checks) in [
                ("", &[][..], true),
                ("node_modules/dev", &[], true),
                ("node_modules/dev", &["--omit=dev"], checks_omitted),
                (INSIDE_SKIPPED, &[], !prunes_extraneous),
            ] {
                let case = format!("npm {npm}, {limit} at `{at}`, strict {strict}, {argv:?}");
                let (root, packages) = project(at, &limits);
                let rejected = match eval_lock("ci", argv, &cfg, &root, packages) {
                    Eligibility::Ineligible(
                        IneligibleReason::IncompatiblePlatform { path, .. }
                        | IneligibleReason::IncompatibleEngine { path, .. },
                    ) => Some(path),
                    Eligibility::Ineligible(reason) => panic!("{case}: {reason}"),
                    Eligibility::Eligible(_) => None,
                };
                let expected = (npm_checks && !only_warns).then(|| at.to_owned());
                assert_eq!(rejected, expected, "{case}");
            }
        }
    }
}
