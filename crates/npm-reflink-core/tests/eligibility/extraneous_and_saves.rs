use super::*;

const EXTRANEOUS_LOCS: [&str; 2] = [
    "node_modules/is-number/node_modules/is-odd",
    "packages/a/node_modules/is-even",
];
const ORPHAN_LOC: &str = "packages/a/node_modules/@t/dom/node_modules/ansi-styles";

fn write_extraneous_project(dir: &Path, extra_npmrc: &str) {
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
    let text = npm_lockfile_text(&lock);
    fs::write(dir.join("package-lock.json"), text).unwrap();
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
    write_extraneous_project(dir.path(), "");
    let sri = format!("sha512-{}==", "A".repeat(86));
    let in_npms_key_order = concat!(
        r#"{"name":"root","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"#,
        r#""":{"name":"root","version":"1.0.0","workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}},"#,
        r#""node_modules/a":{"resolved":"packages/a","link":true},"#,
        r#""node_modules/is-number":{"version":"7.0.0","resolved":"https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz","integrity":"SRI"},"#,
        r#""node_modules/kind-of":{"version":"6.0.3","resolved":"https://registry.npmjs.org/kind-of/-/kind-of-6.0.3.tgz","integrity":"SRI"},"#,
        r#""packages/a":{"version":"1.0.0","dependencies":{"kind-of":"6.0.3"}},"#,
        r#""packages/a/node_modules/@t/dom/node_modules/ansi-styles":{"version":"5.2.0","resolved":"https://registry.npmjs.org/ansi-styles/-/ansi-styles-5.2.0.tgz","integrity":"SRI","extraneous":true}}}"#,
    )
    .replace("SRI", &sri);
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
        let saved: String = save.contents.split_whitespace().collect();
        assert_eq!(
            (save.file.as_str(), saved.as_str()),
            ("package-lock.json", in_npms_key_order.as_str())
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

fn write_locked_project(dir: &Path, root: Value, packages: Value) {
    write_json(&dir.join("package.json"), &root);
    let mut lock = json!({
        "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {"": root},
    });
    lock["packages"]
        .as_object_mut()
        .unwrap()
        .extend(packages.as_object().unwrap().clone());
    write_json(&dir.join("package-lock.json"), &lock);
}

#[test]
fn an_optional_peer_ends_at_the_extraneous_entry_when_npm_computes_flags() {
    let optional_peer = |name: &str, peer: bool| json!({"peer": peer, "peerDependencies": {name: "*"}, "peerDependenciesMeta": {name: {"optional": true}}});
    let only_dev = TempDir::new().unwrap();
    write_locked_project(
        only_dev.path(),
        j(
            r#"{"name":"root","version":"1.0.0","dependencies":{"ws":"1.0.0"},"devDependencies":{"native":"1.0.0"}}"#,
        ),
        json!({
            "node_modules/native": reg_entry_extra("native", "1.0.0", json!({"dev": true})),
            "node_modules/ws": reg_entry_extra("ws", "1.0.0", optional_peer("native", false)),
            "node_modules/ws/node_modules/native": extraneous_entry("native", "1.0.0"),
        }),
    );
    let dev_and_peer = TempDir::new().unwrap();
    write_json(
        &dev_and_peer.path().join("packages/b/package.json"),
        &j(r#"{"name":"b","version":"1.0.0","dependencies":{"gamma":"^0.3.0","lambda":"^0.3.0"}}"#),
    );
    write_locked_project(
        dev_and_peer.path(),
        j(
            r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"],"devDependencies":{"gamma":"1.x"}}"#,
        ),
        json!({
            "node_modules/b": {"resolved": "packages/b", "link": true},
            "node_modules/epsilon": reg_entry_extra("epsilon", "2.1.0", optional_peer("lambda", true)),
            "node_modules/gamma": reg_entry_extra("gamma", "1.2.3", json!({"devOptional": true})),
            "node_modules/lambda": reg_entry_extra("lambda", "2.1.0", json!({"extraneous": true, "peerDependencies": {"gamma": "*"}})),
            "packages/b": {"version": "1.0.0", "dependencies": {"gamma": "^0.3.0", "lambda": "^0.3.0"}},
            "packages/b/node_modules/gamma": reg_entry_extra("gamma", "0.3.0", json!({"peerDependencies": {"epsilon": "*"}})),
            "packages/b/node_modules/lambda": reg_entry("lambda", "0.3.0"),
        }),
    );
    for npm in ["11.21.3", "12.2.3"] {
        for (dir, package, is_kept) in [
            (&only_dev, "node_modules/native", false),
            (&dev_and_peer, "node_modules/gamma", true),
        ] {
            let production = eval_with_npm(dir.path(), npm, &["ci", "--omit=dev"]);
            assert_eq!(
                planned_paths(&production).contains(package),
                is_kept,
                "npm {npm}: {package}"
            );
            let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), npm, &["install"]) else {
                panic!("npm {npm}: {package} is ineligible")
            };
            let raw = fs::read_to_string(dir.path().join("package-lock.json")).unwrap();
            let mut expected: Value = serde_json::from_str(&raw).unwrap();
            expected["packages"]
                .as_object_mut()
                .unwrap()
                .retain(|_, entry| entry.get("extraneous").is_none());
            assert_eq!(
                j(&plan.lockfile_save.unwrap().contents),
                expected,
                "npm {npm}"
            );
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
fn a_bundled_package_marked_extraneous_stays_with_its_bundler() {
    let bundler = |name: &str, flag: &str| {
        let extra = json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}, flag: true,
        });
        reg_entry_extra(name, "1.0.0", extra)
    };
    let inner = json!({"version": "1.0.0", "extraneous": true, "inBundle": true});
    let root = json!({"name": "root", "version": "1.0.0", "devDependencies": {"needed": "1.0.0"}});
    let dir = TempDir::new().unwrap();
    write_json(&dir.path().join("package.json"), &root);
    let write_lock = |with_unneeded: bool| {
        let mut packages = json!({
            "": root,
            "node_modules/needed": bundler("needed", "dev"),
            "node_modules/needed/node_modules/inner": inner,
        });
        if with_unneeded {
            packages["node_modules/unneeded"] = bundler("unneeded", "extraneous");
            packages["node_modules/unneeded/node_modules/inner"] = inner.clone();
        }
        let lock = json!({
            "lockfileVersion": 3, "name": "root", "version": "1.0.0", "requires": true,
            "packages": packages,
        });
        write_json(&dir.path().join("package-lock.json"), &lock);
    };
    let kept = [
        "node_modules/needed",
        "node_modules/needed/node_modules/inner",
    ];
    for (npm, command, with_unneeded) in [
        ("10.9.11", "ci", false),
        ("10.9.11", "install", true),
        ("12.2.3", "ci", true),
        ("12.2.3", "install", true),
    ] {
        write_lock(with_unneeded);
        let planned = planned_paths(&eval_with_npm(dir.path(), npm, &[command]));
        assert!(planned.iter().eq(kept), "npm {npm} {command}: {planned:?}");
        let omitted = planned_paths(&eval_with_npm(dir.path(), npm, &[command, "--omit=dev"]));
        assert!(omitted.is_empty(), "npm {npm} {command}: {omitted:?}");
    }
}

#[test]
fn a_bundled_package_nothing_needs_stays_unless_something_is_omitted() {
    let root = json!({"name": "root", "version": "1.0.0", "dependencies": {"host": "1.0.0"}});
    let unneeded = "node_modules/host/node_modules/unneeded";
    let dir = TempDir::new().unwrap();
    write_json(&dir.path().join("package.json"), &root);
    let lock = json!({
        "lockfileVersion": 3, "name": "root", "version": "1.0.0", "requires": true,
        "packages": {
            "": root,
            "node_modules/host": reg_entry_extra("host", "1.0.0", json!({"bundleDependencies": ["unneeded"]})),
            unneeded: {"version": "1.0.0", "extraneous": true, "inBundle": true},
        },
    });
    for command in ["ci", "install"] {
        for (args, stays) in [(&[][..], true), (&["--omit=dev"], false)] {
            write_json(&dir.path().join("package-lock.json"), &lock);
            let argv: Vec<&str> = [command].into_iter().chain(args.iter().copied()).collect();
            let planned = planned_paths(&eval_with_npm(dir.path(), "12.2.3", &argv));
            assert_eq!(planned.iter().any(|loc| loc == unneeded), stays, "{argv:?}");
        }
    }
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
        let lock = json!({
            "name": "bin-app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {"name": "bin-app", "version": "1.0.0", "dependencies": {"vitest": "1.0.0"}},
                "node_modules/vitest": reg_entry_extra("vitest", "1.0.0", json!({"bin": j(bin_json)})),
            },
        });
        write_json(&dir.path().join("package-lock.json"), &lock);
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
        let undeclared = plan
            .linked
            .iter()
            .flat_map(|linked| linked.workspaces.iter().rev())
            .filter(|(_, workspace)| !workspace.declared_at_root)
            .map(|(folder, _)| folder.as_str());
        let links = plan.nodes.iter().rev().filter_map(|n| match &n.kind {
            PlannedNodeKind::Link { link_target } if !plan.is_linked() => {
                Some(link_target.as_str())
            }
            _ => None,
        });
        let packages = plan.nodes.iter().filter_map(|n| match &n.kind {
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. } if !n.in_bundle => {
                Some(plan.source_lockfile_path(&n.path))
            }
            _ => None,
        });
        undeclared
            .chain(links)
            .chain(packages)
            .filter_map(|loc| {
                let entry = pkgs.get(loc)?;
                let msg = match entry.get("deprecated")? {
                    Value::String(message) if !message.is_empty() => message,
                    Value::Bool(true) => "true",
                    _ => return None,
                };
                let id = entry.get("version").and_then(Value::as_str).map_or_else(
                    || "undefined".to_owned(),
                    |v| {
                        let name = entry.get("name").and_then(Value::as_str);
                        let folder = match loc.rsplit_once("node_modules/") {
                            Some((_, package)) => package,
                            None => loc.rsplit('/').next().unwrap(),
                        };
                        format!("{}@{v}", name.unwrap_or(folder))
                    },
                );
                Some(Deprecation {
                    id,
                    message: msg.to_owned(),
                    bundle_depth: None,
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
