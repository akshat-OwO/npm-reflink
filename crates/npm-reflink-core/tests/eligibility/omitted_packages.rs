use super::*;

const LINKED: [&str; 3] = ["linked", "linked/node_modules/kept", "node_modules/linked"];

fn package(name: &str, version: &str, flag: Option<&str>) -> Value {
    let mut extra = json!({});
    if name != "kept" {
        extra["dependencies"] = json!({"kept": "1.0.0"});
    }
    if let Some(flag) = flag {
        extra[flag] = json!(true);
    }
    reg_entry_extra(name, version, extra)
}

fn write_project(dir: &Path, flag: &str, section: &str, has_link: bool) {
    let mut root = json!({
        "name": "root", "version": "1.0.0", "workspaces": ["packages/*"],
        "dependencies": {"kept": "2.0.0"}, section: {"bundler": "1.0.0", "left": "1.0.0"},
    });
    if has_link {
        root[section]["linked"] = json!("file:linked");
    }
    let workspace = json!({"name": "a", "version": "1.0.0", section: {"left": "2.0.0"}});
    let mut linked =
        json!({"name": "linked", "version": "1.0.0", "dependencies": {"kept": "1.0.0"}});
    write_json(&dir.join("package.json"), &root);
    write_json(&dir.join("packages/a/package.json"), &workspace);
    write_json(&dir.join("linked/package.json"), &linked);
    linked[flag] = json!(true);
    let mut bundler = package("bundler", "1.0.0", Some(flag));
    bundler["bundleDependencies"] = json!(["kept"]);
    let mut packages = json!({
        "": root,
        "linked": linked,
        "linked/node_modules/kept": package("kept", "1.0.0", Some(flag)),
        "node_modules/a": {"resolved": "packages/a", "link": true},
        "node_modules/bundler": bundler,
        "node_modules/bundler/node_modules/kept": {"version": "1.0.0", "inBundle": true},
        "node_modules/kept": package("kept", "2.0.0", None),
        "node_modules/left": package("left", "1.0.0", Some(flag)),
        "node_modules/left/node_modules/kept": package("kept", "1.0.0", None),
        "node_modules/linked": {"resolved": "linked", "link": true},
        "packages/a": workspace,
        "packages/a/node_modules/left": package("left", "2.0.0", Some(flag)),
        "packages/a/node_modules/left/node_modules/kept": package("kept", "1.0.0", None),
    });
    if !has_link {
        packages
            .as_object_mut()
            .unwrap()
            .retain(|loc, _| !LINKED.contains(&loc.as_str()));
    }
    write_json(
        &dir.join("package-lock.json"),
        &json!({
            "lockfileVersion": 3, "name": "root", "version": "1.0.0", "requires": true,
            "packages": packages,
        }),
    );
}

#[test]
fn an_omitted_package_takes_along_only_what_is_in_its_folder() {
    for (flag, section, has_link) in [
        ("dev", "devDependencies", true),
        ("optional", "optionalDependencies", true),
        ("peer", "peerDependencies", false),
    ] {
        let dir = TempDir::new().unwrap();
        write_project(dir.path(), flag, section, has_link);
        for npm in ["10.9.11", "11.6.2", "12.2.3"] {
            let omit = format!("--omit={flag}");
            let planned = planned_paths(&eval_with_npm(dir.path(), npm, &["ci", &omit]));
            let mut expected = BTreeSet::from(["node_modules/a", "node_modules/kept"]);
            expected.extend(has_link.then_some("linked/node_modules/kept"));
            let planned: BTreeSet<&str> = planned.iter().map(String::as_str).collect();
            assert_eq!(planned, expected, "npm {npm} {omit}");
        }
    }
}

#[test]
fn npm_11_6_1_installs_what_an_omitted_package_contains_without_listing_it() {
    let dir = TempDir::new().unwrap();
    write_project(dir.path(), "dev", "devDependencies", false);
    let lockfile = fs::read_to_string(dir.path().join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
    let nested = "node_modules/left/node_modules/kept";
    for (npm, diff_js, installs) in [
        ("11.6.0", None, false),
        ("11.6.1", None, true),
        ("11.6.2", None, false),
        (
            "11.6.3",
            Some("ideal.shouldOmit?.(omit)) { omitted.add(ideal)"),
            true,
        ),
        (
            "11.6.1",
            Some("ideal?.shouldOmit?.(omit)) { ideal.inert = true"),
            false,
        ),
    ] {
        let (_install, runtime) = npm_runtime_with_version(npm);
        if let Some(source) = diff_js {
            let lib = runtime.npm_dir.join("node_modules/@npmcli/arborist/lib");
            fs::create_dir_all(&lib).unwrap();
            fs::write(lib.join("diff.js"), source).unwrap();
        }
        let args = ["ci", "--omit=dev"];
        let decision = eval_dir_rt(
            dir.path(),
            &args,
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        );
        let planned = planned_paths(&decision);
        assert_eq!(planned.contains(nested), installs, "npm {npm} {diff_js:?}");
        assert!(!planned.contains("node_modules/bundler/node_modules/kept"));
        let Eligibility::Eligible(plan) = decision else {
            unreachable!()
        };
        let hidden = j(&format_hidden_lockfile(&lockfile, &plan, &manifests).unwrap());
        let listed: Vec<&String> = hidden["packages"].as_object().unwrap().keys().collect();
        let expected = ["node_modules/a", "node_modules/kept", "packages/a"];
        assert_eq!(listed, expected, "npm {npm} {diff_js:?}");
    }
}

fn npm_that_checks_engines(version: &str, skips_omitted: bool) -> (TempDir, NpmRuntime) {
    let (install, runtime) = npm_runtime_with_version(version);
    if skips_omitted {
        let arborist = runtime
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist");
        fs::create_dir_all(&arborist).unwrap();
        fs::write(
            arborist.join("build-ideal-tree.js"),
            "async #checkEngineAndPlatform () { if (!node.optional && !node.shouldOmit(omitSet)) {} }\n",
        )
        .unwrap();
    }
    (install, runtime)
}

fn warned_engines(plan: &Plan) -> BTreeSet<(&str, &str)> {
    plan.engine_warnings
        .packages
        .iter()
        .map(|warning| {
            (
                warning.id.as_deref().unwrap(),
                warning.required_json.as_str(),
            )
        })
        .collect()
}

#[test]
fn npm_warns_about_the_engines_of_what_an_omitted_package_contains() {
    let dir = TempDir::new().unwrap();
    write_project(dir.path(), "dev", "devDependencies", false);
    let path = dir.path().join("package-lock.json");
    let mut lockfile = j(&fs::read_to_string(&path).unwrap());
    for (loc, node) in [
        ("node_modules/left", ">=97"),
        ("node_modules/left/node_modules/kept", ">=98"),
        ("node_modules/bundler/node_modules/kept", ">=99"),
    ] {
        lockfile["packages"][loc]["engines"] = json!({"node": node});
    }
    write_json(&path, &lockfile);
    let inside = [
        ("kept@1.0.0", r#"{"node":">=98"}"#),
        ("kept@1.0.0", r#"{"node":">=99"}"#),
    ];
    let left = ("left@1.0.0", r#"{"node":">=97"}"#);
    for (npm, skips_omitted, expected) in [
        ("10.9.11", false, vec![inside[0], inside[1], left]),
        ("11.6.2", true, inside.to_vec()),
        ("12.2.3", true, Vec::new()),
    ] {
        let (_install, runtime) = npm_that_checks_engines(npm, skips_omitted);
        let args = ["ci", "--omit=dev"];
        let Eligibility::Eligible(plan) = eval_dir_rt(
            dir.path(),
            &args,
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        ) else {
            panic!("npm {npm}: expected eligible")
        };
        let warned = warned_engines(&plan);
        assert_eq!(warned, expected.into_iter().collect(), "npm {npm}");
    }
}

#[test]
fn npm_checks_the_engines_of_an_omitted_folder_outside_node_modules() {
    let dir = TempDir::new().unwrap();
    write_project(dir.path(), "dev", "devDependencies", true);
    let engines = json!({"node": ">=97"});
    let path = dir.path().join("package-lock.json");
    let mut lockfile = j(&fs::read_to_string(&path).unwrap());
    lockfile["packages"]["linked"]["engines"] = engines.clone();
    write_json(&path, &lockfile);
    let path = dir.path().join("linked/package.json");
    let mut linked = j(&fs::read_to_string(&path).unwrap());
    linked["engines"] = engines;
    write_json(&path, &linked);
    for (npm, skips_omitted) in [("10.9.11", false), ("11.6.2", true), ("12.2.3", true)] {
        let (_install, runtime) = npm_that_checks_engines(npm, skips_omitted);
        let evaluate = |args: &[&str]| {
            eval_dir_rt(
                dir.path(),
                args,
                linux_glibc(),
                &empty_env(),
                Some(&runtime),
            )
        };
        let Eligibility::Eligible(plan) = evaluate(&["ci", "--omit=dev"]) else {
            panic!("npm {npm}: expected eligible")
        };
        let expected = BTreeSet::from([("linked@1.0.0", r#"{"node":">=97"}"#)]);
        assert_eq!(warned_engines(&plan), expected, "npm {npm}");
        assert!(
            matches!(
                evaluate(&["ci", "--omit=dev", "--engine-strict"]),
                Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { .. })
            ),
            "npm {npm}"
        );
    }
}

#[test]
fn npm_11_6_1_keeps_skipped_parent_dirs_inside_omitted_owners() {
    let dir = TempDir::new().unwrap();
    let root = json!({
        "name": "root",
        "version": "1.0.0",
        "peerDependencies": {"owner": "1.0.0"},
    });
    write_json(&dir.path().join("package.json"), &root);
    write_json(
        &dir.path().join("package-lock.json"),
        &json!({
            "lockfileVersion": 3,
            "name": "root",
            "version": "1.0.0",
            "requires": true,
            "packages": {
                "": root,
                "node_modules/owner": reg_entry_extra("owner", "1.0.0", json!({
                    "peer": true,
                    "optionalDependencies": {"@scope/skip": "1.0.0"},
                })),
                "node_modules/owner/node_modules/@scope/skip": reg_entry_extra("@scope/skip", "1.0.0", json!({
                    "optional": true,
                    "os": ["win32"],
                })),
            },
        }),
    );
    let Eligibility::Eligible(plan) = eval_with_npm(dir.path(), "11.6.1", &["ci", "--omit=peer"])
    else {
        panic!("expected eligible on npm 11.6.1");
    };
    assert!(
        plan.skipped_parent_dirs
            .contains("node_modules/owner/node_modules/@scope"),
        "expected skipped child parent dir inside omitted owner: {:?}",
        plan.skipped_parent_dirs
    );
}
