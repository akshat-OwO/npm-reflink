use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::eligibility::{PlannedNode, Platform};

const BUNDLER: &str = "node_modules/host";

fn npm(version: &str) -> NpmConfig {
    NpmConfig::new(Platform::new("linux", "x64", Some("glibc"))).with_npm_version(version)
}

fn write_pkg(dir: &Path, rel: &str, manifest: &Value) {
    let pkg_dir = if rel.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(rel)
    };
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::write(pkg_dir.join("package.json"), manifest.to_string()).unwrap();
}

fn bundler_entry(tmp: &Path) -> PathBuf {
    let dir = tmp.join("entry");
    write_pkg(
        &dir,
        "",
        &json!({
            "name": "host", "version": "1.0.0",
            "dependencies": { "inner": "1.0.0", "@s/scoped": "1.0.0" },
            "bundleDependencies": ["inner", "@s/scoped"],
        }),
    );
    write_pkg(
        &dir,
        "node_modules/inner",
        &json!({
            "name": "inner", "version": "1.0.0", "license": { "type": "MIT" },
            "dependencies": { "deep": "^1.0.0" },
            "bin": "./cli.js",
            "scripts": { "postinstall": "node x.js" },
        }),
    );
    write_pkg(
        &dir,
        "node_modules/inner/node_modules/deep",
        &json!({ "name": "deep", "version": "1.2.0" }),
    );
    write_pkg(
        &dir,
        "node_modules/@s/scoped",
        &json!({ "name": "@s/scoped", "version": "2.0.0", "funding": "https://f.example" }),
    );
    dir
}

fn lockfile(extra: &Value) -> String {
    let mut lock = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "devDependencies": { "host": "1.0.0" } },
            BUNDLER: {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                "integrity": format!("sha512-{}==", "A".repeat(86)),
                "dev": true,
                "dependencies": { "inner": "1.0.0", "@s/scoped": "1.0.0" },
                "bundleDependencies": ["inner", "@s/scoped"],
            },
        },
    });
    if let (Some(packages), Some(extra)) = (lock["packages"].as_object_mut(), extra.as_object()) {
        for (loc, entry) in extra {
            packages.insert(loc.clone(), entry.clone());
        }
    }
    lock.to_string()
}

fn plan(command: InstallCommand, lockfile_raw: &str) -> Plan {
    let lock: Value = serde_json::from_str(lockfile_raw).unwrap();
    let nodes = lock["packages"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(loc, _)| !loc.is_empty())
        .map(|(loc, entry)| PlannedNode {
            path: loc.clone(),
            name: name_from_folder(loc).unwrap(),
            version: entry["version"].as_str().map(str::to_owned),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: None,
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: entry.get("bundleDependencies").is_some(),
            optional: false,
            dev: entry.get("dev").is_some(),
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        })
        .collect();
    Plan {
        command,
        lockfile_version: 3,
        install_strategy: crate::eligibility::InstallStrategy::Hoisted,
        ignore_scripts: false,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: crate::eligibility::Colors::default(),
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        nodes,
        linked: None,
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        without_sha512: BTreeMap::new(),
        mixed_integrity: BTreeMap::new(),
        edge_names: BTreeMap::new(),
        script_manifests: BTreeMap::new(),
        omitted: Default::default(),
        omitted_links: Default::default(),
        unlisted: Default::default(),
        skipped_link_targets: Default::default(),
        skipped_parent_dirs: Default::default(),
        missing_from_bundles: Default::default(),
        skipped_bundlers: Default::default(),
        left_out_in_tree: Default::default(),
        inert: Default::default(),
        listed_skips: Default::default(),
        marks_bundled_skips: false,
        unpack_skips: Default::default(),
        deprecations: BTreeMap::new(),
        funding: crate::eligibility::FundingCount::default(),
        funding_with_listed_skips: None,
        engine_warnings: Default::default(),
        config_warnings: Vec::new(),
        lockfile_save: None,
        noop_lockfile_save: None,
        resolved_here: None,
        has_unnormalized_bins: false,
        node_constructor_normalizes_bin: false,
        raw_bin_diff_checks: Box::default(),
        orphaned_extraneous: Vec::new(),
        materialize_bin_edits: BTreeMap::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        saves_lockfile: false,
        format_package_lock: true,
        recomputed: Default::default(),
        top_entries: BTreeMap::new(),
        workspace_entry_text: Default::default(),
        built_with_gyp: Default::default(),
        gypfile_false: Default::default(),
    }
}

fn run(command: InstallCommand, lockfile_raw: &str, entry: &Path) -> Synthesis {
    let dirs = BTreeMap::from([(BUNDLER, entry)]);
    synthesize_omitted_bundles(
        &plan(command, lockfile_raw),
        lockfile_raw,
        &dirs,
        false,
        &npm("11.21.3"),
    )
}

fn synthesized_packages(out: Synthesis) -> serde_json::Map<String, Value> {
    let Synthesis::Lockfile { raw, .. } = out else {
        panic!("expected a synthesized lockfile, got {out:?}");
    };
    let lock: Value = serde_json::from_str(&raw).unwrap();
    lock["packages"].as_object().unwrap().clone()
}

fn assert_fallback(out: Synthesis, needle: &str) {
    match out {
        Synthesis::Fallback(reason) => {
            assert!(reason.starts_with(BUNDLED_MISMATCH_REASON), "{reason}");
            assert!(reason.contains(needle), "{reason} lacks {needle}");
        }
        other => panic!("expected a fallback mentioning {needle}, got {other:?}"),
    }
}

#[test]
fn bundles_are_synthesized_only_where_the_lockfile_stays_or_arborist_saves_it() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    let raw = lockfile(&json!({}));
    let dirs = BTreeMap::from([(BUNDLER, entry.as_path())]);
    for (case, command, arborist_saves_lockfile, synthesizes) in [
        ("npm ci", InstallCommand::Ci, false, true),
        (
            "npm install from package-lock.json",
            InstallCommand::Install,
            false,
            false,
        ),
        (
            "npm install after Arborist resolved",
            InstallCommand::Install,
            true,
            true,
        ),
    ] {
        let out = synthesize_omitted_bundles(
            &plan(command, &raw),
            &raw,
            &dirs,
            arborist_saves_lockfile,
            &npm("11.21.3"),
        );
        assert_eq!(
            matches!(out, Synthesis::Lockfile { .. }),
            synthesizes,
            "case {case}: {out:?}"
        );
    }
}

#[test]
fn shared_shadowed_packages_stay_and_orphaned_ones_fall_back() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());

    let mut shared: Value = serde_json::from_str(&lockfile(&json!({
        "node_modules/inner": { "version": "3.0.0", "dev": true },
    })))
    .unwrap();
    shared["packages"][""]["devDependencies"]["inner"] = json!("3.0.0");
    let packages = synthesized_packages(run(InstallCommand::Ci, &shared.to_string(), &entry));
    assert!(packages.contains_key("node_modules/inner"));
    assert!(packages.contains_key("node_modules/host/node_modules/inner"));

    let mut inert: Value = serde_json::from_str(&lockfile(&json!({
        "node_modules/inner": { "version": "3.0.0", "dev": true, "optional": true },
        "node_modules/wasm-only": {
            "version": "1.0.0", "dev": true, "optional": true, "cpu": ["wasm32"],
            "dependencies": { "inner": "3.0.0" },
        },
    })))
    .unwrap();
    inert["packages"][""]["optionalDependencies"] = json!({ "wasm-only": "1.0.0" });
    let inert_raw = inert.to_string();
    let mut inert_plan = plan(InstallCommand::Ci, &inert_raw);
    inert_plan
        .nodes
        .retain(|node| node.path != "node_modules/wasm-only");
    let dirs = BTreeMap::from([(BUNDLER, entry.as_path())]);
    let packages = synthesized_packages(synthesize_omitted_bundles(
        &inert_plan,
        &inert_raw,
        &dirs,
        false,
        &npm("11.21.3"),
    ));
    assert!(packages.contains_key("node_modules/host/node_modules/inner"));

    let orphaned = lockfile(&json!({
        "node_modules/inner": { "version": "1.0.0", "dev": true },
    }));
    assert_fallback(
        run(InstallCommand::Ci, &orphaned, &entry),
        "prune `node_modules/inner`",
    );
}

#[test]
fn bundles_replace_locked_packages_only_when_nothing_else_changes() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    let inner = "node_modules/host/node_modules/inner";

    let below = lockfile(&json!({
        "node_modules/host/node_modules/inner/node_modules/other": {
            "version": "1.0.0", "dev": true,
        },
    }));
    assert_fallback(run(InstallCommand::Ci, &below, &entry), "collides");
    let nested = lockfile(&json!({
        inner: { "version": "0.9.0", "dev": true },
        "node_modules/host/node_modules/inner/node_modules/other": {
            "version": "1.0.0", "dev": true,
        },
    }));
    assert_fallback(run(InstallCommand::Ci, &nested, &entry), "collides");
    let bundler = lockfile(&json!({
        inner: { "version": "0.9.0", "dev": true, "bundleDependencies": ["deep"] },
    }));
    assert_fallback(run(InstallCommand::Ci, &bundler, &entry), "collides");

    let orphans = lockfile(&json!({
        inner: { "version": "0.9.0", "dev": true, "dependencies": { "twig": "1.0.0" } },
        "node_modules/twig": { "version": "1.0.0", "dev": true },
    }));
    assert_fallback(
        run(InstallCommand::Ci, &orphans, &entry),
        "replaces a locked one that needs `node_modules/twig`",
    );
    let shared = lockfile(&json!({
        inner: { "version": "0.9.0", "dev": true },
        "node_modules/host/node_modules/other": {
            "version": "1.0.0", "dev": true, "dependencies": { "inner": "^0.9.0" },
        },
    }));
    assert_fallback(
        run(InstallCommand::Ci, &shared, &entry),
        "replaces a locked one that `node_modules/host/node_modules/other` needs",
    );

    for (spec, accepted) in [
        ("1.x", true),
        (">=1 <2", true),
        ("1.x || ^1.0.0", true),
        (">1.0.0 <2", false),
        ("^1.0.1", false),
        ("latest", false),
    ] {
        let beside = lockfile(&json!({
            inner: { "version": "1.0.2", "dev": true },
            "node_modules/host/node_modules/other": {
                "version": "1.0.0", "dev": true, "dependencies": { "inner": spec },
            },
        }));
        let out = run(InstallCommand::Ci, &beside, &entry);
        assert_eq!(
            matches!(out, Synthesis::Lockfile { .. }),
            accepted,
            "{spec}: {out:?}"
        );
    }

    let older = lockfile(&json!({
        inner: {
            "version": "0.9.0", "dev": true, "resolved": "https://r/inner-0.9.0.tgz",
            "dependencies": { "deep": "^1.0.0" },
        },
        "node_modules/host/node_modules/inner/node_modules/deep": {
            "version": "1.1.0", "dev": true, "resolved": "https://r/deep-1.1.0.tgz",
        },
    }));
    let out = run(InstallCommand::Ci, &older, &entry);
    let Synthesis::Lockfile { replaced, .. } = &out else {
        panic!("expected a synthesized lockfile, got {out:?}");
    };
    assert_eq!(
        replaced.iter().collect::<Vec<_>>(),
        [
            inner,
            "node_modules/host/node_modules/inner/node_modules/deep"
        ]
    );
    let packages = synthesized_packages(out);
    assert_eq!(packages[inner]["version"], "1.0.0");
    assert_eq!(packages[inner]["inBundle"], true);
    assert_eq!(packages[inner].get("resolved"), None);

    let mut disjoint: Value = serde_json::from_str(&lockfile(&json!({
        "node_modules/host/node_modules/other": { "version": "1.0.0", "dev": true },
    })))
    .unwrap();
    disjoint["packages"][BUNDLER]["dependencies"]["other"] = json!("1.0.0");
    let packages = synthesized_packages(run(InstallCommand::Ci, &disjoint.to_string(), &entry));
    assert!(packages.contains_key("node_modules/host/node_modules/other"));
    assert!(packages.contains_key(inner));
}

#[test]
fn a_replaced_package_gets_its_flags_from_its_neighbours_too() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    let inner = "node_modules/host/node_modules/inner";
    let mut lock: Value = serde_json::from_str(&lockfile(&json!({
        inner: { "version": "1.0.2", "dev": true },
        "node_modules/host/node_modules/other": {
            "version": "1.0.0", "dev": true, "dependencies": { "inner": "^1.0.0" },
        },
    })))
    .unwrap();
    lock["packages"][BUNDLER]["dependencies"] = json!({ "other": "1.0.0", "@s/scoped": "1.0.0" });
    lock["packages"][BUNDLER]["optionalDependencies"] = json!({ "inner": "1.0.0" });
    let packages = synthesized_packages(run(InstallCommand::Ci, &lock.to_string(), &entry));
    assert_eq!(packages[inner].get("optional"), None);
    assert_eq!(packages[inner]["dev"], true);

    let bundler = lock["packages"][BUNDLER].as_object_mut().unwrap();
    let optional = bundler.remove("optionalDependencies").unwrap();
    bundler.insert(
        "bundleDependencies".to_owned(),
        json!(["inner", "@s/scoped"]),
    );
    let packages = synthesized_packages(run(InstallCommand::Ci, &lock.to_string(), &entry));
    assert_eq!(packages[inner]["dev"], true);

    lock["packages"][BUNDLER]["dependencies"] = json!({ "@s/scoped": "1.0.0" });
    lock["packages"][BUNDLER]["optionalDependencies"] = optional;
    lock["packages"]
        .as_object_mut()
        .unwrap()
        .remove("node_modules/host/node_modules/other");
    let packages = synthesized_packages(run(InstallCommand::Ci, &lock.to_string(), &entry));
    assert_eq!(packages[inner]["optional"], true);
}

#[test]
fn flag_changes_and_extraneous_bundles_fall_back() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    write_pkg(
        &entry,
        "node_modules/@s/scoped",
        &json!({ "name": "@s/scoped", "version": "2.0.0", "dependencies": { "leaf": "1" } }),
    );
    let mut lock: Value = serde_json::from_str(&lockfile(&json!({
        "node_modules/leaf": { "version": "1.0.0", "dev": true },
    })))
    .unwrap();
    lock["packages"][""] = json!({
        "name": "app",
        "dependencies": { "host": "1.0.0" },
        "devDependencies": { "leaf": "1.0.0" },
    });
    lock["packages"][BUNDLER]
        .as_object_mut()
        .unwrap()
        .remove("dev");
    assert_fallback(
        run(InstallCommand::Ci, &lock.to_string(), &entry),
        "changes the dependency flags of `node_modules/leaf`",
    );

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    write_pkg(
        &entry,
        "node_modules/stray",
        &json!({ "name": "stray", "version": "1.0.0" }),
    );
    assert_fallback(
        run(InstallCommand::Ci, &lockfile(&json!({})), &entry),
        "`node_modules/host/node_modules/stray` is extraneous",
    );
}

#[test]
fn install_fields_of_old_npm_versions_stay_out_of_the_lockfile() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = bundler_entry(tmp.path());
    write_pkg(
        &entry,
        "node_modules/inner/node_modules/deep",
        &json!({
            "name": "deep", "version": "1.2.0", "_resolved": "https://r/deep.tgz",
            "_integrity": "sha512-x", "_hasShrinkwrap": true,
        }),
    );
    let packages = synthesized_packages(run(InstallCommand::Ci, &lockfile(&json!({})), &entry));
    assert_eq!(
        packages["node_modules/host/node_modules/inner/node_modules/deep"],
        json!({ "version": "1.2.0", "inBundle": true, "dev": true })
    );
}

#[test]
fn folder_commands_are_read_only_where_all_npm_versions_agree() {
    let deep = "node_modules/host/node_modules/inner/node_modules/deep";
    for (label, folder, bin, file, commands) in [
        (
            "a flat folder",
            "./tools",
            json!(null),
            "tools/run",
            Some("tools/run"),
        ),
        ("a missing folder", "absent", json!(null), "tools/run", None),
        (
            "`bin` wins",
            "tools",
            json!({ "run": "cli.js" }),
            "tools/other",
            Some("cli.js"),
        ),
    ] {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let entry = folder_commands_entry(tmp.path(), folder, &bin, file);
        let found = discover_bundled_packages(BUNDLER, &entry, &|| None).unwrap();
        let expected = commands.map(|target| ("run".to_owned(), target.to_owned()));
        assert_eq!(found[deep].bins, expected.into_iter().collect(), "{label}");
    }
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let entry = folder_commands_entry(tmp.path(), "tools", &json!(null), "tools/nested/run");
    let Err(reason) = discover_bundled_packages(BUNDLER, &entry, &|| None) else {
        panic!("npm 11.6.1 and later also link `nested`");
    };
    assert!(reason.contains("npm versions load differently"), "{reason}");
}

#[test]
fn an_empty_bin_field_hides_folder_commands_only_since_npm_11_6_1() {
    let deep = "node_modules/host/node_modules/inner/node_modules/deep";
    for bin in [
        json!({}),
        json!([]),
        json!({ "run": "" }),
        json!({ "run": 1 }),
    ] {
        for (version, commands) in [
            ("10.9.11", Some(vec![("run", "tools/nested/run")])),
            ("11.6.0", Some(vec![("run", "tools/nested/run")])),
            ("11.6.1", Some(vec![])),
            ("12.2.3", Some(vec![])),
            ("unknown", None),
        ] {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let entry = folder_commands_entry(tmp.path(), "./tools", &bin, "tools/nested/run");
            let config = npm(version);
            let step = || config.top_bin_dir_step();
            let found = discover_bundled_packages(BUNDLER, &entry, &step);
            let bins = found.ok().map(|found| found[deep].bins.clone());
            let expected = commands.map(|commands| {
                commands
                    .into_iter()
                    .map(|(name, target)| (name.to_owned(), target.to_owned()))
                    .collect()
            });
            assert_eq!(bins, expected, "npm {version}, bin {bin}");
        }
    }
}

fn folder_commands_entry(tmp: &Path, folder: &str, bin: &Value, file: &str) -> PathBuf {
    let entry = bundler_entry(tmp);
    let deep = "node_modules/inner/node_modules/deep";
    write_pkg(
        &entry,
        deep,
        &json!({
            "name": "deep", "version": "1.2.0", "bin": bin, "directories": { "bin": folder },
        }),
    );
    let file = entry.join(deep).join(file);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file.with_file_name("__proto__"), "").unwrap();
    fs::write(file, "").unwrap();
    entry
}

#[test]
fn a_bundled_package_npm_downloads_again_with_its_own_bundle_falls_back() {
    let bundling = json!({
        "name": "inner", "version": "1.0.0",
        "dependencies": { "deep": "1.0.0" }, "bundleDependencies": ["deep"],
    });
    let plain = json!({ "name": "inner", "version": "1.0.0" });
    for (label, needs_bundler, inner, has_deep, falls_back) in [
        ("npm counts it as bundled", false, &bundling, false, false),
        ("npm downloads it again", true, &bundling, false, true),
        (
            "the bundler has its bundle too",
            true,
            &bundling,
            true,
            false,
        ),
        ("it has no bundle", true, &plain, false, false),
    ] {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let dir = tmp.path().join("entry");
        write_pkg(&dir, "", &json!({ "name": "host", "version": "1.0.0" }));
        let peers = if needs_bundler {
            json!({ "host": "*" })
        } else {
            json!({})
        };
        write_pkg(
            &dir,
            "node_modules/@s/scoped",
            &json!({
                "name": "@s/scoped", "version": "1.0.0",
                "dependencies": { "inner": "1.0.0" }, "peerDependencies": peers,
            }),
        );
        write_pkg(&dir, "node_modules/inner", inner);
        if has_deep {
            write_pkg(
                &dir,
                "node_modules/inner/node_modules/deep",
                &json!({ "name": "deep", "version": "1.0.0" }),
            );
        }
        let mut lock: Value = serde_json::from_str(&lockfile(&json!({}))).unwrap();
        lock["packages"][BUNDLER]["dependencies"] = json!({ "@s/scoped": "1.0.0" });
        lock["packages"][BUNDLER]["bundleDependencies"] = json!(["@s/scoped"]);
        let out = run(InstallCommand::Ci, &lock.to_string(), &dir);
        assert_eq!(
            matches!(&out, Synthesis::Fallback(reason) if reason.contains("downloads it with a bundle")),
            falls_back,
            "{label}: {out:?}"
        );
        assert_eq!(
            matches!(out, Synthesis::Lockfile { .. }),
            !falls_back,
            "{label}"
        );
    }
}

#[test]
fn resolved_bundle_saves_preserve_ci_lockfiles_and_expand_installs() {
    use crate::eligibility::{
        Eligibility, IntegrityDirs, NpmRuntime, ProjectInputs, evaluate_resolving_here,
    };

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let entry = bundler_entry(&cwd);
    let dirs = BTreeMap::from([(BUNDLER, entry.as_path())]);
    let raw = lockfile(&json!({}));
    let lock: Value = serde_json::from_str(&raw).unwrap();
    let mut manifest = lock["packages"][""].clone();
    manifest["name"] = json!("renamed");
    manifest["version"] = json!("2.0.0");
    write_pkg(&cwd, "", &manifest);
    write_pkg(&cwd, "npm", &json!({"name":"npm","version":"11.21.3"}));
    let runtime = NpmRuntime {
        node_exec_path: PathBuf::new(),
        npm_dir: cwd.join("npm"),
        node_version: None,
    };
    fs::write(cwd.join("package-lock.json"), &raw).unwrap();
    for command in ["ci", "install"] {
        let result = evaluate_resolving_here(
            &ProjectInputs {
                cwd: &cwd,
                command: Some(command),
                npm_argv: &["--no-audit".to_owned()],
                platform: &Platform::new("linux", "x64", None::<String>),
                env: &BTreeMap::new(),
                home: Some(&cwd),
                runtime: Some(&runtime),
                dirs: &IntegrityDirs::default(),
                owned: &BTreeSet::new(),
            },
            Some(&raw),
        )
        .unwrap();
        let Eligibility::Eligible(mut plan) = result.decision else {
            panic!("{command}")
        };
        assert!(plan.is_resolved_here());
        let resolved = result.lockfile_raw.unwrap();
        let out = synthesize_omitted_bundles(
            &plan,
            &resolved,
            &dirs,
            plan.is_resolved_here(),
            &npm("11.21.3"),
        );
        let Synthesis::Lockfile { raw: expanded, .. } = out else {
            panic!("{out:?}")
        };
        let child = "node_modules/host/node_modules/inner";
        assert!(expanded.contains(child));
        let hidden = crate::hidden_lockfile::format_hidden_lockfile(
            &expanded,
            &plan,
            result.manifests.as_ref().unwrap(),
        )
        .unwrap();
        let hidden: Value = serde_json::from_str(&hidden).unwrap();
        let expected = if command == "ci" { &lock } else { &manifest };
        for key in ["name", "version"] {
            assert_eq!(hidden[key], expected[key], "{command} {key}");
        }
        plan.save_with_bundles(&expanded, &Default::default())
            .unwrap();
        for save in [plan.lockfile_save, plan.noop_lockfile_save] {
            if command == "ci" {
                assert!(save.is_none(), "{save:?}");
            } else {
                assert!(save.unwrap().contents.contains(child));
            }
        }
    }
}
