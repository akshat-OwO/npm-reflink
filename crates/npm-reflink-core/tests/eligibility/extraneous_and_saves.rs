use super::*;

const EXTRANEOUS_LOCS: [&str; 2] = [
    "node_modules/is-number/node_modules/is-odd",
    "packages/a/node_modules/is-even",
];
const ORPHAN_LOC: &str = "packages/a/node_modules/@t/dom/node_modules/ansi-styles";

fn write_extraneous_project(dir: &Path, extra_npmrc: &str) -> String {
    write_json(
        &dir.join("package.json"),
        &j(
            r#"{"name":"root","version":"1.0.0","workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#,
        ),
    );
    write_json(
        &dir.join("packages/a/package.json"),
        &j(r#"{"name":"a","version":"1.0.0","dependencies":{"kind-of":"6.0.3"}}"#),
    );
    fs::write(dir.join(".npmrc"), extra_npmrc).unwrap();
    let lock = json!({
        "lockfileVersion": 3, "name": "root",
        "packages": {
            "": j(r#"{"dependencies":{"is-number":"7.0.0"},"name":"root","version":"1.0.0","workspaces":["packages/a"]}"#),
            "node_modules/a": j(r#"{"link":true,"resolved":"packages/a"}"#),
            "node_modules/is-number": reg_entry("is-number", "7.0.0"),
            "node_modules/is-number/node_modules/is-odd": extraneous_entry("is-odd", "3.0.1"),
            "node_modules/kind-of": reg_entry("kind-of", "6.0.3"),
            "packages/a": j(r#"{"dependencies":{"kind-of":"6.0.3"},"version":"1.0.0"}"#),
            "packages/a/node_modules/@t/dom/node_modules/ansi-styles": extraneous_entry("ansi-styles", "5.2.0"),
            "packages/a/node_modules/is-even": extraneous_entry("is-even", "1.0.0"),
        },
        "requires": true, "version": "1.0.0"
    });
    let text = format!("{}\n", serde_json::to_string_pretty(&lock).unwrap());
    fs::write(dir.join("package-lock.json"), &text).unwrap();
    text
}

fn assert_orphan_left_out(decision: &Eligibility) {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible: {decision:?}")
    };
    assert!(
        plan.nodes.iter().all(|n| n.path != ORPHAN_LOC) && plan.orphaned_extraneous == [ORPHAN_LOC]
    );
}

#[test]
fn npm_ci_installs_extraneous_entries_before_npm_11_11_1_and_prunes_them_since() {
    let dir = TempDir::new().unwrap();
    write_extraneous_project(dir.path(), "");
    for (ver, prunes) in [
        ("10.9.11", false),
        ("11.11.0", false),
        ("11.11.1", true),
        ("12.2.3", true),
    ] {
        let dec = eval_with_npm(dir.path(), ver, &["ci"]);
        let paths = planned_paths(&dec);
        assert!(
            EXTRANEOUS_LOCS
                .iter()
                .all(|l| paths.contains(*l) == !prunes),
            "npm {ver}"
        );
        assert_orphan_left_out(&dec);
        let Eligibility::Eligible(plan) = dec else {
            unreachable!()
        };
        assert!(plan.lockfile_save.is_none());
    }
    assert!(
        matches!(eval_dir_rt(dir.path(), &["ci"], linux_glibc(), &empty_env(), Some(&no_npm_runtime())), Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { ref path, .. }) if path == EXTRANEOUS_LOCS[0])
    );
}

#[test]
fn npm_install_prunes_extraneous_entries_and_saves_the_lockfile_without_them() {
    let dir = TempDir::new().unwrap();
    let text = write_extraneous_project(dir.path(), "");
    let mut expected: Value = serde_json::from_str(&text).unwrap();
    for loc in EXTRANEOUS_LOCS {
        expected["packages"].as_object_mut().unwrap().remove(loc);
    }
    let expected = format!("{}\n", serde_json::to_string_pretty(&expected).unwrap());
    for ver in ["10.9.11", "12.2.3"] {
        let dec = eval_with_npm(dir.path(), ver, &["install"]);
        assert_orphan_left_out(&dec);
        assert!(
            EXTRANEOUS_LOCS
                .iter()
                .all(|l| !planned_paths(&dec).contains(*l))
        );
        let Eligibility::Eligible(plan) = dec else {
            unreachable!()
        };
        let save = plan.lockfile_save.unwrap();
        assert_eq!(
            (save.file.as_str(), save.contents.as_str()),
            ("package-lock.json", expected.as_str())
        );
        assert!(
            matches!(eval_with_npm(dir.path(), ver, &["install", "--no-save"]), Eligibility::Eligible(p) if p.lockfile_save.is_none())
        );
    }
    let no_save = TempDir::new().unwrap();
    write_extraneous_project(no_save.path(), "save=false\n");
    assert!(
        matches!(eval_with_npm(no_save.path(), "12.2.3", &["install"]), Eligibility::Eligible(p) if p.lockfile_save.is_none())
    );
}

#[test]
fn npm_11_5_0_to_11_6_2_prune_the_peers_only_optional_packages_need() {
    let entry = |name: &str, extra: Value| reg_entry_extra(name, "1.0.0", extra);
    for (label, tool_needs, pruning) in [
        (
            "only an optional package",
            json!({"dep": "1.0.0"}),
            &["11.5.0", "11.5.2", "11.6.0", "11.6.1", "11.6.2"][..],
        ),
        (
            "also a dev dependency",
            json!({"dep": "1.0.0", "host": "1.0.0"}),
            &[],
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let root = json!({
            "name": "root", "version": "1.0.0",
            "devDependencies": {"tool": "1.0.0"}, "optionalDependencies": {"plugin": "1.0.0"},
        });
        write_json(&dir.path().join("package.json"), &root);
        let mut lock = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                "node_modules/dep": entry("dep", json!({"devOptional": true})),
                "node_modules/host": entry("host", json!({
                    "optional": true, "peer": true, "dependencies": {"dep": "1.0.0"},
                })),
                "node_modules/plugin": entry("plugin", json!({
                    "optional": true, "peerDependencies": {"host": "*"},
                })),
                "node_modules/tool": entry("tool", json!({"dev": true, "dependencies": tool_needs})),
            },
        });
        write_json(&dir.path().join("package-lock.json"), &lock);
        let all: BTreeSet<String> = ["dep", "host", "plugin", "tool"]
            .map(|name| format!("node_modules/{name}"))
            .into();
        let mut kept = all.clone();
        kept.remove("node_modules/host");
        lock["packages"]
            .as_object_mut()
            .unwrap()
            .remove("node_modules/host");

        for npm in [
            "10.9.11", "11.4.2", "11.5.0", "11.5.2", "11.6.0", "11.6.1", "11.6.2", "11.6.3",
            "12.2.3",
        ] {
            let ci = eval_with_npm(dir.path(), npm, &["ci"]);
            assert_eq!(planned_paths(&ci), all, "npm {npm} ci, {label}");
            let install = eval_with_npm(dir.path(), npm, &["install"]);
            let prunes = pruning.contains(&npm);
            assert_eq!(
                planned_paths(&install),
                *if prunes { &kept } else { &all },
                "npm {npm} install, {label}"
            );
            let Eligibility::Eligible(plan) = install else {
                unreachable!()
            };
            for save in [plan.lockfile_save, plan.noop_lockfile_save] {
                let saved = save.map(|save| j(&save.contents));
                if prunes {
                    assert_eq!(saved.as_ref(), Some(&lock), "npm {npm}, {label}");
                } else if let Some(saved) = saved {
                    assert!(
                        saved["packages"]["node_modules/host"].is_object(),
                        "npm {npm}, {label}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_v2_lockfile_records_the_tarball_as_version_when_only_a_pruned_peer_needed_the_package() {
    let dir = TempDir::new().unwrap();
    let root =
        json!({"name": "root", "version": "1.0.0", "optionalDependencies": {"plugin": "1.0.0"}});
    write_json(&dir.path().join("package.json"), &root);
    let packages = json!({
        "": root,
        "node_modules/dep": reg_entry_extra("dep", "1.0.0", json!({"optional": true})),
        "node_modules/host": reg_entry_extra("host", "1.0.0", json!({
            "optional": true, "peer": true, "dependencies": {"dep": "1.0.0"},
        })),
        "node_modules/plugin": reg_entry_extra("plugin", "1.0.0", json!({
            "optional": true, "peerDependencies": {"host": "*"},
        })),
    });
    let legacy = json!({
        "dep": reg_entry_extra("dep", "1.0.0", json!({"optional": true})),
        "host": reg_entry_extra("host", "1.0.0", json!({
            "optional": true, "peer": true, "requires": {"dep": "1.0.0"},
        })),
        "plugin": reg_entry_extra("plugin", "1.0.0", json!({"optional": true, "requires": {}})),
    });
    write_json(
        &dir.path().join("package-lock.json"),
        &json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 2, "requires": true,
            "packages": packages, "dependencies": legacy,
        }),
    );
    for (npm, left) in [("11.6.0", &["plugin"][..]), ("11.6.2", &["dep", "plugin"])] {
        let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), npm, &["install"]) else {
            panic!("npm {npm}")
        };
        let saved = j(&plan.lockfile_save.unwrap().contents);
        let legacy = saved["dependencies"].as_object().unwrap();
        assert_eq!(legacy.keys().collect::<Vec<_>>(), left, "npm {npm}");
        if let Some(dep) = legacy.get("dep") {
            assert_eq!(
                *dep,
                json!({
                    "version": "https://registry.npmjs.org/dep/-/dep-1.0.0.tgz",
                    "integrity": ZERO_SRI, "optional": true,
                })
            );
            assert_eq!(saved["packages"]["node_modules/dep"]["version"], "1.0.0");
        }
    }
}

#[test]
fn extraneous_entries_npm_handles_differently_fall_back() {
    let linked = TempDir::new().unwrap();
    write_extraneous_project(linked.path(), "install-strategy=linked\n");
    assert!(
        eval_all(
            linked.path(),
            &["ci"],
            Some(&npm_runtime_with_version("10.9.11").1)
        )
        .iter()
        .any(|r| matches!(r, IneligibleReason::ExtraneousPackage { .. }))
    );

    let dir = TempDir::new().unwrap();
    write_extraneous_project(dir.path(), "");
    set_lock_entry_field(
        &dir.path().join("package-lock.json"),
        "node_modules/is-number",
        "dependencies",
        j(r#"{"is-odd":"3.0.1"}"#),
    );
    assert!(
        matches!(eval_with_npm(dir.path(), "12.2.3", &["ci"]), Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { ref path, .. }) if path == EXTRANEOUS_LOCS[0])
    );
    planned_paths(&eval_with_npm(dir.path(), "10.9.11", &["ci"]));
}

#[test]
fn ci_extraneous_probe_reads_npm_ci_js_before_the_version() {
    let (_install, rt) = npm_runtime_with_version("11.21.3");
    assert_eq!(rt.ci_prunes_extraneous(), Some(true));
    let ci = rt.npm_dir.join("lib/commands/ci.js");
    fs::create_dir_all(ci.parent().unwrap()).unwrap();
    fs::write(
        &ci,
        "const virtualInventory = new Map(arb.virtualTree.inventory)\n",
    )
    .unwrap();
    assert_eq!(rt.ci_prunes_extraneous(), Some(false));
    fs::write(&ci, "const virtualArb = new Arborist(opts)\n").unwrap();
    assert_eq!(rt.ci_prunes_extraneous(), Some(true));
    assert_eq!(
        npm_runtime_with_version("11.11.0").1.ci_prunes_extraneous(),
        Some(false)
    );
    assert_eq!(no_npm_runtime().ci_prunes_extraneous(), None);
}

#[test]
fn npm_install_falls_back_when_npm_would_rewrite_more_of_the_lockfile_than_it_models() {
    let is_fb = |d: &Eligibility, s: &str| matches!(d, Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { detail, .. }) if detail.contains(s));
    let v2 = TempDir::new().unwrap();
    write_extraneous_project(v2.path(), "lockfile-version=2\n");
    assert!(is_fb(
        &eval_with_npm(v2.path(), "12.2.3", &["install"]),
        "lockfile-version=2"
    ));
    planned_paths(&eval_with_npm(v2.path(), "12.2.3", &["ci"]));
    planned_paths(&eval_with_npm(
        v2.path(),
        "12.2.3",
        &["install", "--no-save"],
    ));
    let v3 = TempDir::new().unwrap();
    write_extraneous_project(v3.path(), "lockfile-version=3\n");
    planned_paths(&eval_with_npm(v3.path(), "12.2.3", &["install"]));

    let d = TempDir::new().unwrap();
    write_extraneous_project(d.path(), "");
    fs::write(d.path().join("package.json"), r#"{"name":"root","version":"1.0.0","license":"MIT","directories":{"bin":"bin"},"workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#).unwrap();
    fs::create_dir_all(d.path().join("bin")).unwrap();
    fs::write(d.path().join("bin/tool"), "").unwrap();
    fs::write(d.path().join("packages/a/package.json"), r#"{"name":"a","version":"1.0.0","scripts":{"postinstall":"node x.js"},"dependencies":{"kind-of":"6.0.3"}}"#).unwrap();
    let Eligibility::Eligible(plan) = eval_with_npm(d.path(), "12.2.3", &["install"]) else {
        panic!("expected eligible")
    };
    let saved = plan.lockfile_save.unwrap().contents;
    assert!(
        saved.contains(r#""license": "MIT""#)
            && saved.contains(r#""tool": "bin/tool""#)
            && saved.contains(r#""hasInstallScript": true"#)
            && !saved.contains("is-even")
    );

    let ba = TempDir::new().unwrap();
    write_extraneous_project(ba.path(), "");
    fs::write(ba.path().join("package.json"), r#"{"name":"root","version":"1.0.0","workspaces":["packages/a"],"bundleDependencies":true,"dependencies":{"is-number":"7.0.0","kind-of":"6.0.3"}}"#).unwrap();
    set_lock_entry_field(
        &ba.path().join("package-lock.json"),
        "",
        "dependencies",
        j(r#"{"is-number":"7.0.0","kind-of":"6.0.3"}"#),
    );
    set_lock_entry_field(
        &ba.path().join("package-lock.json"),
        "",
        "bundleDependencies",
        j(r#"["is-number","kind-of"]"#),
    );
    assert!(eval_all(ba.path(), &["install"], Some(&npm_runtime_with_version("12.2.3").1)).iter().any(|r| matches!(r, IneligibleReason::ExtraneousPackage { detail, .. } if detail.contains("at the root"))));

    let norm = TempDir::new().unwrap();
    write_extraneous_project(norm.path(), "");
    fs::write(norm.path().join("packages/a/package.json"), r#"{"name":"a","version":"1.0.0","funding":"https://example.com","dependencies":{"kind-of":"6.0.3","x":"1.0.0"},"optionalDependencies":{"x":"1.0.0"}}"#).unwrap();
    let nlp = norm.path().join("package-lock.json");
    set_lock_entry_field(
        &nlp,
        "packages/a",
        "funding",
        j(r#"{"url":"https://example.com"}"#),
    );
    set_lock_entry_field(
        &nlp,
        "packages/a",
        "optionalDependencies",
        j(r#"{"x":"1.0.0"}"#),
    );
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(&nlp).unwrap()).unwrap();
    lock["packages"]["node_modules/x"] = reg_entry_extra("x", "1.0.0", j(r#"{"optional":true}"#));
    write_json(&nlp, &lock);
    assert!(
        matches!(eval_with_npm(norm.path(), "12.2.3", &["install"]), Eligibility::Eligible(p) if p.lockfile_save.is_some())
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ro = TempDir::new().unwrap();
        write_extraneous_project(ro.path(), "");
        let lp = ro.path().join("package-lock.json");
        fs::set_permissions(&lp, fs::Permissions::from_mode(0o444)).unwrap();
        if fs::OpenOptions::new().write(true).open(&lp).is_err() {
            assert!(is_fb(
                &eval_with_npm(ro.path(), "12.2.3", &["install"]),
                "can't be written"
            ));
        }
    }
}

#[test]
fn in_place_lockfile_save_normalizes_only_the_linked_packages_bins() {
    let (_install, rt) = modern_linked_npm_runtime("11.21.3");
    let entry = |name: &str, bin: &str| {
        format!(
            "    \"node_modules/{name}\": {{\n      \"version\": \"1.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\n      \"integrity\": \"{ZERO_SRI}\",\n      \"bin\": {bin}\n    }}"
        )
    };
    let lock = format!(
        "{{\n  \"name\": \"bin-app\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {{\n    \"\": {{\n      \"name\": \"bin-app\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {{\n        \"dotted\": \"1.0.0\",\n        \"plain\": \"1.0.0\",\n        \"stringy\": \"1.0.0\",\n        \"unsorted\": \"1.0.0\"\n      }}\n    }},\n{},\n{},\n{},\n{}\n  }}\n}}\n",
        entry("dotted", "{\n        \"dotted\": \"./cli.js\"\n      }"),
        entry("plain", "{\n        \"plain\": \"cli.js\"\n      }"),
        entry("stringy", r#""./bin/cli.js""#),
        entry(
            "unsorted",
            "{\n        \"z\": \"./z.js\",\n        \"a\": \"a.js\"\n      }"
        ),
    );
    let plan_for = |lock_text: &str, indent: &str, args: &[&str]| {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("package.json"), format!("{{\n{indent}\"name\": \"bin-app\",\n{indent}\"version\": \"1.0.0\",\n{indent}\"dependencies\": {{\n{indent}{indent}\"dotted\": \"1.0.0\",\n{indent}{indent}\"plain\": \"1.0.0\",\n{indent}{indent}\"stringy\": \"1.0.0\",\n{indent}{indent}\"unsorted\": \"1.0.0\"\n{indent}}}\n}}\n")).unwrap();
        fs::write(dir.path().join("package-lock.json"), lock_text).unwrap();
        let Eligibility::Eligible(plan) =
            eval_dir_rt(dir.path(), args, darwin(), &empty_env(), Some(&rt))
        else {
            panic!("expected eligible")
        };
        plan
    };
    let set = |locs: &[&'static str]| locs.iter().copied().collect::<BTreeSet<&str>>();
    const ALL: [&str; 3] = [
        "node_modules/dotted",
        "node_modules/stringy",
        "node_modules/unsorted",
    ];

    let plan = plan_for(&lock, "  ", &["install"]);
    let noop = plan.noop_lockfile_save.clone().unwrap();
    assert!(
        noop.contents
            .contains("\"a\": \"a.js\",\n        \"z\": \"./z.js\"")
    );
    assert_eq!(
        plan.materialize_bin_edits
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ALL
    );
    assert_eq!(
        plan.in_place_lockfile_save(&lock, &set(&["node_modules/plain"]), &JsonFormat::default())
            .unwrap()
            .as_ref(),
        Some(&*noop)
    );
    let one = plan
        .in_place_lockfile_save(
            &lock,
            &set(&["node_modules/dotted"]),
            &JsonFormat::default(),
        )
        .unwrap()
        .unwrap();
    assert!(
        one.contents.contains(r#""dotted": "cli.js""#)
            && one.contents.contains(r#""bin": "./bin/cli.js""#)
    );
    assert_eq!(
        one.contents
            .replace(r#""dotted": "cli.js""#, r#""dotted": "./cli.js""#),
        noop.contents
    );
    assert_eq!(
        plan.in_place_lockfile_save(&lock, &set(&ALL), &JsonFormat::default())
            .unwrap()
            .unwrap(),
        *plan.lockfile_save.clone().unwrap()
    );

    let tabs = plan_for(&lock, "\t", &["install"]);
    let tabs_noop = tabs.noop_lockfile_save.clone().unwrap();
    assert!(tabs_noop.contents.contains("\t\t\"node_modules/dotted\""));
    assert_eq!(
        tabs.in_place_lockfile_save(&lock, &set(&[]), &JsonFormat::default())
            .unwrap()
            .as_ref(),
        Some(&*tabs_noop)
    );
    assert_eq!(
        tabs.in_place_lockfile_save(&lock, &set(&ALL), &JsonFormat::default())
            .unwrap()
            .unwrap(),
        *tabs.lockfile_save.clone().unwrap()
    );

    let obj_bins = lock.replace(
        r#""bin": "./bin/cli.js""#,
        "\"bin\": {\n        \"stringy\": \"./bin/cli.js\"\n      }",
    );
    assert!(
        plan_for(&obj_bins, "  ", &["install", "--install-strategy=linked"])
            .materialize_bin_edits
            .is_empty()
    );
}

#[test]
fn unnormalized_bin_plans_fresh_vs_noop_saves_and_falls_back_on_unmodeled_shapes() {
    let (_install, rt) = modern_linked_npm_runtime("11.21.3");
    let make_dir = |bin_json: &str, root_extra: &str| {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("package.json"), format!(r#"{{"name":"bin-app","version":"1.0.0"{root_extra},"dependencies":{{"vitest":"1.0.0"}}}}"#)).unwrap();
        fs::write(dir.path().join("package-lock.json"), format!("{{\n  \"name\": \"bin-app\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {{\n    \"\": {{\n      \"name\": \"bin-app\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {{\n        \"vitest\": \"1.0.0\"\n      }}\n    }},\n    \"node_modules/vitest\": {{\n      \"version\": \"1.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/vitest/-/vitest-1.0.0.tgz\",\n      \"integrity\": \"{ZERO_SRI}\",\n      \"bin\": {bin_json}\n    }}\n  }}\n}}\n")).unwrap();
        dir
    };
    let eval = |d: &Path, args: &[&str]| eval_dir_rt(d, args, darwin(), &empty_env(), Some(&rt));

    let d1 = make_dir(r#"{"vitest": "./vitest.mjs"}"#, "");
    let Eligibility::Eligible(plan) = eval(d1.path(), &["install"]) else {
        panic!("expected eligible")
    };
    assert!(plan.has_unnormalized_bins && plan.noop_lockfile_save.is_none());
    let save = plan.lockfile_save.unwrap().contents;
    assert!(save.contains(r#""vitest": "vitest.mjs""#) && !save.contains("./vitest.mjs"));
    for args in [
        &["install", "--no-save"][..],
        &["ci"],
        &["install", "--install-strategy=linked"],
    ] {
        assert!(
            matches!(eval(d1.path(), args), Eligibility::Eligible(p) if p.lockfile_save.is_none() && p.noop_lockfile_save.is_none())
        );
    }

    let d_str = make_dir(r#""./vitest.mjs""#, "");
    let Eligibility::Eligible(p_str) = eval(d_str.path(), &["install"]) else {
        panic!("expected eligible")
    };
    assert!(
        p_str
            .lockfile_save
            .unwrap()
            .contents
            .contains(r#""vitest": "vitest.mjs""#)
    );
    assert!(matches!(
        eval(d_str.path(), &["install", "--install-strategy=linked"]),
        Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
    ));

    let d_empty = make_dir("{}", "");
    let Eligibility::Eligible(p_empty) =
        eval(d_empty.path(), &["install", "--install-strategy=linked"])
    else {
        panic!("expected eligible")
    };
    assert!(
        !p_empty.has_unnormalized_bins
            && p_empty.noop_lockfile_save.is_some()
            && !p_empty.lockfile_save.unwrap().contents.contains(r#""bin""#)
    );

    for bad in [
        r#"{"a/x": "./1.js", "b/x": "./2.js"}"#,
        r#"{"vitest": null}"#,
        r#"{"vitest": 123}"#,
        "null",
        "false",
    ] {
        assert!(
            matches!(
                eval(make_dir(bad, "").path(), &["ci"]),
                Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
            ),
            "{bad}"
        );
    }

    let d_drift = make_dir(r#"{"vitest": "./vitest.mjs"}"#, r#","license":"MIT""#);
    let Eligibility::Eligible(p_drift) = eval(d_drift.path(), &["install"]) else {
        panic!("expected eligible")
    };
    let saved = p_drift.lockfile_save.unwrap().contents;
    assert!(saved.contains(r#""license": "MIT""#) && saved.contains(r#""vitest": "vitest.mjs""#));
    fs::write(d1.path().join(".npmrc"), "lockfile-version=2\n").unwrap();
    assert!(matches!(
        eval(d1.path(), &["install"]),
        Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
    ));
}

#[test]
fn plan_deprecations_match_the_raw_lockfile_on_hoisted_and_linked_plans() {
    fn from_raw(plan: &Plan, raw: &str) -> Vec<Deprecation> {
        let lock: Value = serde_json::from_str(raw).unwrap();
        let pkgs = lock["packages"].as_object().unwrap();
        plan.nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                ) && !n.in_bundle
            })
            .filter_map(|n| {
                let entry = pkgs.get(plan.source_lockfile_path(&n.path))?;
                let msg = entry
                    .get("deprecated")?
                    .as_str()
                    .filter(|m| !m.is_empty())?;
                let id = n.version.as_ref().map_or_else(
                    || "undefined".to_owned(),
                    |v| {
                        let name = entry.get("name").and_then(Value::as_str);
                        format!("{}@{v}", name.unwrap_or(&n.name))
                    },
                );
                Some(Deprecation {
                    id,
                    message: msg.to_owned(),
                })
            })
            .collect()
    }
    let mut linked_checked = false;
    for fixture in ["typescript", "workspace-monorepo"] {
        let (raw, manifests) = load_fixture_lock_and_manifests(fixture);
        let mut lock_json: Value = serde_json::from_str(&raw).unwrap();
        for (idx, (loc, entry)) in lock_json["packages"]
            .as_object_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            if !loc.is_empty() {
                let val = match idx % 4 {
                    0 | 1 => json!(format!("\"{loc}\" is deprecated\n")),
                    2 => json!(""),
                    _ => json!(true),
                };
                entry
                    .as_object_mut()
                    .unwrap()
                    .insert("deprecated".to_owned(), val);
            }
        }
        let raw = serde_json::to_string_pretty(&lock_json).unwrap();
        let lock = Lockfile::parse(&raw).unwrap();
        let cfg = NpmConfig::new(darwin())
            .with_node_version("v22.0.0")
            .with_modern_linked_layout(true);
        for argv in [&[][..], &["--install-strategy=linked"]] {
            let Eligibility::Eligible(plan) =
                Eligibility::evaluate("ci", argv, &cfg, &lock, &manifests)
            else {
                assert!(!argv.is_empty());
                continue;
            };
            let expected = from_raw(&plan, &raw);
            assert!(!expected.is_empty() && plan_deprecations(&plan) == expected);
            if plan.is_linked()
                && plan
                    .nodes
                    .iter()
                    .any(|n| plan.source_lockfile_path(&n.path) != n.path)
            {
                linked_checked = true;
            }
        }
    }
    assert!(linked_checked);
}

#[test]
fn npm_install_reformats_lockfile_to_package_json_format_and_falls_back_when_unsafe() {
    let dir = TempDir::new().unwrap();
    let pkg_2sp = "{\n  \"name\": \"fmt-app\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"is-number\": \"7.0.0\"\n  }\n}\n";
    let pkg_tab = pkg_2sp.replace("  ", "\t");
    let pkg_crlf = pkg_2sp.replace('\n', "\r\n");
    let lock_2sp = "{\n  \"name\": \"fmt-app\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"fmt-app\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {\n        \"is-number\": \"7.0.0\"\n      }\n    },\n    \"node_modules/is-number\": {\n      \"version\": \"7.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz\",\n      \"integrity\": \"sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==\"\n    }\n  }\n}\n";
    let lock_tab = lock_2sp.replace("  ", "\t");
    let lock_crlf = lock_2sp.replace('\n', "\r\n");

    for (pkg, lock, want) in [
        (pkg_2sp, lock_2sp, None),
        (pkg_2sp, lock_tab.as_str(), Some(lock_2sp)),
        (pkg_tab.as_str(), lock_2sp, Some(lock_tab.as_str())),
        (pkg_crlf.as_str(), lock_2sp, Some(lock_crlf.as_str())),
    ] {
        fs::write(dir.path().join("package.json"), pkg).unwrap();
        fs::write(dir.path().join("package-lock.json"), lock).unwrap();
        let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), "11.21.3", &["install"]) else {
            panic!("expected eligible")
        };
        assert_eq!(
            plan.lockfile_save.as_deref().map(|s| s.contents.as_str()),
            want
        );
        assert_eq!(plan.noop_lockfile_save, plan.lockfile_save);
    }
    for argv in [&["ci"][..], &["install", "--no-save"]] {
        assert!(
            matches!(eval_with_npm(dir.path(), "11.21.3", argv), Eligibility::Eligible(p) if p.lockfile_save.is_none() && p.noop_lockfile_save.is_none())
        );
    }

    fs::write(dir.path().join(".npmrc"), "lockfile-version=2\n").unwrap();
    assert!(
        matches!(eval_with_npm(dir.path(), "11.21.3", &["install"]), Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail }) if detail.contains("lockfile-version=2"))
    );
    fs::remove_file(dir.path().join(".npmrc")).unwrap();

    let root = TempDir::new().unwrap();
    let tab_pkg = "{\n\t\"dependencies\": {\n\t\t\"is-number\": \"7.0.0\"\n\t}\n}\n";
    let unnamed_lock = "{\n  \"name\": \"unnamed-proj\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"dependencies\": {\n        \"is-number\": \"7.0.0\"\n      }\n    },\n    \"node_modules/is-number\": {\n      \"version\": \"7.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz\",\n      \"integrity\": \"sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==\"\n    }\n  }\n}\n";
    for (folder, lock_name) in [
        ("unnamed-proj", "unnamed-proj"),
        ("@myscope/proj", "@myscope/proj"),
        ("own-name", "stale-name"),
    ] {
        let p = root.path().join(folder);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("package.json"), tab_pkg).unwrap();
        fs::write(
            p.join("package-lock.json"),
            unnamed_lock.replace("unnamed-proj", lock_name),
        )
        .unwrap();
        let Eligibility::Eligible(plan) = eval_with_npm(&p, "11.21.3", &["install"]) else {
            panic!("{folder}")
        };
        let expected = unnamed_lock
            .replace("  ", "\t")
            .replace("unnamed-proj", folder);
        assert_eq!(plan.lockfile_save.unwrap().contents, expected);
    }

    let v2_missing = TempDir::new().unwrap();
    fs::write(v2_missing.path().join("package.json"), &pkg_tab).unwrap();
    fs::write(
        v2_missing.path().join("package-lock.json"),
        lock_2sp.replace("\"lockfileVersion\": 3", "\"lockfileVersion\": 2"),
    )
    .unwrap();
    assert!(
        matches!(eval_with_npm(v2_missing.path(), "11.21.3", &["install"]), Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail }) if detail.contains("legacy `dependencies`"))
    );
}
