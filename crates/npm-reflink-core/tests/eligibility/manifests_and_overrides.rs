use super::*;

#[test]
fn optional_set_prunes_transitive_optional_deps_and_preserves_shared_deps() {
    let root = j(
        r#"{"name":"opt-set-demo","version":"1.0.0","dependencies":{"required-a":"1.0.0"},"optionalDependencies":{"win-opt":"1.0.0"}}"#,
    );
    let pkgs = json!({
        "node_modules/required-a": reg_entry_extra("required-a", "1.0.0", j(r#"{"dependencies":{"shared-leaf":"1.0.0"}}"#)),
        "node_modules/shared-leaf": reg_entry("shared-leaf", "1.0.0"),
        "node_modules/win-opt": reg_entry_extra("win-opt", "1.0.0", j(r#"{"optional":true,"os":["win32"],"dependencies":{"opt-only-child":"1.0.0","shared-leaf":"1.0.0"}}"#)),
        "node_modules/opt-only-child": reg_entry_extra("opt-only-child", "1.0.0", j(r#"{"optional":true}"#)),
    });
    assert_eq!(
        planned_paths(&eval_lock(
            "ci",
            &[],
            &NpmConfig::new(darwin()),
            &root,
            pkgs
        )),
        BTreeSet::from([
            "node_modules/required-a".to_owned(),
            "node_modules/shared-leaf".to_owned()
        ])
    );
}

#[test]
fn packages_below_skipped_optional_packages_follow_the_running_npm() {
    let root = j(
        r#"{"name":"shared-below","version":"1.0.0","optionalDependencies":{"@win/first":"1.0.0","second":"1.0.0"},"devDependencies":{"@dev/tool":"1.0.0"}}"#,
    );
    let optional = |extra: &str| j(&format!(r#"{{"optional":true{extra}}}"#));
    let pkgs = json!({
        "node_modules/@dev/tool": reg_entry_extra("@dev/tool", "1.0.0", j(r#"{"dev":true}"#)),
        "node_modules/@win/first": reg_entry_extra("@win/first", "1.0.0", optional(r#","os":["win32"],"dependencies":{"only-first":"1.0.0","shared":"1.0.0"},"optionalDependencies":{"loose":"1.0.0","nested":"1.0.0"}"#)),
        "node_modules/@win/first/node_modules/nested": reg_entry_extra("nested", "1.0.0", optional("")),
        "node_modules/loose": reg_entry_extra("loose", "1.0.0", optional("")),
        "node_modules/only-first": reg_entry_extra("only-first", "1.0.0", optional("")),
        "node_modules/second": reg_entry_extra("second", "1.0.0", optional(r#","os":["win32"],"dependencies":{"shared":"1.0.0"}"#)),
        "node_modules/shared": reg_entry_extra("shared", "1.0.0", optional("")),
    });
    let root_nm = "node_modules";
    let win = "node_modules/@win";
    let dev = "node_modules/@dev";
    let loose = "node_modules/loose";
    let shared = "node_modules/shared";
    for (npm, installed, parents, parents_without_dev) in [
        (
            "10.8.0",
            &[loose, shared][..],
            &[root_nm, win][..],
            &[root_nm, dev, win][..],
        ),
        (
            "11.6.0",
            &[loose, shared],
            &[root_nm, win],
            &[root_nm, dev, win],
        ),
        ("11.6.1", &[loose, shared], &[root_nm, win], &[root_nm, win]),
        ("11.6.2", &[shared], &[], &[]),
        ("11.12.1", &[shared], &[], &[]),
        ("11.13.0", &[], &[], &[]),
        ("12.2.3", &[], &[], &[]),
    ] {
        let cfg = NpmConfig::new(darwin()).with_npm_version(npm);
        for (argv, dev_tool, parents) in [
            (&[][..], &["node_modules/@dev/tool"][..], parents),
            (&["--omit=dev"], &[], parents_without_dev),
        ] {
            let eligibility = eval_lock("ci", argv, &cfg, &root, pkgs.clone());
            assert_eq!(
                planned_paths(&eligibility),
                installed
                    .iter()
                    .chain(dev_tool)
                    .map(|&path| path.to_owned())
                    .collect(),
                "npm {npm} {argv:?}"
            );
            let Eligibility::Eligible(plan) = eligibility else {
                panic!("npm {npm} {argv:?}: not eligible");
            };
            assert_eq!(
                plan.skipped_parent_dirs,
                parents.iter().map(|&path| path.to_owned()).collect(),
                "npm {npm} {argv:?}"
            );
        }
    }
}

#[test]
fn required_incompatible_platform_and_dev_optional_omit_rules() {
    let root = j(
        r#"{"name":"platform-demo","version":"1.0.0","dependencies":{"linux-only":"1.0.0"},"devDependencies":{"dev-pkg":"1.0.0"},"optionalDependencies":{"opt-pkg":"1.0.0"}}"#,
    );
    let pkgs = json!({
        "node_modules/linux-only": reg_entry_extra("linux-only", "1.0.0", j(r#"{"os":["linux"],"libc":["glibc"]}"#)),
        "node_modules/dev-pkg": reg_entry_extra("dev-pkg", "1.0.0", j(r#"{"dev":true,"dependencies":{"dev-opt-shared":"1.0.0"}}"#)),
        "node_modules/opt-pkg": reg_entry_extra("opt-pkg", "1.0.0", j(r#"{"optional":true,"dependencies":{"dev-opt-shared":"1.0.0"}}"#)),
        "node_modules/dev-opt-shared": reg_entry_extra("dev-opt-shared", "1.0.0", j(r#"{"devOptional":true}"#)),
    });
    for plat in [darwin(), Platform::new("linux", "x64", Some("musl"))] {
        assert!(
            matches!(eval_lock("ci", &[], &NpmConfig::new(plat), &root, pkgs.clone()), Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. }) if path == "node_modules/linux-only")
        );
    }
    let cfg = NpmConfig::new(linux_glibc());
    let dev = planned_paths(&eval_lock("ci", &["--omit=dev"], &cfg, &root, pkgs.clone()));
    assert!(dev.contains("node_modules/dev-opt-shared") && !dev.contains("node_modules/dev-pkg"));
    assert_eq!(
        planned_paths(&eval_lock(
            "ci",
            &["--omit=dev", "--omit=optional"],
            &cfg,
            &root,
            pkgs
        )),
        BTreeSet::from(["node_modules/linux-only".to_owned()])
    );
}

#[test]
fn rejects_file_tarball_remote_url_missing_integrity_sha1_and_accepts_custom_registry() {
    let root = j(r#"{"name":"app","version":"1.0.0","dependencies":{"@corp/foo":"1.0.0"}}"#);
    let default_cfg = NpmConfig::new(darwin());
    let custom = json!({"node_modules/@corp/foo": {"version": "1.0.0", "resolved": "https://npm.corp.example/registry/@corp/foo/-/foo-1.0.0.tgz", "integrity": ZERO_SRI}});
    assert!(matches!(
        eval_lock("ci", &[], &default_cfg, &root, custom.clone()),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    assert!(
        eval_lock(
            "ci",
            &[],
            &cfg_rc("@corp:registry = https://npm.corp.example/registry/"),
            &root,
            custom
        )
        .is_eligible()
    );

    assert!(matches!(
        eval_lock(
            "ci",
            &[],
            &default_cfg,
            &root,
            json!({"node_modules/@corp/foo": {"version": "1.0.0", "resolved": "file:vendor/foo-1.0.0.tgz", "integrity": ZERO_SRI}})
        ),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    assert!(matches!(
        eval_lock(
            "ci",
            &[],
            &default_cfg,
            &root,
            j(
                r#"{"node_modules/@corp/foo":{"version":"1.0.0","resolved":"https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz"}}"#
            )
        ),
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity { .. })
    ));
    assert!(matches!(
        eval_lock(
            "ci",
            &[],
            &default_cfg,
            &root,
            j(
                r#"{"node_modules/@corp/foo":{"version":"1.0.0","resolved":"https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz","integrity":"sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA="}}"#
            )
        ),
        Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity { .. })
    ));
}

#[test]
fn an_unnamed_workspace_needs_npm_only_when_linked() {
    let tmp = TempDir::new().unwrap();
    write_json(
        &tmp.path().join("package.json"),
        &j(r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"]}"#),
    );
    write_json(
        &tmp.path().join("package-lock.json"),
        &j(
            r#"{"name":"root","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{
            "":{"name":"root","version":"1.0.0","workspaces":["packages/*"]},
            "node_modules/ws":{"resolved":"packages/ws","link":true},
            "packages/ws":{"version":"1.0.0"}}}"#,
        ),
    );
    let (_npm, runtime) = modern_linked_npm_runtime("12.2.3");
    for (manifest, command) in [
        (r#"{"name":"","version":"1.0.0"}"#, "ci"),
        (r#"{"name":"","version":"1.0.0"}"#, "install"),
        (r#"{"version":"1.0.0"}"#, "ci"),
        (r#"{"version":"1.0.0"}"#, "install"),
    ] {
        write_json(&tmp.path().join("packages/ws/package.json"), &j(manifest));
        let hoisted = eval_dir_rt(
            tmp.path(),
            &[command],
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        );
        assert!(hoisted.is_eligible(), "{command} {manifest}: {hoisted:?}");
        let linked = eval_dir_rt(
            tmp.path(),
            &[command, "--install-strategy=linked"],
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        );
        assert!(
            matches!(
                linked,
                Eligibility::Ineligible(IneligibleReason::WorkspaceOutOfSync { .. })
            ),
            "{command} {manifest}: {linked:?}"
        );
    }
}

#[test]
fn rejects_workspace_manifest_drift_and_untracked_workspace() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    assert!(eval_ci(tmp.path()).is_eligible());

    let pkg_a = tmp.path().join("packages/pkg-a/package.json");
    let orig = fs::read_to_string(&pkg_a).unwrap();
    for unverified in ["^1.4.0", "latest", "github:demo/dep"] {
        fs::write(&pkg_a, orig.replace("^1.3.0", unverified)).unwrap();
        assert_out_of_sync(&eval_ci(tmp.path()), "packages/pkg-a");
    }
    fs::write(&pkg_a, orig.replace("^1.3.0", "1")).unwrap();
    assert!(eval_ci(tmp.path()).is_eligible());
    assert_out_of_sync(
        &eval_with_npm(tmp.path(), "12.2.3", &["install"]),
        "packages/pkg-a",
    );

    fs::write(&pkg_a, orig).unwrap();
    write_json(
        &tmp.path().join("packages/pkg-c/package.json"),
        &j(r#"{"name":"@demo/pkg-c","version":"1.0.0"}"#),
    );
    assert!(matches!(
        eval_ci(tmp.path()),
        Eligibility::Ineligible(IneligibleReason::WorkspaceOutOfSync { .. })
    ));
}

#[test]
fn typescript_root_overrides_are_verified_against_the_locked_tree() {
    assert!(eval_ci(&fixtures_dir().join("typescript")).is_eligible());
    let tmp = typescript_copy();
    let pkg = tmp.path().join("package.json");
    set_manifest_field(&pkg, "overrides", j("{}"));
    assert!(eval_ci(tmp.path()).is_eligible());

    set_manifest_field(&pkg, "overrides", j(r#"{"has-flag":"latest"}"#));
    let Eligibility::Ineligible(reason @ IneligibleReason::UnsupportedOverride { .. }) =
        eval_ci(tmp.path())
    else {
        panic!("expected unsupported override")
    };
    assert!(reason.to_string().contains("`has-flag` value `latest`"));

    set_manifest_field(&pkg, "overrides", j(r#"{"has-flag":"3.0.0"}"#));
    assert!(
        matches!(eval_ci(tmp.path()), Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { ref path, .. }) if path == "node_modules/has-flag")
    );

    set_manifest_field(&pkg, "overrides", j(r#"{"typescript":"5.0.0"}"#));
    assert!(
        matches!(eval_ci(tmp.path()), Eligibility::Ineligible(IneligibleReason::OverrideConflict { ref name, .. }) if name == "typescript")
    );
}

#[test]
fn early_npm11_preserves_structural_override_fallback() {
    let tmp = TempDir::new().unwrap();
    write_json(
        &tmp.path().join("package.json"),
        &j(
            r#"{"name":"u","version":"1.0.0","dependencies":{"pkg-a":"^1.0.0","pkg-b":"^1.0.0"},"overrides":{"pkg-a":"^1.0.0","pkg-b":"^1.0.0"}}"#,
        ),
    );
    write_json(
        &tmp.path().join("package-lock.json"),
        &json!({
            "name": "u", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": j(r#"{"name":"u","version":"1.0.0","dependencies":{"pkg-a":"^1.0.0","pkg-b":"^1.0.0"}}"#),
                "node_modules/pkg-a": reg_entry_extra("pkg-a", "1.0.0", j(r#"{"dependencies":{"shared-pkg":"^1.0.0"}}"#)),
                "node_modules/pkg-b": reg_entry_extra("pkg-b", "1.0.0", j(r#"{"dependencies":{"shared-pkg":"^1.0.0"}}"#)),
                "node_modules/shared-pkg": reg_entry_extra("shared-pkg", "1.0.0", j(r#"{"dependencies":{"leaf-pkg":"^1.0.0"}}"#)),
                "node_modules/leaf-pkg": reg_entry("leaf-pkg", "1.0.0"),
            }
        }),
    );
    let eval = |rt: &NpmRuntime| eval_dir_rt(tmp.path(), &["ci"], darwin(), &empty_env(), Some(rt));

    for (ver, frag) in [
        ("11.2.0", "unrelated overrides `pkg-a` and `pkg-b`"),
        ("11.6.2", "unrelated overrides `pkg-a` and `pkg-b`"),
        ("11.6.3", "npm 11.6.3"),
    ] {
        assert!(
            matches!(eval(&npm_runtime_with_version(ver).1), Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { ref detail }) if detail.contains(frag)),
            "npm {ver}"
        );
    }
    assert!(matches!(
        eval(&no_npm_runtime()),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { .. })
    ));
    for ver in ["10.9.11", "11.1.0", "11.6.4", "12.2.3"] {
        assert!(
            eval(&npm_runtime_with_version(ver).1).is_eligible(),
            "npm {ver}"
        );
    }

    let (_d, rt_probe) = npm_runtime_with_version("11.6.4");
    let lib = rt_probe.npm_dir.join("node_modules/@npmcli/arborist/lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("edge.js"), "} else if (this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {").unwrap();
    fs::write(
        lib.join("override-set.js"),
        "static haveConflictingRules (first, second) { return false }",
    )
    .unwrap();
    assert!(
        matches!(eval(&rt_probe), Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { ref detail }) if detail.contains("npm 11.6.3"))
    );
}

#[test]
fn a_folder_only_an_override_names_is_linked() {
    let tmp = TempDir::new().unwrap();
    let part = json!({"name": "part", "version": "1.0.0"});
    write_json(&tmp.path().join("stubs/part/package.json"), &part);
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {"host": "1.0.0"}});
    let packages = json!({
        "": root,
        "node_modules/host": reg_entry_extra("host", "1.0.0", json!({"dependencies": {"part": "^1.0.0"}})),
        "node_modules/part": {"resolved": "stubs/part", "link": true},
        "stubs/part": {"version": "1.0.0"},
    });
    write_json(
        &tmp.path().join("package-lock.json"),
        &json!({"name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    let is_eligible = |folder: &str, env: &[(&str, &str)]| {
        let mut manifest = root.clone();
        manifest["overrides"] = json!({"part": folder});
        write_json(&tmp.path().join("package.json"), &manifest);
        let runtime = npm_runtime_with_version("11.21.3").1;
        eval_dir_rt(tmp.path(), &["ci"], darwin(), &env_map(env), Some(&runtime)).is_eligible()
    };
    assert!(is_eligible("file:stubs/part", &[]));
    assert!(!is_eligible("file:stubs/other", &[]));
    for mode in ["root", "none"] {
        let env = [("npm_config_allow_directory", mode)];
        assert!(!is_eligible("file:stubs/part", &env), "{mode}");
    }
}

#[test]
fn unsupported_workspace_glob_syntax_falls_back() {
    for pattern in [
        "packages/@(pkg-a|pkg-b)",
        "packages/!(pkg-c)",
        "packages/+(pkg-a)",
        "packages/pkg-{1..3}",
        "packages/[[:alpha:]]*",
    ] {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
        set_manifest_field(
            &tmp.path().join("package.json"),
            "workspaces",
            json!([pattern]),
        );
        assert_eq!(
            eval_ci(tmp.path()),
            Eligibility::Ineligible(IneligibleReason::UnsupportedWorkspacePattern {
                pattern: pattern.to_owned()
            })
        );
    }
}

#[test]
fn workspace_wildcards_skip_dot_directories_like_npm() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    write_json(
        &tmp.path().join("packages/.hidden/package.json"),
        &j(r#"{"name":"@demo/hidden","version":"1.0.0"}"#),
    );
    monorepo_plan_paths(tmp.path(), &empty_env(), &no_npm_runtime());
}

#[test]
fn global_config_follows_prefix_builtin_and_node_location() {
    let project = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), project.path());
    let baseline = monorepo_plan_paths(project.path(), &empty_env(), &no_npm_runtime());
    assert!(baseline.contains("node_modules/shared-tool"));

    let omit_dev = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("npmrc"), "omit=dev\n").unwrap();
    };
    let prefix = TempDir::new().unwrap();
    omit_dev(&prefix.path().join("etc"));
    for key in ["NPM_CONFIG_PREFIX", "PREFIX"] {
        assert!(
            !monorepo_plan_paths(
                project.path(),
                &env_map(&[(key, &prefix.path().display().to_string())]),
                &no_npm_runtime()
            )
            .contains("node_modules/shared-tool")
        );
    }

    let install = TempDir::new().unwrap();
    omit_dev(&install.path().join("etc"));
    let rt_node = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir: install.path().join("lib/node_modules/npm"),
        node_version: Some("v22.0.0".to_owned()),
    };
    assert!(
        !monorepo_plan_paths(project.path(), &empty_env(), &rt_node)
            .contains("node_modules/shared-tool")
    );

    let npm_install = TempDir::new().unwrap();
    omit_dev(&npm_install.path().join("lib/node_modules/npm"));
    let rt_builtin = NpmRuntime {
        node_exec_path: npm_install.path().join("bin/node"),
        npm_dir: npm_install.path().join("lib/node_modules/npm"),
        node_version: Some("v22.0.0".to_owned()),
    };
    assert!(
        !monorepo_plan_paths(project.path(), &empty_env(), &rt_builtin)
            .contains("node_modules/shared-tool")
    );
    fs::write(project.path().join(".npmrc"), "omit=\n").unwrap();
    assert_eq!(
        monorepo_plan_paths(project.path(), &empty_env(), &rt_builtin),
        baseline
    );
}

#[test]
fn manifest_extension_state_falls_back_by_npm_version() {
    type Setup = fn(&Path);
    let cases: [(&str, Setup, bool, &str); 9] = [
        (
            "root packageExtensions",
            |d| set_manifest_field(&d.join("package.json"), "packageExtensions", j("{}")),
            false,
            "declares `packageExtensions`",
        ),
        (
            "null packageExtensions",
            |d| set_manifest_field(&d.join("package.json"), "packageExtensions", Value::Null),
            false,
            "declares `packageExtensions`",
        ),
        (
            "root .npm-extension.mjs",
            |d| fs::write(d.join(".npm-extension.mjs"), "export {}\n").unwrap(),
            false,
            "`.npm-extension.mjs` is present at the project root",
        ),
        (
            "ws .npm-extension.cjs",
            |d| fs::write(d.join("packages/pkg-b/.npm-extension.cjs"), "\n").unwrap(),
            false,
            "`.npm-extension.cjs` is present in workspace `packages/pkg-b`",
        ),
        (
            "project extension-file",
            |d| fs::write(d.join(".npmrc"), "extension-file=tools/ext.cjs\n").unwrap(),
            false,
            "`extension-file` is set to `tools/ext.cjs` in project config",
        ),
        (
            "lock packageExtensionsHash",
            |d| {
                set_lock_entry_field(
                    &d.join("package-lock.json"),
                    "",
                    "packageExtensionsHash",
                    json!("sha512-AAAA"),
                )
            },
            true,
            "records `packageExtensionsHash`",
        ),
        (
            "lock npmExtensionHash",
            |d| {
                set_lock_entry_field(
                    &d.join("package-lock.json"),
                    "",
                    "npmExtensionHash",
                    Value::Null,
                )
            },
            true,
            "records `npmExtensionHash`",
        ),
        (
            "lock packageExtensionsApplied",
            |d| {
                set_lock_entry_field(
                    &d.join("package-lock.json"),
                    "node_modules/left-pad",
                    "packageExtensionsApplied",
                    j(r#"{"selector":"left-pad"}"#),
                )
            },
            true,
            "records `packageExtensionsApplied`",
        ),
        (
            "lock npmExtensionApplied",
            |d| {
                set_lock_entry_field(
                    &d.join("package-lock.json"),
                    "packages/pkg-b/node_modules/left-pad",
                    "npmExtensionApplied",
                    j(r#"{"dependencies":["ms"]}"#),
                )
            },
            true,
            "records `npmExtensionApplied`",
        ),
    ];

    let npm11 = npm_runtime_with_version("11.21.3");
    let npm12 = npm_runtime_with_version("12.2.3");
    let eval = |d: &Path, rt: &NpmRuntime, env: &BTreeMap<String, String>| {
        eval_dir_rt(d, &["ci"], darwin(), env, Some(rt))
    };
    let user_rc = TempDir::new().unwrap();
    fs::write(user_rc.path().join("npmrc"), "extension-file=ext.mjs\n").unwrap();
    let user_env = env_map(&[(
        "npm_config_userconfig",
        &user_rc.path().join("npmrc").display().to_string(),
    )]);

    for (name, rt, reads_ext) in [
        ("npm 11", &npm11.1, false),
        ("npm 12", &npm12.1, true),
        ("unknown", &no_npm_runtime(), true),
    ] {
        let pristine = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), pristine.path());
        assert!(
            eval(pristine.path(), rt, &empty_env()).is_eligible(),
            "{name}"
        );
        for (case, setup, on_every, frag) in cases {
            let tmp = TempDir::new().unwrap();
            copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
            setup(tmp.path());
            let dec = eval(tmp.path(), rt, &empty_env());
            if reads_ext || on_every {
                assert!(
                    manifest_extension_detail(&dec).unwrap().contains(frag),
                    "{name} {case}"
                );
            } else {
                assert!(dec.is_eligible(), "{name} {case}: {dec:?}");
            }
        }
        assert_eq!(
            manifest_extension_detail(&eval(
                pristine.path(),
                rt,
                &env_map(&[("npm_config_extension_file", "null")])
            ))
            .is_some(),
            reads_ext
        );
        assert_eq!(
            manifest_extension_detail(&eval(pristine.path(), rt, &user_env)).is_some(),
            reads_ext
        );
        fs::write(pristine.path().join(".npmrc"), "extension-file=null\n").unwrap();
        assert!(eval(pristine.path(), rt, &user_env).is_eligible());
        assert_unsupported_flag(&eval_dir_rt(
            pristine.path(),
            &["ci", "--extension-file=ext.mjs"],
            darwin(),
            &empty_env(),
            Some(rt),
        ));
    }

    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    fs::write(tmp.path().join(".npm-extension.mjs"), "export {}\n").unwrap();
    fs::write(
        tmp.path().join(".npmrc"),
        "ignore-extension=true\nignore-scripts=true\n",
    )
    .unwrap();
    assert!(manifest_extension_detail(&eval(tmp.path(), &npm12.1, &empty_env())).is_some());

    let backport = npm_runtime_with_version("11.99.0");
    let lib = backport.1.npm_dir.join("node_modules/@npmcli/arborist/lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("package-extensions.js"), "").unwrap();
    assert!(manifest_extension_detail(&eval(tmp.path(), &backport.1, &empty_env())).is_some());

    #[cfg(unix)]
    {
        let sym = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), sym.path());
        std::os::unix::fs::symlink("missing.mjs", sym.path().join(".npm-extension.mjs")).unwrap();
        assert!(manifest_extension_detail(&eval(sym.path(), &npm12.1, &empty_env())).is_some());
    }
}

#[test]
fn root_shrinkwrap_is_read_only_before_npm_12() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    let lp = tmp.path().join("package-lock.json");
    fs::copy(&lp, tmp.path().join("npm-shrinkwrap.json")).unwrap();
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(&lp).unwrap()).unwrap();
    lock["lockfileVersion"] = json!(4);
    write_json(&lp, &lock);

    let env = env_map(&[("NPM_REFLINK_UNTESTED_NPM", "1")]);
    let eval = |rt: &NpmRuntime| eval_dir_rt(tmp.path(), &["ci"], darwin(), &env, Some(rt));
    for ver in ["10.9.11", "11.21.3"] {
        assert!(eval(&npm_runtime_with_version(ver).1).is_eligible());
    }
    for ver in ["12.2.3", "13.0.0-pre.0"] {
        assert!(matches!(
            eval(&npm_runtime_with_version(ver).1),
            Eligibility::Ineligible(IneligibleReason::UnsupportedLockfileVersion { .. })
        ));
    }
    assert!(
        matches!(eval(&no_npm_runtime()), Eligibility::Ineligible(IneligibleReason::InvalidLockfile { ref detail }) if detail.contains("`npm-shrinkwrap.json` is present"))
    );

    lock["lockfileVersion"] = json!(3);
    write_json(&lp, &lock);
    set_lock_entry_field(&lp, "", "npmExtensionHash", json!("sha512-AAAA"));
    assert!(manifest_extension_detail(&eval(&npm_runtime_with_version("12.2.3").1)).is_some());
    assert!(eval(&npm_runtime_with_version("11.21.3").1).is_eligible());
}
