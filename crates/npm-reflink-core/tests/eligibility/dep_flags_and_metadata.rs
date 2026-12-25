use super::*;

fn write_dev_flag_project(dir: &Path, is_odd_spec: &str, root_extra: Value) -> String {
    let mut root = j(
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#,
    );
    root.as_object_mut()
        .unwrap()
        .extend(root_extra.as_object().unwrap().clone());
    write_json(&dir.join("package.json"), &root);
    write_json(
        &dir.join("packages/a/package.json"),
        &json!({"name": "a", "version": "1.0.0", "dependencies": {"kind-of": "6.0.3"}, "devDependencies": {"is-odd": is_odd_spec, "kind-of": "6.0.3"}}),
    );
    let lock = json!({
        "lockfileVersion": 3, "name": "root",
        "packages": {
            "": j(r#"{"dependencies":{"is-number":"7.0.0"},"name":"root","version":"1.0.0","workspaces":["packages/a"]}"#),
            "node_modules/a": j(r#"{"link":true,"resolved":"packages/a"}"#),
            "node_modules/is-number": reg_entry("is-number", "7.0.0"),
            "packages/a": {"dependencies": {"kind-of": "6.0.3"}, "devDependencies": {"is-odd": is_odd_spec, "kind-of": "6.0.3"}, "version": "1.0.0"},
            "packages/a/node_modules/is-buffer": reg_entry("is-buffer", "1.1.6"),
            "packages/a/node_modules/is-odd": reg_entry_extra("is-odd", "3.0.1", j(r#"{"dev":true}"#)),
            "packages/a/node_modules/kind-of": reg_entry_extra("kind-of", "6.0.3", j(r#"{"dependencies":{"is-buffer":"^1.1.5"}}"#)),
        },
        "requires": true, "version": "1.0.0"
    });
    let text = format!("{}\n", serde_json::to_string_pretty(&lock).unwrap());
    fs::write(dir.join("package-lock.json"), &text).unwrap();
    text
}

const DEV_BY_NPM: [&str; 2] = [
    "packages/a/node_modules/is-buffer",
    "packages/a/node_modules/kind-of",
];

#[test]
fn npm_ci_takes_the_dependency_flags_npm_computes_from_npm_11_11_1() {
    let dir = TempDir::new().unwrap();
    let text = write_dev_flag_project(dir.path(), "3.0.1", j("{}"));
    let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();

    for ver in ["11.11.1", "12.2.3"] {
        let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), ver, &["ci"]) else {
            panic!("npm {ver}")
        };
        let hidden: Value =
            serde_json::from_str(&format_hidden_lockfile(&text, &plan, &manifests).unwrap())
                .unwrap();
        for loc in DEV_BY_NPM {
            let n = plan.nodes.iter().find(|n| n.path == loc).unwrap();
            assert!(
                n.dev && !n.optional && !n.peer && hidden["packages"][loc]["dev"] == json!(true)
            );
        }
        assert_eq!(
            hidden["packages"]["node_modules/is-number"].get("dev"),
            None
        );
        let paths = planned_paths(&eval_with_npm(dir.path(), ver, &["ci", "--omit=dev"]));
        assert!(
            DEV_BY_NPM.iter().all(|l| !paths.contains(*l))
                && paths.contains("node_modules/is-number")
        );
    }

    let Eligibility::Eligible(old) = eval_with_npm(dir.path(), "10.9.11", &["ci", "--omit=dev"])
    else {
        panic!("npm 10")
    };
    assert!(
        DEV_BY_NPM
            .iter()
            .all(|l| !old.nodes.iter().find(|n| n.path == *l).unwrap().dev)
    );
    assert!(
        matches!(eval_dir_rt(dir.path(), &["ci"], linux_glibc(), &empty_env(), Some(&no_npm_runtime())), Eligibility::Ineligible(IneligibleReason::DependencyFlags { ref path, .. }) if path == DEV_BY_NPM[0])
    );

    let (_d, rt) = npm_runtime_with_version("12.2.3");
    for resolved_lockfile in [None, Some(Arc::from(text.as_str()))] {
        let resolved = resolved_lockfile.is_some();
        let dirs = IntegrityDirs {
            resolved_lockfile,
            ..IntegrityDirs::default()
        };
        let ev = evaluate_dir_with_integrity_dirs(
            dir.path(),
            None,
            &owned_args(&["install"]),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&rt),
            &dirs,
        );
        let Eligibility::Eligible(plan) = ev.decision else {
            panic!("{:?}", ev.decision)
        };
        if resolved {
            assert!(plan.lockfile_save.is_none());
            continue;
        }
        let saved = j(&plan.lockfile_save.as_ref().unwrap().contents);
        let mut expected = j(&text);
        for loc in DEV_BY_NPM {
            expected["packages"][loc]["dev"] = json!(true);
        }
        assert_eq!(saved, expected);
        assert_eq!(plan.noop_lockfile_save, plan.lockfile_save);
    }
}

#[test]
fn an_invalid_workspace_edge_sends_the_install_to_npm() {
    let dir = TempDir::new().unwrap();
    write_dev_flag_project(dir.path(), "^2.0.0", j("{}"));
    for ver in ["10.9.11", "12.2.3"] {
        assert_out_of_sync(&eval_with_npm(dir.path(), ver, &["ci"]), "packages/a");
        let (_d, rt) = npm_runtime_with_version(ver);
        for argv in [&["ci"][..], &["ci", "--omit=dev"], &["install"]] {
            assert!(
                evaluate_dir_with_integrity_dirs(
                    dir.path(),
                    None,
                    &owned_args(argv),
                    linux_glibc(),
                    &empty_env(),
                    None,
                    Some(&rt),
                    &IntegrityDirs::default()
                )
                .resolvable
            );
        }
    }

    for overrides in [
        r#"{"is-odd":"3.0.1"}"#,
        r#"{"is-odd@^2":"3.0.1"}"#,
        r#"{"is-odd":"npm:is-odd@^3.0.0"}"#,
    ] {
        let d = TempDir::new().unwrap();
        write_dev_flag_project(d.path(), "^2.0.0", json!({"overrides": j(overrides)}));
        for command in ["ci", "install"] {
            assert!(eval_with_npm(d.path(), "12.2.3", &[command]).is_eligible());
        }
    }

    for overrides in [
        r#"{"is-odd@^3":"3.0.1"}"#,
        r#"{"kind-of":{"is-odd":"3.0.1"}}"#,
    ] {
        let d = TempDir::new().unwrap();
        write_dev_flag_project(d.path(), "^2.0.0", json!({"overrides": j(overrides)}));
        let mut resolved: Value =
            serde_json::from_str(&fs::read_to_string(d.path().join("package-lock.json")).unwrap())
                .unwrap();
        resolved["packages"]["packages/a/node_modules/is-odd"] =
            reg_entry_extra("is-odd", "2.0.0", j(r#"{"dev":true}"#));
        let resolved_s = resolved.to_string();
        let (_rt_d, rt) = npm_runtime_with_version("12.2.3");
        let ev = evaluate_dir_with_integrity_dirs(
            d.path(),
            None,
            &owned_args(&["ci"]),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&rt),
            &IntegrityDirs::default(),
        );
        assert!(
            matches!(
                ev.decision,
                Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
            ) && ev.resolvable
        );
        assert!(
            evaluate_dir_with_integrity_dirs(
                d.path(),
                None,
                &owned_args(&["ci"]),
                linux_glibc(),
                &empty_env(),
                None,
                Some(&rt),
                &IntegrityDirs {
                    resolved_lockfile: Some(Arc::from(resolved_s.as_str())),
                    ..IntegrityDirs::default()
                }
            )
            .decision
            .is_eligible()
        );
    }
}

#[test]
fn an_invalid_transitive_peer_goes_to_npm_resolver() {
    for (peer_spec, lib_ver, accepted) in [
        ("^2.0.0", "1.0.0", false),
        ("^02.0.0", "1.0.0", false),
        ("^2.0.0beta", "2.0.0", false),
        ("^02.0.0", "2.0.0", true),
    ] {
        let dir = TempDir::new().unwrap();
        let deps = json!({"lib": lib_ver, "mid": "1.0.0"});
        write_json(
            &dir.path().join("package.json"),
            &json!({"name": "root", "version": "1.0.0", "dependencies": deps}),
        );
        let lock = json!({
            "lockfileVersion": 3, "name": "root", "requires": true, "version": "1.0.0",
            "packages": {
                "": {"name": "root", "version": "1.0.0", "dependencies": deps},
                "node_modules/host": reg_entry_extra("host", "1.0.0", json!({"peerDependencies": {"lib": peer_spec}})),
                "node_modules/lib": reg_entry("lib", lib_ver),
                "node_modules/mid": reg_entry_extra("mid", "1.0.0", j(r#"{"dependencies":{"host":"1.0.0"}}"#)),
            }
        }).to_string();
        fs::write(dir.path().join("package-lock.json"), &lock).unwrap();
        let (_d, rt) = npm_runtime_with_version("12.2.3");
        for cmd in ["ci", "install"] {
            let eval = |argv: &[&str], resolved: Option<&str>| {
                evaluate_dir_with_integrity_dirs(
                    dir.path(),
                    None,
                    &owned_args(argv),
                    linux_glibc(),
                    &empty_env(),
                    None,
                    Some(&rt),
                    &IntegrityDirs {
                        resolved_lockfile: resolved.map(Arc::from),
                        ..IntegrityDirs::default()
                    },
                )
            };
            let ev = eval(&[cmd], None);
            if accepted {
                assert!(ev.decision.is_eligible(), "{cmd} {peer_spec}: {ev:?}");
                continue;
            }
            assert_out_of_sync(&ev.decision, "node_modules/host");
            assert!(ev.resolvable);
            assert!(eval(&[cmd], Some(&lock)).decision.is_eligible());
            assert!(
                eval(&[cmd, "--legacy-peer-deps"], None)
                    .decision
                    .is_eligible()
            );
        }
    }
}

#[test]
fn an_unsupported_override_is_not_also_reported_as_an_invalid_dependency() {
    let dir = TempDir::new().unwrap();
    let deps = json!({"mid": "1.0.0"});
    write_json(
        &dir.path().join("package.json"),
        &json!({"name": "root", "version": "1.0.0", "dependencies": deps, "overrides": {"leaf": "github:owner/leaf"}}),
    );
    write_json(
        &dir.path().join("package-lock.json"),
        &json!({
            "lockfileVersion": 3, "name": "root", "requires": true, "version": "1.0.0",
            "packages": {
                "": {"name": "root", "version": "1.0.0", "dependencies": deps},
                "node_modules/leaf": reg_entry("leaf", "2.0.0"),
                "node_modules/mid": reg_entry_extra("mid", "1.0.0", j(r#"{"dependencies":{"leaf":"^1.0.0"}}"#)),
            }
        }),
    );
    let (_install, rt) = npm_runtime_with_version("12.2.3");
    let reasons = eval_all(dir.path(), &["ci"], Some(&rt));
    assert!(
        matches!(&reasons[..], [IneligibleReason::UnsupportedOverride { .. }]),
        "{reasons:?}"
    );
}

#[test]
fn a_missing_dependency_goes_to_npm_when_the_running_npm_adds_it() {
    let checks_valid_edges = "if (!edge.valid) {";
    let checks_targets = "if ((!edge.to && edge.type !== 'peerOptional') || !edge.valid) {";
    let missing = [
        ("dependencies", json!({"dependencies": {"leaf": "1.0.0"}})),
        (
            "optionalDependencies",
            json!({"optionalDependencies": {"leaf": "1.0.0"}}),
        ),
        (
            "optional peerDependencies",
            json!({"peerDependencies": {"leaf": "1.0.0"}, "peerDependenciesMeta": {"leaf": {"optional": true}}}),
        ),
    ];
    for (npm, init_tree, adds_optional) in [
        ("10.8.0", None, false),
        ("11.6.1", None, false),
        ("11.6.2", None, true),
        ("12.2.3", None, true),
        ("11.6.1", Some(checks_targets), true),
        ("12.2.3", Some(checks_valid_edges), false),
    ] {
        let (_install, rt) = npm_runtime_with_version(npm);
        if let Some(condition) = init_tree {
            let arborist = rt
                .npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist");
            fs::create_dir_all(&arborist).unwrap();
            fs::write(
                arborist.join("build-ideal-tree.js"),
                format!(
                    "  async #initTree () {{\n    {condition}\n    }}\n  }}\n\n  \
                     #problemEdges (node) {{\n    if (!edge.to) {{\n    }}\n  }}\n"
                ),
            )
            .unwrap();
        }
        for (kind, fields) in &missing {
            let dir = TempDir::new().unwrap();
            let root =
                json!({"name": "root", "version": "1.0.0", "dependencies": {"mid": "1.0.0"}});
            write_json(&dir.path().join("package.json"), &root);
            write_json(
                &dir.path().join("package-lock.json"),
                &json!({
                    "lockfileVersion": 3, "name": "root", "requires": true, "version": "1.0.0",
                    "packages": {
                        "": root,
                        "node_modules/host": reg_entry_extra("host", "1.0.0", fields.clone()),
                        "node_modules/mid": reg_entry_extra("mid", "1.0.0", j(r#"{"dependencies":{"host":"1.0.0"}}"#)),
                    }
                }),
            );
            let adds = match *kind {
                "dependencies" => true,
                "optionalDependencies" => adds_optional,
                _ => false,
            };
            for argv in [
                &["ci"][..],
                &["install"],
                &["ci", "--omit=optional"],
                &["ci", "--legacy-peer-deps"],
            ] {
                let decision =
                    eval_dir_rt(dir.path(), argv, linux_glibc(), &empty_env(), Some(&rt));
                let case = format!("npm {npm} {init_tree:?}, {kind}, {argv:?}: {decision:?}");
                if adds {
                    assert!(
                        matches!(
                            &decision,
                            Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, .. })
                                if path == "node_modules/host"
                        ),
                        "{case}"
                    );
                } else {
                    assert!(decision.is_eligible(), "{case}");
                }
            }
        }
    }
}

#[test]
fn an_invalid_optional_peer_of_the_root_is_a_problem_unless_npm_ci_skips_it() {
    let root = j(
        r#"{"name":"root","version":"1.0.0","dependencies":{"kind-of":"6.0.3"},"peerDependencies":{"is-number":"^6.0.0"},"peerDependenciesMeta":{"is-number":{"optional":true}}}"#,
    );
    let pkgs = json!({
        "node_modules/is-number": reg_entry("is-number", "7.0.0"),
        "node_modules/kind-of": reg_entry_extra("kind-of", "6.0.3", j(r#"{"dependencies":{"is-number":"^7.0.0"}}"#)),
    });
    let eval = |skips: bool, cmd: &str| {
        let cfg = NpmConfig::new(linux_glibc())
            .with_npm_version("11.21.3")
            .with_ci_prunes_extraneous(true)
            .with_ci_skips_invalid_peer_optional(skips);
        eval_lock(cmd, &[], &cfg, &root, pkgs.clone())
    };
    assert!(eval(true, "ci").is_eligible());
    assert_out_of_sync(&eval(false, "ci"), "");
    assert_out_of_sync(&eval(true, "install"), "");
}

#[test]
fn root_and_workspace_metadata_come_from_package_json() {
    const LOCK: &str = "{\n  \"name\": \"meta-app\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"meta-app\",\n      \"version\": \"1.0.0\",\n      \"workspaces\": [\n        \"packages/*\"\n      ]\n    },\n    \"node_modules/workspace-a\": {\n      \"resolved\": \"packages/a\",\n      \"link\": true\n    },\n    \"packages/a\": {\n      \"name\": \"workspace-a\",\n      \"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n      \"funding\": {\n        \"url\": \"https://f.example\"\n      }\n    }\n  }\n}\n";
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("packages/a")).unwrap();
    fs::write(dir.path().join("package-lock.json"), LOCK).unwrap();
    let write = |root_extra: &str, ws: &str| {
        fs::write(
            dir.path().join("package.json"),
            format!(
                r#"{{"name":"meta-app","version":"1.0.0"{root_extra},"workspaces":["packages/*"]}}"#
            ),
        )
        .unwrap();
        fs::write(
            dir.path().join("packages/a/package.json"),
            format!(r#"{{"name":"workspace-a","version":"1.0.0"{ws}}}"#),
        )
        .unwrap();
    };
    let hidden = |plan: &Plan| -> Value {
        let m = ProjectManifests::load_from_dir(dir.path()).unwrap();
        serde_json::from_str::<Value>(&format_hidden_lockfile(LOCK, plan, &m).unwrap()).unwrap()["packages"]["packages/a"].clone()
    };

    write(
        "",
        r#","license":{"type":"MIT","url":"https://l.example"},"funding":"https://f.example""#,
    );
    assert!(
        matches!(eval_with_npm(dir.path(), "11.21.3", &["install"]), Eligibility::Eligible(p) if p.lockfile_save.is_none() && p.noop_lockfile_save.is_none())
    );

    write(
        r#","license":"MIT""#,
        r#","license":"ISC","engines":{"node":">=18"}"#,
    );
    let new_entry =
        j(r#"{"name":"workspace-a","version":"1.0.0","license":"ISC","engines":{"node":">=18"}}"#);
    let Eligibility::Eligible(ci_plan) = eval_with_npm(dir.path(), "11.21.3", &["ci"]) else {
        panic!("ci")
    };
    assert!(hidden(&ci_plan) == new_entry && ci_plan.lockfile_save.is_none());
    let Eligibility::Eligible(inst) = eval_with_npm(dir.path(), "11.21.3", &["install"]) else {
        panic!("install")
    };
    assert_eq!(hidden(&inst), new_entry);
    let save = inst.lockfile_save.unwrap().contents;
    assert!(save.contains(r#""license": "MIT""#) && save.contains(r#""license": "ISC""#));

    let bin = dir.path().join("packages/a/bin");
    fs::create_dir_all(bin.join("sub")).unwrap();
    fs::create_dir_all(bin.join(".cache")).unwrap();
    for file in ["tool.js", "sub/deep.js", "a:b", ".hidden", ".cache/x.js"] {
        fs::write(bin.join(file), "").unwrap();
    }
    write(
        "",
        r#","license":"MIT","directories":{"bin":"./bin"},"funding":{"url":"https://f.example"}"#,
    );
    let Eligibility::Eligible(p10) = eval_with_npm(dir.path(), "10.9.4", &["ci"]) else {
        panic!("npm 10")
    };
    assert_eq!(
        hidden(&p10)["bin"],
        j(r#"{"a:b":"bin/a:b","tool.js":"bin/tool.js","deep.js":"bin/sub/deep.js"}"#)
    );
    let Eligibility::Eligible(p11) = eval_with_npm(dir.path(), "11.21.3", &["install"]) else {
        panic!("npm 11")
    };
    assert_eq!(
        hidden(&p11)["bin"],
        j(
            r#"{"a:b":"bin/a/b","tool.js":"bin/tool.js","sub":"bin/sub","deep.js":"bin/sub/deep.js"}"#
        )
    );
    assert!(p11.lockfile_save.is_some());

    write(
        "",
        r#","license":"ISC","directories":{"bin":"./bin"},"funding":{"url":"https://f.example"}"#,
    );
    fs::write(bin.join("sub/tool.js"), "").unwrap();
    assert!(
        matches!(eval_with_npm(dir.path(), "11.21.3", &["ci"]), Eligibility::Ineligible(IneligibleReason::TopEntryRewrite { ref path, .. }) if path == "packages/a")
    );
    write("", r#","directories":{"bin":5}"#);
    assert!(eval_with_npm(dir.path(), "10.9.4", &["ci"]).is_eligible());
    assert!(
        matches!(eval_with_npm(dir.path(), "11.21.3", &["ci"]), Eligibility::Ineligible(IneligibleReason::TopEntryRewrite { ref path, .. }) if path == "packages/a")
    );
}

#[test]
fn script_policy_keys_follow_npm_version() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_json(
        &project.path().join("package.json"),
        &j(r#"{"name":"app","version":"1.0.0","dependencies":{"dep":"1.0.0"}}"#),
    );
    write_json(
        &project.path().join("package-lock.json"),
        &json!({
            "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {"": j(r#"{"name":"app","version":"1.0.0","dependencies":{"dep":"1.0.0"}}"#), "node_modules/dep": reg_entry_extra("dep", "1.0.0", j(r#"{"hasInstallScript":true}"#))}
        }),
    );
    let reasons_for =
        |npm: &str, rc: &str, env_vars: &[(&str, &str)], argv: &[&str]| -> Vec<String> {
            let (_d, rt) = npm_runtime_with_version(npm);
            let major = npm.split('.').next().and_then(|m| m.parse().ok());
            fs::write(project.path().join(".npmrc"), rc).unwrap();
            let mut env = env_map(env_vars);
            env.insert(
                "npm_config_globalconfig".to_owned(),
                home.path().join("g").display().to_string(),
            );
            all_reasons(&fast_path_opts(
                project.path().to_path_buf(),
                major,
                argv,
                env,
                home.path().to_path_buf(),
                rt,
            ))
            .iter()
            .map(ToString::to_string)
            .collect()
        };

    for npm in ["10.9.11", "11.1.0"] {
        assert!(
            reasons_for(
                npm,
                "strict-allow-scripts=true\nallow-scripts-pin=true\n",
                &[("npm_config_allow_scripts", "dep")],
                &["ci", "--strict-allow-scripts=maybe"]
            )
            .is_empty()
        );
        assert!(
            reasons_for(npm, "", &[], &["ci", "--allow-scripts", "dep"])
                .iter()
                .any(|r| r.contains("positional"))
        );
    }
    for npm in ["11.16.0", "12.0.0"] {
        let strict = reasons_for(npm, "strict-allow-scripts=true\n", &[], &["ci"]);
        assert!(strict.len() == 1 && strict[0].contains("(`strict-allow-scripts`)"));
        let allow_cli = reasons_for(npm, "", &[], &["ci", "--allow-scripts", "dep"]);
        assert!(allow_cli.len() == 2 && allow_cli[1].contains("`allow-scripts-cli`"));
        assert!(
            reasons_for(
                npm,
                "",
                &[("npm_config_allow_scripts_pending", "true")],
                &["ci"]
            )[0]
            .contains("requires npm script policy handling")
        );
        assert_eq!(
            reasons_for(npm, "", &[], &["ci", "--cache", "--strict-allow-scripts"]).len(),
            1
        );
        assert_eq!(
            reasons_for(
                npm,
                "strict-allow-scripts=true\n",
                &[],
                &["ci", "--cache", "/y", "--no-ignore-scripts", "false"]
            )
            .len(),
            1
        );
    }

    let unp = TempDir::new().unwrap();
    write_json(
        &unp.path().join("package.json"),
        &j(
            r#"{"name":"app","version":"1.0.0","dependencies":{"a-missing":"1.0.0","b-planned":"1.0.0"}}"#,
        ),
    );
    write_json(
        &unp.path().join("package-lock.json"),
        &json!({
            "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": j(r#"{"name":"app","version":"1.0.0","dependencies":{"a-missing":"1.0.0","b-planned":"1.0.0"}}"#),
                "node_modules/a-missing": j(r#"{"version":"1.0.0","resolved":"https://registry.npmjs.org/a-missing/-/a-missing-1.0.0.tgz","hasInstallScript":true}"#),
                "node_modules/b-planned": reg_entry_extra("b-planned", "1.0.0", j(r#"{"hasInstallScript":true}"#)),
            }
        }),
    );
    let (_d, rt) = npm_runtime_with_version("11.20.0");
    let got = all_reasons(&fast_path_opts(
        unp.path().to_path_buf(),
        Some(11),
        &["ci", "--strict-allow-scripts"],
        env_map(&[(
            "npm_config_globalconfig",
            &home.path().join("g").display().to_string(),
        )]),
        home.path().to_path_buf(),
        rt,
    ));
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(
        matches!(&got[0], IneligibleReason::MissingIntegrity { path, .. } if path == "node_modules/a-missing")
    );
    assert!(
        matches!(&got[1], IneligibleReason::ScriptPolicy { path: Some(p), .. } if p == "node_modules/a-missing")
    );
    assert!(
        matches!(&got[2], IneligibleReason::ScriptPolicy { path: Some(p), .. } if p == "node_modules/b-planned")
    );
}
