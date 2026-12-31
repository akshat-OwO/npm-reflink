use super::*;

#[test]
fn npm_decides_ambiguous_timing_values_unless_overridden() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    for (rc, value, args, needs_npm) in [
        ("timing=false", Some("1"), &[][..], true),
        ("timing=${TIME_IT}", None, &[][..], true),
        ("timing=${TIME_IT}", Some("false"), &[][..], false),
        ("timing=false", Some("1"), &["--no-timing"][..], false),
        (
            "timing=false",
            Some("true"),
            &["--prefer-online", "--offline"][..],
            true,
        ),
        (
            "timing=false",
            Some("true"),
            &["--no-prefer-online", "--no-timing"][..],
            false,
        ),
    ] {
        let mut env = env_map(&[("TIME_IT", "true")]);
        if let Some(v) = value {
            env.insert("npm_config_timing".to_owned(), v.to_owned());
        }
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &env, darwin());
        let Eligibility::Eligible(plan) =
            Eligibility::evaluate("ci", args, &cfg, &lock, &manifests)
        else {
            panic!("{rc}")
        };
        assert_eq!(plan.timing, needs_npm, "{rc}, {value:?}, {args:?}");
    }
}

#[test]
fn cli_commands_and_safe_flag_allowlist() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let cfg = NpmConfig::new(darwin());

    for cmd in ["ci", "clean-install", "install", "i", "add"] {
        let Eligibility::Eligible(plan) = Eligibility::evaluate(
            cmd,
            &[
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "--fund",
                "--prefer-offline",
                "--offline",
                "--loglevel",
                "warn",
                "--silent",
                "-s",
                "--quiet",
                "-q",
                "--omit=dev",
                "--include=optional",
                "--production",
                "--no-save",
                "--no-progress",
                "--foreground-scripts",
            ],
            &cfg,
            &lock,
            &manifests,
        ) else {
            panic!("expected `{cmd}` eligible")
        };
        assert!(plan.ignore_scripts && plan.omit == BTreeSet::from([OmitType::Dev]));
        assert!(
            !plan
                .nodes
                .iter()
                .any(|n| n.path == "node_modules/shared-tool")
        );
    }
    for bad_cmd in ["update", "uninstall", "audit", "run", "exec", "pack"] {
        assert!(matches!(
            Eligibility::evaluate(bad_cmd, &[], &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::UnsupportedCommand { .. })
        ));
    }
    for (cmd, argv) in [
        ("install", &["lodash"][..]),
        ("i", &["--no-audit", "lodash@4"]),
        ("add", &["--", "lodash"]),
        ("ci", &["lodash"]),
    ] {
        assert!(matches!(
            Eligibility::evaluate(cmd, argv, &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::PositionalArguments { .. })
        ));
    }
    for bad_flag in [
        "-g",
        "--global",
        "-w",
        "--workspace=pkg-a",
        "--workspaces=false",
        "--dry-run",
        "--package-lock-only",
        "--force",
        "-f",
        "--unknown-flag",
        "--audit",
        "--save",
        "--progress",
    ] {
        assert_unsupported_flag(&Eligibility::evaluate(
            "ci",
            &[bad_flag],
            &cfg,
            &lock,
            &manifests,
        ));
    }
    for (flag, strategy) in [
        ("--install-strategy=linked", "linked"),
        ("--install-strategy=nested", "nested"),
    ] {
        assert_eq!(
            Eligibility::evaluate("ci", &[flag], &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
                strategy: strategy.to_owned()
            })
        );
    }
    assert!(
        Eligibility::evaluate(
            "ci",
            &["--install-strategy=shallow"],
            &cfg,
            &lock,
            &manifests
        )
        .is_eligible()
    );
    let linked_cfg = cfg.clone().with_modern_linked_layout(true);
    let Eligibility::Eligible(lp) = Eligibility::evaluate(
        "ci",
        &["--install-strategy=linked"],
        &linked_cfg,
        &lock,
        &manifests,
    ) else {
        panic!("expected linked eligible")
    };
    assert!(lp.is_linked());
    for bad_argv in [
        &["--loglevel=bogus"][..],
        &["--loglevel"],
        &["--omit=bogus"],
        &["--include=bogus"],
        &["--ignore-scripts=maybe"],
    ] {
        assert!(matches!(
            Eligibility::evaluate("ci", bad_argv, &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
        ));
    }
}

#[test]
fn npm_config_disk_precedence_and_userconfig_env() {
    let tmp = TempDir::new().unwrap();
    let project_dir = tmp.path().join("project");
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), &project_dir);

    let global_rc = tmp.path().join("global.npmrc");
    let user_rc = tmp.path().join("custom-user.npmrc");
    fs::write(&global_rc, "install-strategy = nested\nomit[] = peer\n").unwrap();
    fs::write(
        &user_rc,
        "install-strategy = shallow\nignore-scripts = true\n",
    )
    .unwrap();
    fs::write(
        project_dir.join(".npmrc"),
        "install-strategy = ${MY_STRAT}\nomit[] = dev\n",
    )
    .unwrap();

    let mut env = env_map(&[
        ("MY_STRAT", "hoisted"),
        ("npm_config_userconfig", &user_rc.display().to_string()),
        ("NPM_CONFIG_GLOBALCONFIG", &global_rc.display().to_string()),
    ]);
    let eval = |argv: &[&str], e: &BTreeMap<String, String>| {
        evaluate_dir(
            &project_dir,
            &owned_args(argv),
            darwin(),
            e,
            Some(tmp.path()),
            Some(&no_npm_runtime()),
        )
    };
    let Eligibility::Eligible(plan) = eval(&["ci"], &env) else {
        panic!("expected eligible")
    };
    assert!(plan.ignore_scripts && plan.omit == BTreeSet::from([OmitType::Dev]));

    let Eligibility::Eligible(plan_inc) = eval(&["ci", "--include=dev"], &env) else {
        panic!("expected eligible")
    };
    assert!(plan_inc.omit.is_empty());

    env.insert(
        "NPM_CONFIG_INSTALL_STRATEGY".to_owned(),
        "linked".to_owned(),
    );
    assert_eq!(
        eval(&["ci"], &env),
        Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
            strategy: "linked".to_owned()
        })
    );
}

#[test]
fn config_tree_affecting_options_and_package_lock_ci_vs_install() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();

    let cfg_no_lock = cfg_rc("package-lock = false");
    assert_unsupported_config(
        &Eligibility::evaluate("install", &[], &cfg_no_lock, &lock, &manifests),
        "package-lock",
    );
    assert!(Eligibility::evaluate("ci", &[], &cfg_no_lock, &lock, &manifests).is_eligible());

    for (rc, key) in [
        ("install-links = true", "install-links"),
        ("global = true", "global"),
        ("location = global", "location"),
        ("dry-run = true", "dry-run"),
        ("package-lock-only = true", "package-lock-only"),
        ("force = true", "force"),
        ("workspaces = false", "workspaces"),
        ("workspace[] = @demo/pkg-a", "workspace"),
        ("bin-links = false", "bin-links"),
    ] {
        assert_unsupported_config(
            &Eligibility::evaluate("ci", &[], &cfg_rc(rc), &lock, &manifests),
            key,
        );
    }
    for (rc, strat) in [
        ("legacy-bundling = true", "nested"),
        ("global-style = true", "shallow"),
        (
            "install-strategy = shallow\nglobal-style = false",
            "shallow",
        ),
        (
            "install-strategy = shallow\nlegacy-bundling = false",
            "shallow",
        ),
    ] {
        assert_eq!(
            Eligibility::evaluate("ci", &[], &cfg_rc(rc), &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
                strategy: strat.to_owned()
            })
        );
    }

    let cfg_prod = cfg_env(&[("NODE_ENV", "production")]);
    let Eligibility::Eligible(p_prod) =
        Eligibility::evaluate("ci", &[], &cfg_prod, &lock, &manifests)
    else {
        panic!("expected eligible")
    };
    assert_eq!(p_prod.omit, BTreeSet::from([OmitType::Dev]));
    let Eligibility::Eligible(p_no_prod) =
        Eligibility::evaluate("ci", &["--no-production"], &cfg_prod, &lock, &manifests)
    else {
        panic!("expected eligible")
    };
    assert!(p_no_prod.omit.is_empty());

    let Eligibility::Eligible(p_win) = Eligibility::evaluate(
        "ci",
        &[],
        &cfg_rc("os = win32\ncolor = false\n"),
        &lock,
        &manifests,
    ) else {
        panic!("expected eligible")
    };
    assert!(
        p_win
            .nodes
            .iter()
            .any(|n| n.path == "node_modules/win-only-opt")
            && !p_win.color.paints_terminals()
    );
    let cfg_col = NpmConfig::from_sources(
        None,
        None,
        Some("color=false\n"),
        &env_map(&[("npm_config_color", "always")]),
        darwin(),
    );
    let Eligibility::Eligible(p_col) =
        Eligibility::evaluate("ci", &[], &cfg_col, &lock, &manifests)
    else {
        panic!("expected eligible")
    };
    assert_eq!(p_col.color, npm_reflink_core::eligibility::Colors::Always);
}

#[test]
fn an_audit_the_user_asked_for_falls_back_with_npm_precedence() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let on = Some("audit=true");
    let off = Some("audit=false");
    for (global, user, project, env, args, asked) in [
        (None, None, None, None, &[][..], false),
        (on, None, None, None, &[], true),
        (None, on, None, None, &[], true),
        (None, None, on, None, &[], true),
        (None, None, None, Some("true"), &[], true),
        (on, off, None, None, &[], false),
        (None, on, off, None, &[], false),
        (None, off, on, None, &[], true),
        (None, None, on, Some("false"), &[], false),
        (None, None, off, Some("true"), &[], true),
        (None, None, on, Some("true"), &["--no-audit"], false),
        (None, None, on, None, &["--audit=false"], false),
        (None, None, Some("audit"), None, &[], true),
        (None, None, Some("[audit]"), None, &[], true),
        (None, None, Some("audit=1"), None, &[], true),
        (None, None, Some("audit=0"), None, &[], true),
        (None, None, Some("audit=null"), None, &[], true),
        (None, None, Some("audit=${CHECK}"), None, &[], true),
        (None, None, Some("audit=${UNSET?}"), None, &[], true),
    ] {
        let mut env_vars = env_map(&[("CHECK", "yes")]);
        if let Some(value) = env {
            env_vars.insert("npm_config_audit".to_owned(), value.to_owned());
        }
        let cfg = NpmConfig::from_sources(global, user, project, &env_vars, darwin());
        let decision = Eligibility::evaluate("ci", args, &cfg, &lock, &manifests);
        if asked {
            assert_unsupported_config(&decision, "audit");
        } else {
            assert!(
                decision.is_eligible(),
                "{global:?} {user:?} {project:?} {env:?} {args:?}: {decision:?}"
            );
        }
    }
    let (lower, upper) = ("npm_config_audit", "NPM_CONFIG_AUDIT");
    for (first, last, asked) in [
        ((lower, "false"), (upper, "true"), true),
        ((lower, "true"), (upper, "false"), false),
        ((upper, "false"), (lower, "true"), true),
        ((upper, "true"), (lower, "false"), false),
        ((upper, "false"), (lower, "false"), false),
    ] {
        let vars = [first, last].map(|(key, value)| (key.to_owned(), value.to_owned()));
        let cfg = NpmConfig::from_sources(
            None,
            None,
            None,
            &npm_reflink_core::eligibility::collect_env(vars),
            darwin(),
        );
        let decision = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests);
        assert_eq!(
            decision.is_eligible(),
            !asked,
            "{first:?} {last:?}: {decision:?}"
        );
    }
}

#[test]
fn npm12_install_config_keys_fall_back_via_cli_rc_and_env() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let (ts_raw, ts_manifests) = load_fixture_lock_and_manifests("typescript");
    let ts_lock = Lockfile::parse(&ts_raw).unwrap();
    let (git_raw, git_manifests) = load_fixture_lock_and_manifests("git-dep");
    let git_lock = Lockfile::parse(&git_raw).unwrap();
    let default_cfg = NpmConfig::new(darwin());

    for (key, value, flag) in [
        ("allow-scripts-pending", "true", "--allow-scripts-pending"),
        ("allow-scripts-pin", "false", "--no-allow-scripts-pin"),
    ] {
        assert_unsupported_flag(&Eligibility::evaluate(
            "ci",
            &[flag, "--ignore-scripts"],
            &default_cfg,
            &lock,
            &manifests,
        ));
        assert!(matches!(
            split_npm_argv(&owned_args(&[flag, "ci"])),
            Err(IneligibleReason::UnsupportedFlag { .. })
        ));
        let env_k = format!("npm_config_{}", key.replace('-', "_"));
        for cfg in [
            cfg_rc(&format!("{key}={value}")),
            cfg_env(&[(&env_k, value)]),
        ] {
            assert_unsupported_config(
                &Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests),
                key,
            );
        }
    }

    for key in ["allow-git", "allow-remote", "allow-directory", "allow-file"] {
        let flag = format!("--{key}=none");
        assert_unsupported_flag(&Eligibility::evaluate(
            "ci",
            &[&flag],
            &default_cfg,
            &lock,
            &manifests,
        ));
        assert!(matches!(
            split_npm_argv(&owned_args(&[&flag, "ci"])),
            Err(IneligibleReason::UnsupportedFlag { .. })
        ));
        let env_k = format!("npm_config_{}", key.replace('-', "_"));
        for val in ["all", "none", "root"] {
            for cfg in [
                cfg_rc(&format!("{key}={val}")).with_node_version("v22.0.0"),
                cfg_env(&[(&env_k, val)]).with_node_version("v22.0.0"),
            ] {
                assert!(Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests).is_eligible());
                assert!(
                    Eligibility::evaluate("install", &[], &cfg, &ts_lock, &ts_manifests)
                        .is_eligible()
                );
            }
        }
        assert_invalid_config(
            &Eligibility::evaluate(
                "ci",
                &[],
                &cfg_rc(&format!("{key}=bogus")),
                &lock,
                &manifests,
            ),
            key,
        );
        assert_invalid_config(
            &Eligibility::evaluate("ci", &[], &cfg_env(&[(&env_k, "bogus")]), &lock, &manifests),
            key,
        );
    }

    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_rc("allow-git=all").with_npm_major(Some(12)), &git_lock, &git_manifests),
        Eligibility::Eligible(ref p) if p.nodes.iter().any(|n| matches!(n.kind, PlannedNodeKind::Git { .. }))
    ));

    let ts_eval = |rc: &str| {
        Eligibility::evaluate(
            "ci",
            &[],
            &cfg_rc(rc).with_node_version("v22.0.0"),
            &ts_lock,
            &ts_manifests,
        )
    };
    for mode in ["none", "root"] {
        assert_unsupported_config(
            &ts_eval(&format!(
                "registry=https://mirror.example.com/\nreplace-registry-host=never\nallow-remote={mode}\n"
            )),
            "allow-remote",
        );
    }
    assert!(matches!(
        ts_eval("registry=https://mirror.example.com/\nreplace-registry-host=never\n"),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    assert!(
        ts_eval(
            "registry=https://mirror.example.com/\nreplace-registry-host=never\nallow-remote=all\n"
        )
        .is_eligible()
    );
    for rrh in ["npmjs", "always"] {
        assert!(ts_eval(&format!("registry=https://mirror.example.com/npm/\nreplace-registry-host={rrh}\nallow-remote=none\n")).is_eligible());
    }

    let scoped_root = j(r#"{"name":"app","version":"1.0.0","dependencies":{"@corp/foo":"1.0.0"}}"#);
    let scoped_pkgs = json!({"node_modules/@corp/foo": {"version": "1.0.0", "resolved": "https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz", "integrity": ZERO_SRI}});
    for rc in [
        "@corp:registry=https://npm.corp.example/registry/\nallow-remote=none\n",
        "registry=https://bücher.example/\n@corp:registry=https://registry.npmjs.org/\nallow-remote=none\n",
        "registry=https://mirror.example.com/\n@corp:registry=https://registry.npmjs.org/\nreplace-registry-host=https://registry.npmjs.org%2e/\nallow-remote=none\n",
    ] {
        assert_unsupported_config(
            &eval_lock("ci", &[], &cfg_rc(rc), &scoped_root, scoped_pkgs.clone()),
            "allow-remote",
        );
    }
    let orphan = eval_lock(
        "ci",
        &[],
        &cfg_rc("allow-remote=none\n"),
        &j(r#"{"name":"app","version":"1.0.0"}"#),
        json!({"node_modules/orphan": reg_entry("orphan", "1.0.0")}),
    );
    assert!(
        matches!(orphan, Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. }) if key == "allow-remote")
            || matches!(orphan, Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { ref path, .. }) if path == "node_modules/orphan")
    );

    assert_unsupported_flag(&Eligibility::evaluate(
        "ci",
        &["--allow-scripts=foo"],
        &default_cfg,
        &lock,
        &manifests,
    ));
    assert_unsupported_config(
        &Eligibility::evaluate(
            "ci",
            &[],
            &cfg_env(&[("npm_config_allow_scripts", "foo")]),
            &lock,
            &manifests,
        ),
        "allow-scripts",
    );
    for res in [
        Eligibility::evaluate(
            "ci",
            &[],
            &cfg_rc(
                "allow-scripts=esbuild\nstrict-allow-scripts=true\ndangerously-allow-all-scripts=true\nforeground-scripts=true",
            ),
            &lock,
            &manifests,
        ),
        Eligibility::evaluate(
            "ci",
            &[
                "--strict-allow-scripts",
                "--dangerously-allow-all-scripts",
                "--foreground-scripts",
            ],
            &default_cfg,
            &lock,
            &manifests,
        ),
    ] {
        let Eligibility::Eligible(p) = res else {
            panic!("expected eligible: {res:?}")
        };
        assert!(p.strict_allow_scripts && p.dangerously_allow_all_scripts && p.foreground_scripts);
    }
}

#[test]
fn npm_umask_config_reaches_the_plan_or_falls_back() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let plan_umask = |rc: Option<&str>, env: &[(&str, &str)]| {
        Eligibility::evaluate(
            "ci",
            &[],
            &NpmConfig::from_sources(None, None, rc, &env_map(env), darwin()),
            &lock,
            &manifests,
        )
    };
    for (rc, env, want) in [
        (None, &[][..], 0),
        (Some("umask=0022\n"), &[], 0o022),
        (Some("umask=0o002\n"), &[], 0o002),
        (Some("umask=18\n"), &[], 0o022),
        (Some("umask=0022\n"), &[("npm_config_umask", "002")], 0o002),
    ] {
        let Eligibility::Eligible(p) = plan_umask(rc, env) else {
            panic!("{rc:?} {env:?}")
        };
        assert_eq!(p.npm_umask, want);
    }
    assert_unsupported_config(&plan_umask(Some("umask=027\n"), &[]), "umask");
    assert_unsupported_config(&plan_umask(None, &[("npm_config_umask", "0077")]), "umask");
    for rc in ["umask=0\n", "umask=abc\n", "umask=0x12\n", "umask=true\n"] {
        assert_invalid_config(&plan_umask(Some(rc), &[]), "umask");
    }
    assert_unsupported_flag(&Eligibility::evaluate(
        "ci",
        &["--umask=022"],
        &NpmConfig::new(darwin()),
        &lock,
        &manifests,
    ));
}
