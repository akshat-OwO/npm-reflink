#![cfg(test)]

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use npm_reflink_core::{
    eligibility::{
        Eligibility, IneligibleReason, InstallCommand, IntegrityDirs, NpmConfig, NpmRuntime,
        OmitType, Plan, PlannedNodeKind, Platform, PrefetchSpec, evaluate_dir,
        evaluate_dir_all_reasons, evaluate_dir_with_integrity_dirs, group_reasons, split_npm_argv,
    },
    fast_path::{Deprecation, FastPathOptions, all_reasons, plan_deprecations},
    hidden_lockfile::format_hidden_lockfile,
    integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest},
    json_format::JsonFormat,
    lockfile::{Lockfile, Manifest, ProjectManifests},
    store::Integrity,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const ZERO_SRI: &str = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
const SRI_C: &str = "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA==";

fn j(src: &str) -> Value {
    serde_json::from_str(src).unwrap()
}

fn darwin() -> Platform {
    Platform::new("darwin", "arm64", None::<String>)
}

fn linux_glibc() -> Platform {
    Platform::new("linux", "x64", Some("glibc"))
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_fixture_lock_and_manifests(name: &str) -> (String, ProjectManifests<'static>) {
    let dir = fixtures_dir().join(name);
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    (raw, ProjectManifests::load_from_dir(&dir).unwrap())
}

fn empty_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn env_map(vars: &[(&str, &str)]) -> BTreeMap<String, String> {
    vars.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn owned_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn cfg_rc(rc: &str) -> NpmConfig {
    NpmConfig::from_sources(None, None, Some(rc), &empty_env(), darwin())
}

fn cfg_env(vars: &[(&str, &str)]) -> NpmConfig {
    NpmConfig::from_sources(None, None, None, &env_map(vars), darwin())
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(value).unwrap()),
    )
    .unwrap();
}

fn set_manifest_field(path: &Path, key: &str, value: Value) {
    let mut val: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    val[key] = value;
    write_json(path, &val);
}

fn set_lock_entry_field(lock_path: &Path, loc: &str, key: &str, value: Value) {
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(lock_path).unwrap()).unwrap();
    lock["packages"][loc][key] = value;
    write_json(lock_path, &lock);
}

fn typescript_copy() -> TempDir {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
    tmp
}

fn no_npm_runtime() -> NpmRuntime {
    NpmRuntime {
        node_exec_path: "/nonexistent-npm-reflink/bin/node".into(),
        npm_dir: "/nonexistent-npm-reflink/lib/node_modules/npm".into(),
        node_version: Some("v22.0.0".to_owned()),
    }
}

fn npm_runtime_with_version(version: &str) -> (TempDir, NpmRuntime) {
    let install = TempDir::new().unwrap();
    let npm_dir = install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        json!({"name": "npm", "version": version}).to_string(),
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    };
    (install, runtime)
}

fn modern_linked_npm_runtime(version: &str) -> (TempDir, NpmRuntime) {
    let (install, mut runtime) = npm_runtime_with_version(version);
    runtime.node_version = Some("v26.14.0".to_owned());
    let arb = runtime
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arb).unwrap();
    fs::write(arb.join("reify.js"), "#saveLinkedHiddenLockfile").unwrap();
    fs::write(
        arb.join("isolated-reifier.js"),
        "isUndeclaredWorkspaceLink peerDependenciesMeta",
    )
    .unwrap();
    fs::write(arb.join("rebuild.js"), "NODE_PATH").unwrap();
    (install, runtime)
}

fn reg_entry(name: &str, version: &str) -> Value {
    json!({
        "version": version,
        "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
        "integrity": ZERO_SRI,
    })
}

fn reg_entry_extra(name: &str, version: &str, extra: Value) -> Value {
    let mut e = reg_entry(name, version);
    e.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    e
}

fn extraneous_entry(name: &str, version: &str) -> Value {
    reg_entry_extra(name, version, j(r#"{"extraneous":true}"#))
}

fn eval_lock(
    cmd: &str,
    argv: &[&str],
    cfg: &NpmConfig,
    root_pkg: &Value,
    packages: Value,
) -> Eligibility {
    let pkg_s = root_pkg.to_string();
    let mut pkgs = packages.as_object().unwrap().clone();
    pkgs.entry(String::new()).or_insert_with(|| {
        let mut root_entry = root_pkg.clone();
        if let Some(obj) = root_entry.as_object_mut() {
            obj.remove("overrides");
        }
        root_entry
    });
    let lock_s = json!({
        "name": root_pkg.get("name").and_then(Value::as_str).unwrap_or("app"),
        "version": root_pkg.get("version").and_then(Value::as_str).unwrap_or("1.0.0"),
        "lockfileVersion": 3,
        "requires": true,
        "packages": pkgs,
    })
    .to_string();
    let lock = Lockfile::parse(&lock_s).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: Manifest::parse(&pkg_s).unwrap(),
        workspaces: BTreeMap::new(),
    };
    Eligibility::evaluate(cmd, argv, cfg, &lock, &manifests)
}

fn eval_dir_rt(
    dir: &Path,
    argv: &[&str],
    platform: Platform,
    env: &BTreeMap<String, String>,
    runtime: Option<&NpmRuntime>,
) -> Eligibility {
    evaluate_dir(dir, &owned_args(argv), platform, env, None, runtime)
}

fn eval_ci(dir: &Path) -> Eligibility {
    eval_dir_rt(
        dir,
        &["ci"],
        darwin(),
        &empty_env(),
        Some(&no_npm_runtime()),
    )
}

fn eval_with_npm(dir: &Path, npm_version: &str, argv: &[&str]) -> Eligibility {
    let (_d, rt) = npm_runtime_with_version(npm_version);
    eval_dir_rt(dir, argv, linux_glibc(), &empty_env(), Some(&rt))
}

fn eval_all(dir: &Path, argv: &[&str], rt: Option<&NpmRuntime>) -> Vec<IneligibleReason> {
    evaluate_dir_all_reasons(
        dir,
        None,
        &owned_args(argv),
        darwin(),
        &empty_env(),
        None,
        rt,
    )
    .0
}

fn planned_paths(decision: &Eligibility) -> BTreeSet<String> {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    plan.nodes.iter().map(|n| n.path.clone()).collect()
}

fn manifest_extension_detail(decision: &Eligibility) -> Option<String> {
    match decision {
        Eligibility::Ineligible(IneligibleReason::ManifestExtension { detail }) => {
            Some(detail.clone())
        }
        _ => None,
    }
}

fn monorepo_plan_paths(
    dir: &Path,
    env: &BTreeMap<String, String>,
    runtime: &NpmRuntime,
) -> BTreeSet<String> {
    planned_paths(&eval_dir_rt(dir, &["ci"], darwin(), env, Some(runtime)))
}

fn assert_unsupported_config(decision: &Eligibility, expected_key: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { key, .. }) if key == expected_key),
        "expected UnsupportedConfigOption({expected_key}), got {decision:?}"
    );
}

fn assert_invalid_config(decision: &Eligibility, expected_key: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::InvalidConfig { key, .. }) if key == expected_key),
        "expected InvalidConfig({expected_key}), got {decision:?}"
    );
}

fn assert_out_of_sync(decision: &Eligibility, expected_path: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, .. }) if path == expected_path),
        "expected ManifestOutOfSync({expected_path}), got {decision:?}"
    );
}

fn assert_incompatible_engine(decision: &Eligibility, expected_path: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { path, .. }) if path == expected_path),
        "expected IncompatibleEngine({expected_path}), got {decision:?}"
    );
}

fn assert_unsupported_flag(decision: &Eligibility) {
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
        ),
        "expected UnsupportedFlag, got {decision:?}"
    );
}

fn fast_path_opts(
    cwd: PathBuf,
    npm_major: Option<u32>,
    argv: &[&str],
    env: BTreeMap<String, String>,
    home: PathBuf,
    rt: NpmRuntime,
) -> FastPathOptions {
    FastPathOptions {
        cwd,
        npm_major,
        command: None,
        npm_argv: owned_args(argv),
        platform: darwin(),
        env,
        home: Some(home),
        runtime: Some(rt),
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
    }
}

// ============================================================================
// Golden Fixture Tests
// ============================================================================

#[test]
fn golden_typescript_is_eligible_and_filters_platforms_deterministically() {
    let (raw, manifests) = load_fixture_lock_and_manifests("typescript");
    let lock = Lockfile::parse(&raw).unwrap();

    // Verify zero-copy borrowing on the real TypeScript lockfile.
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

    // Determinism and `install` across darwin + linux.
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
    let git = "git+https://github.com/example/my-git-pkg.git#semver:^1.0.0";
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
            detail: format!("incoming dependency spec `{git}` is a Git semver range"),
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
            "non-registry resolved: incoming dependency spec `git+https://github.com/example/my-git-pkg.git#semver:^1.0.0` is a Git semver range: 1 lockfile entry: node_modules/my-git-pkg",
            "missing integrity: no integrity memo, and npm's cache directory is unknown: 7 lockfile entries: node_modules/no-meta-a, node_modules/no-meta-b, node_modules/no-meta-c, node_modules/no-meta-d, node_modules/no-meta-e, and 2 more",
        ]
    );
}

// ============================================================================
// CLI Command, Safe Flag Allowlist & Config Precedence Tests
// ============================================================================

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
        "--fund",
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
        ("--install-strategy=shallow", "shallow"),
    ] {
        assert_eq!(
            Eligibility::evaluate("ci", &[flag], &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
                strategy: strategy.to_owned()
            })
        );
    }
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

    // `os` override and `color` config reach the plan.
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
            && !p_win.color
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
    assert!(p_col.color);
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

    // Scoped registry mismatch, indeterminate IDNA rewrite, and orphan entry under `allow-remote=none`.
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

    // `allow-scripts` via CLI/env falls back; supported script-policy keys reach Plan.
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

// ============================================================================
// Platform Filtering, Optional Sets, Omit (`devOptional`), Non-Registry, Manifest Sync
// ============================================================================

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
fn rejects_workspace_manifest_drift_and_untracked_workspace() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    assert!(eval_ci(tmp.path()).is_eligible());

    let pkg_a = tmp.path().join("packages/pkg-a/package.json");
    let orig = fs::read_to_string(&pkg_a).unwrap();
    fs::write(&pkg_a, orig.replace("^1.3.0", "^1.4.0")).unwrap();
    assert_out_of_sync(&eval_ci(tmp.path()), "packages/pkg-a");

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

// ============================================================================
// Overrides, Workspace Globs, Global Config & Manifest Extensions
// ============================================================================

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

    // Installed Arborist files take precedence over package.json semver.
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

    // `ignore-extension=true` still hashes root file; Arborist backport probe enables on npm 11; dangling symlink falls back.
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

    let eval = |rt: &NpmRuntime| eval_dir_rt(tmp.path(), &["ci"], darwin(), &empty_env(), Some(rt));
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

// ============================================================================
// Git Dependencies, `legacy-peer-deps`, Prefetch & Bundled Dependencies
// ============================================================================

const GIT_RESOLVED: &str =
    "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";
const GIT_SPEC: &str =
    "git+https://github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";

fn write_git_project(dir: &Path, spec: &str, resolved: &str, transitive: bool) {
    let root_deps = if transitive {
        json!({"via": "^1.0.0"})
    } else {
        json!({"my-git-pkg": spec})
    };
    let mut packages = json!({
        "": {"name": "app", "version": "1.0.0", "dependencies": root_deps},
        "node_modules/my-git-pkg": {"version": "1.0.0", "resolved": resolved, "license": "MIT"},
    });
    if transitive {
        packages["node_modules/via"] = reg_entry_extra(
            "via",
            "1.0.0",
            json!({"dependencies": {"my-git-pkg": spec}}),
        );
    }
    write_json(
        &dir.join("package.json"),
        &json!({"name": "app", "version": "1.0.0", "dependencies": root_deps}),
    );
    write_json(
        &dir.join("package-lock.json"),
        &json!({"name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
}

fn eval_git(dir: &Path, npm_version: &str, env: &[(&str, &str)]) -> Eligibility {
    eval_dir_rt(
        dir,
        &["ci"],
        darwin(),
        &env_map(env),
        Some(&npm_runtime_with_version(npm_version).1),
    )
}

fn git_node(decision: &Eligibility) -> (String, bool) {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible: {decision:?}")
    };
    plan.nodes
        .iter()
        .find_map(|n| match &n.kind {
            PlannedNodeKind::Git {
                resolved,
                root_dependency,
                ..
            } => Some((resolved.clone(), *root_dependency)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn an_entry_without_a_sha512_behind_a_git_dependency_is_not_fetched_first() {
    let tmp = TempDir::new().unwrap();
    write_git_project(tmp.path(), GIT_SPEC, GIT_RESOLVED, true);
    let sha1 = format!("sha1-{}=", "A".repeat(27));
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/via",
        "integrity",
        json!(sha1),
    );
    let (_npm, rt) = modern_linked_npm_runtime("11.21.3");
    for npmrc in ["", "install-strategy=linked\n"] {
        fs::write(tmp.path().join(".npmrc"), npmrc).unwrap();
        for fetch_misses in [false, true] {
            let dirs = IntegrityDirs {
                store_dir: Some(tmp.path().join("store")),
                cacache_dir: Some(tmp.path().join("_cacache")),
                fetch_misses,
                ..IntegrityDirs::default()
            };
            let dec = evaluate_dir_with_integrity_dirs(
                tmp.path(),
                None,
                &owned_args(&["ci"]),
                darwin(),
                &empty_env(),
                None,
                Some(&rt),
                &dirs,
            )
            .decision;
            assert!(
                matches!(&dec, Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity { path, integrity, .. }) if path == "node_modules/via" && *integrity == sha1)
            );
        }
    }
}

#[test]
fn git_entries_are_planned_as_npm_would_fetch_them() {
    let project = TempDir::new().unwrap();
    write_git_project(project.path(), GIT_SPEC, GIT_RESOLVED, false);
    for ver in ["10.9.9", "11.6.2"] {
        assert_eq!(
            git_node(&eval_git(project.path(), ver, &[])),
            (GIT_RESOLVED.to_owned(), true)
        );
    }
    assert_unsupported_config(&eval_git(project.path(), "12.2.3", &[]), "allow-git");
    for mode in ["all", "root"] {
        assert_eq!(
            git_node(&eval_git(
                project.path(),
                "12.2.3",
                &[("npm_config_allow_git", mode)]
            )),
            (GIT_RESOLVED.to_owned(), true)
        );
    }

    let transitive = TempDir::new().unwrap();
    write_git_project(transitive.path(), GIT_SPEC, GIT_RESOLVED, true);
    assert_eq!(
        git_node(&eval_git(transitive.path(), "11.6.2", &[])),
        (GIT_RESOLVED.to_owned(), false)
    );
    assert_unsupported_config(
        &eval_git(
            transitive.path(),
            "12.2.3",
            &[("npm_config_allow_git", "root")],
        ),
        "allow-git",
    );

    for spec in [
        "github:example/my-git-pkg",
        "example/my-git-pkg#main",
        "git+ssh://git@github.com:example/my-git-pkg.git",
        "git://github.com/example/my-git-pkg.git",
    ] {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), spec, GIT_RESOLVED, false);
        assert_eq!(
            git_node(&eval_git(dir.path(), "11.6.2", &[])).0,
            GIT_RESOLVED,
            "{spec}"
        );
    }
    set_lock_entry_field(
        &project.path().join("package-lock.json"),
        "node_modules/my-git-pkg",
        "integrity",
        json!(ZERO_SRI),
    );
    let Eligibility::Eligible(plan) = eval_git(project.path(), "11.6.2", &[]) else {
        panic!("expected eligible")
    };
    assert_eq!(
        plan.nodes[0].kind,
        PlannedNodeKind::Git {
            resolved: GIT_RESOLVED.to_owned(),
            integrity: Some(ZERO_SRI.to_owned()),
            root_dependency: true
        }
    );
}

#[test]
fn git_entries_npm_might_handle_differently_fall_back() {
    let sha256 = "0123456789abcdef".repeat(4);
    let sha256_resolved = format!("git+ssh://git@github.com/example/my-git-pkg.git#{sha256}");
    type GitCase<'a> = (
        &'a str,
        String,
        String,
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
    );
    let cases: [GitCase<'_>; 11] = [
        ("SHA-256 on npm 10", "github:example/my-git-pkg".into(), sha256_resolved.clone(), "10.9.9", &[], "SHA-256"),
        ("other commit", GIT_SPEC.replace("0123", "fedc"), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("upper-case commit", "git+https://github.com/example/my-git-pkg.git#0123456789ABCDEF0123456789ABCDEF01234567".into(), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("other hosted repo", "github:example/other-pkg".into(), GIT_RESOLVED.into(), "11.6.2", &[], "may name another repository"),
        ("other local repo", "git+file:///tmp/repo-b".into(), "git+file:///tmp/repo-a#0123456789abcdef0123456789abcdef01234567".into(), "11.6.2", &[], "may name another repository"),
        ("explicit port", "git+ssh://git@github.com:22/example/my-git-pkg.git".into(), GIT_RESOLVED.into(), "11.6.2", &[], "may name another repository"),
        ("semver range", "github:example/my-git-pkg#semver:^1.0.0".into(), GIT_RESOLVED.into(), "11.6.2", &[], "semver range"),
        ("path spec", "./my-git-pkg".into(), GIT_RESOLVED.into(), "11.6.2", &[], "not a Git spec"),
        ("unpinned resolved", GIT_SPEC.into(), "git+ssh://git@github.com/example/my-git-pkg.git#main".into(), "11.6.2", &[], "Git dependency"),
        ("replace-registry-host=always", GIT_SPEC.into(), GIT_RESOLVED.into(), "11.6.2", &[("npm_config_replace_registry_host", "always")], "replace-registry-host"),
        ("allow-git=none", GIT_SPEC.into(), GIT_RESOLVED.into(), "11.6.2", &[("npm_config_allow_git", "none")], "allow-git"),
    ];
    for (what, spec, resolved, ver, env, needle) in cases {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), &spec, &resolved, false);
        let Eligibility::Ineligible(reason) = eval_git(dir.path(), ver, env) else {
            panic!("{what}: expected fallback")
        };
        assert!(reason.to_string().contains(needle), "{what}: {reason}");
    }
    let dir = TempDir::new().unwrap();
    write_git_project(
        dir.path(),
        &format!("github:example/my-git-pkg#{sha256}"),
        &sha256_resolved,
        false,
    );
    assert_eq!(
        git_node(&eval_git(dir.path(), "11.6.2", &[])).0,
        sha256_resolved
    );
}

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

    // Peer-only entry pruned & prod-peer-backed dep flag change both fall back.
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

    // `devOptional` matches `calcDepFlags`, and overrides on peer edges are ignored only under `legacy-peer-deps`.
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
        allow_remote_all,
        is_root: false,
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

    assert!(
        pf_for(
            &root,
            pub_pkgs,
            Some("registry=https://mirror.example/npm/\nreplace-registry-host=always"),
            11
        )
        .is_empty()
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
        matches!(&by_path["node_modules/bundler-reg/node_modules/inner-a"].kind, PlannedNodeKind::Bundled { bundler, resolved: None, integrity: None } if bundler == "node_modules/bundler-reg")
    );
    assert!(
        matches!(&by_path["node_modules/bundler-reg/node_modules/inner-a/node_modules/deep-leaf"].kind, PlannedNodeKind::Bundled { bundler, .. } if bundler == "node_modules/bundler-reg")
    );
    assert!(
        matches!(&by_path["node_modules/bundler-reg/node_modules/@demo/inner-b"].kind, PlannedNodeKind::Bundled { bundler, resolved: Some(_), integrity: Some(_) } if bundler == "node_modules/bundler-reg")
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

    // `all_reasons` on orphan `inBundle: true` reports ONLY `BundledDependency`, never `MissingIntegrity`.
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

// ============================================================================
// Workspace Override Forwarding, Engines & `devEngines`
// ============================================================================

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

    // Root, workspace, unknown Node version, and Gutenberg Node 26.14 vs Node 22.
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
    for on_fail in [None, Some("error"), Some("download"), Some("warn")] {
        let mut rule = j(r#"{"name":"node","version":">=99.0.0"}"#);
        if let Some(m) = on_fail {
            rule["onFail"] = json!(m);
        }
        assert!(
            matches!(eval_patch(json!({"devEngines": {"runtime": rule}}), &cfg), Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { ref engine, .. }) if engine == "runtime")
        );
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

// ============================================================================
// Extraneous Entries, Lockfile Saves, Unnormalized Bins & Deprecations
// ============================================================================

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

    // Modeled root `license` + `directories.bin` + workspace `postinstall` stay eligible.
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

    // `bundleDependencies: true` falls back; normalized `funding`/optional stays eligible; read-only lockfile falls back.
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
                let msg = pkgs
                    .get(plan.source_lockfile_path(&n.path))?
                    .get("deprecated")?
                    .as_str()
                    .filter(|m| !m.is_empty())?;
                let id = n
                    .version
                    .as_ref()
                    .map_or_else(|| "undefined".to_owned(), |v| format!("{}@{v}", n.name));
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

    // Unnamed/scoped folder derives top-level `name`; mismatched `name` or missing v2 `dependencies` falls back.
    let root = TempDir::new().unwrap();
    let tab_pkg = "{\n\t\"dependencies\": {\n\t\t\"is-number\": \"7.0.0\"\n\t}\n}\n";
    let unnamed_lock = "{\n  \"name\": \"unnamed-proj\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"dependencies\": {\n        \"is-number\": \"7.0.0\"\n      }\n    },\n    \"node_modules/is-number\": {\n      \"version\": \"7.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz\",\n      \"integrity\": \"sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==\"\n    }\n  }\n}\n";
    for (folder, lock_name, ok) in [
        ("unnamed-proj", "unnamed-proj", true),
        ("@myscope/proj", "@myscope/proj", true),
        ("bad-name", "stale-name", false),
    ] {
        let p = root.path().join(folder);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("package.json"), tab_pkg).unwrap();
        fs::write(
            p.join("package-lock.json"),
            unnamed_lock.replace("unnamed-proj", lock_name),
        )
        .unwrap();
        assert_eq!(
            eval_with_npm(&p, "11.21.3", &["install"]).is_eligible(),
            ok,
            "{folder}"
        );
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

// ============================================================================
// Post-Resolve, In-Place Blockers, Non-Workspace File Links & Remote Tarballs
// ============================================================================

#[test]
fn resolvable_install_and_resolved_lockfile() {
    let eval = |dir: &Path, argv: &[&str], resolved: Option<&str>| {
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &owned_args(argv),
            darwin(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs {
                resolved_lockfile: resolved.map(Arc::from),
                ..IntegrityDirs::default()
            },
        )
    };
    let oos = fixtures_dir().join("out-of-sync");
    let ev = eval(&oos, &["install"], None);
    assert!(
        matches!(
            ev.decision,
            Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
        ) && ev.resolvable
    );
    assert!(
        !eval(&oos, &["ci"], None).resolvable
            && !eval(&oos, &["install", "--force"], None).resolvable
            && !eval(&oos, &["install", "lodash@4"], None).resolvable
    );

    let tmp = typescript_copy();
    let lp = tmp.path().join("package-lock.json");
    let lock_raw = fs::read_to_string(&lp).unwrap();
    fs::remove_file(&lp).unwrap();
    let missing = eval(tmp.path(), &["install"], None);
    assert!(
        matches!(
            missing.decision,
            Eligibility::Ineligible(IneligibleReason::MissingLockfile { .. })
        ) && missing.resolvable
    );
    let resolved = eval(tmp.path(), &["install"], Some(&lock_raw));
    assert!(resolved.decision.is_eligible() && !resolved.resolvable && !lp.exists());

    let stale = fs::read_to_string(oos.join("package-lock.json")).unwrap();
    let again = eval(&oos, &["install"], Some(&stale));
    assert!(!again.decision.is_eligible() && !again.resolvable);
}

#[test]
fn in_place_blockers_keep_an_existing_tree_with_npm() {
    let eval = |dir: &Path| {
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &owned_args(&["install"]),
            darwin(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs::default(),
        )
    };
    const ORPHAN: &str = "node_modules/lost/node_modules/orphan";
    for (path, entry) in [
        (
            "node_modules/tool",
            reg_entry_extra("tool", "1.0.0", j(r#"{"bin":{"tool":"./cli.js"}}"#)),
        ),
        (ORPHAN, extraneous_entry("orphan", "1.0.0")),
    ] {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("out-of-sync"), tmp.path());
        let lp = tmp.path().join("package-lock.json");
        let mut lock: Value = serde_json::from_str(&fs::read_to_string(&lp).unwrap()).unwrap();
        lock["packages"][path] = entry.clone();
        write_json(&lp, &lock);
        assert!(eval(tmp.path()).resolvable);
        fs::create_dir(tmp.path().join("node_modules")).unwrap();
        assert!(eval(tmp.path()).resolvable);

        let hidden = tmp.path().join("node_modules/.package-lock.json");
        write_json(
            &hidden,
            &json!({"name": "x", "lockfileVersion": 3, "requires": true, "packages": {path: entry}}),
        );
        let listing = eval(tmp.path());
        assert_eq!(listing.resolvable, path != ORPHAN);
        write_json(
            &hidden,
            &j(r#"{"name":"x","lockfileVersion":3,"requires":true,"packages":{}}"#),
        );
        assert!(eval(tmp.path()).resolvable);
    }
}

#[test]
fn non_workspace_file_links_and_targets_outside_node_modules() {
    let base_lock = || {
        j(
            r#"{"name":"root","lockfileVersion":3,"requires":true,"packages":{"":{"name":"root","workspaces":["packages/*"]},"node_modules/@demo/api":{"resolved":"packages/api","link":true},"node_modules/@demo/code":{"resolved":"vendor/code","link":true},"packages/api":{"name":"@demo/api","version":"1.0.0","devDependencies":{"@demo/code":"file:../../vendor/code"}},"vendor/code":{"name":"@demo/code","version":"0.1.0","dev":true,"bin":{"demo-code":"bin/cli.js"}}}}"#,
        )
    };
    let setup = || {
        let tmp = TempDir::new().unwrap();
        write_json(
            &tmp.path().join("package.json"),
            &j(r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#),
        );
        write_json(
            &tmp.path().join("packages/api/package.json"),
            &j(
                r#"{"name":"@demo/api","version":"1.0.0","devDependencies":{"@demo/code":"file:../../vendor/code"}}"#,
            ),
        );
        write_json(
            &tmp.path().join("vendor/code/package.json"),
            &j(r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"}}"#),
        );
        fs::create_dir_all(tmp.path().join("vendor/code/bin")).unwrap();
        fs::write(
            tmp.path().join("vendor/code/bin/cli.js"),
            "#!/usr/bin/env node\n",
        )
        .unwrap();
        write_json(&tmp.path().join("package-lock.json"), &base_lock());
        tmp
    };
    let eval = |d: &Path, extra: &[&str]| {
        let mut args = vec!["ci", "--ignore-scripts"];
        args.extend_from_slice(extra);
        eval_dir_rt(d, &args, darwin(), &empty_env(), Some(&no_npm_runtime()))
    };

    let tmp = setup();
    let Eligibility::Eligible(plan) = eval(tmp.path(), &[]) else {
        panic!("expected eligible")
    };
    let link = plan
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/@demo/code")
        .unwrap();
    assert!(
        matches!(&link.kind, PlannedNodeKind::Link { link_target } if link_target == "vendor/code")
    );
    assert!(
        link.dev
            && link.bins.get("demo-code").map(String::as_str) == Some("bin/cli.js")
            && !plan.nodes.iter().any(|n| n.path == "vendor/code")
    );
    let Eligibility::Eligible(omit) = eval(tmp.path(), &["--omit=dev"]) else {
        panic!("expected eligible")
    };
    assert!(
        omit.omitted.contains("node_modules/@demo/code") && omit.omitted.contains("vendor/code")
    );

    // Metadata/name/version/dep drift falls back even under `--omit=dev`.
    for (patch, field) in [
        (r#"{"license":"MIT"}"#, "license"),
        (r#"{"funding":"https://x.test"}"#, "funding"),
        (r#"{"engines":{"node":">=18"}}"#, "engines"),
        (r#"{"scripts":{"postinstall":"x"}}"#, "hasInstallScript"),
        (r#"{"dependencies":{"extra":"1.0.0"}}"#, "dependencies"),
        (r#"{"name":"@demo/wrong"}"#, "name"),
        (r#"{"version":"0.2.0"}"#, "version"),
    ] {
        let t = setup();
        let mut m =
            j(r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"}}"#);
        m.as_object_mut()
            .unwrap()
            .extend(j(patch).as_object().unwrap().clone());
        write_json(&t.path().join("vendor/code/package.json"), &m);
        for args in [&[][..], &["--omit=dev"]] {
            assert!(
                matches!(eval(t.path(), args), Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, ref detail }) if path == "vendor/code" && detail.contains(field)),
                "{field}"
            );
        }
    }

    // Equal normalized metadata stays eligible; incompatible `os` / strict `engines` fall back.
    let t = setup();
    write_json(
        &t.path().join("vendor/code/package.json"),
        &j(
            r#"{"name":"@demo/code","version":"0.1.0","bin":{"demo-code":"bin/cli.js"},"license":{"type":"MIT","url":"https://x.test"},"funding":"https://f.test","engines":{}}"#,
        ),
    );
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "vendor/code",
        "license",
        json!("MIT"),
    );
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "vendor/code",
        "funding",
        j(r#"{"url":"https://f.test"}"#),
    );
    assert!(eval(t.path(), &[]).is_eligible());

    let t = setup();
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "os",
        j(r#"["win32"]"#),
    );
    assert!(
        matches!(eval(t.path(), &[]), Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. }) if path == "vendor/code")
    );
    let t = setup();
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "engines",
        j(r#"{"node":">=999.0.0"}"#),
    );
    assert_incompatible_engine(&eval(t.path(), &["--engine-strict"]), "vendor/code");

    // Directory spec validation: `link:`, `npm:...file:`, wrong target fall back; `FILE:` passes.
    for (spec, ok) in [
        ("link:../../vendor/code", false),
        ("npm:@demo/code@file:../../vendor/code", false),
        ("file:../../vendor/other", false),
        ("FILE:../../vendor/code", true),
    ] {
        let t = setup();
        set_manifest_field(
            &t.path().join("packages/api/package.json"),
            "devDependencies",
            json!({"@demo/code": spec}),
        );
        set_lock_entry_field(
            &t.path().join("package-lock.json"),
            "packages/api",
            "devDependencies",
            json!({"@demo/code": spec}),
        );
        assert_eq!(eval(t.path(), &[]).is_eligible(), ok, "{spec}");
    }

    // Nested `node_modules`, stray unlinked entry, escaping path, missing/file/outside-symlink target.
    let t = setup();
    let mut with_nm = base_lock();
    with_nm["packages"]["vendor/code"]["dependencies"] = j(r#"{"sub":"1.0.0"}"#);
    with_nm["packages"]["vendor/code/node_modules/sub"] =
        reg_entry_extra("sub", "1.0.0", j(r#"{"dev":true}"#));
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "dependencies",
        j(r#"{"sub":"1.0.0"}"#),
    );
    write_json(&t.path().join("package-lock.json"), &with_nm);
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));

    let t = setup();
    let mut stray = base_lock();
    stray["packages"]["vendor/unlinked"] = j(r#"{"name":"stray","version":"1.0.0"}"#);
    write_json(&t.path().join("package-lock.json"), &stray);
    assert!(
        matches!(eval(t.path(), &[]), Eligibility::Ineligible(IneligibleReason::InvalidLocation { ref path, .. } | IneligibleReason::ExtraneousPackage { ref path, .. }) if path == "vendor/unlinked")
    );

    let t = setup();
    set_lock_entry_field(
        &t.path().join("package-lock.json"),
        "node_modules/@demo/code",
        "resolved",
        json!("../outside/code"),
    );
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::InvalidLocation { .. })
    ));

    let t = setup();
    fs::remove_dir_all(t.path().join("vendor/code")).unwrap();
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    fs::write(t.path().join("vendor/code"), b"not-a-dir").unwrap();
    assert!(matches!(
        eval(t.path(), &[]),
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    #[cfg(unix)]
    {
        fs::remove_file(t.path().join("vendor/code")).unwrap();
        let outside = TempDir::new().unwrap();
        write_json(
            &outside.path().join("package.json"),
            &j(r#"{"name":"@demo/code","version":"0.1.0"}"#),
        );
        std::os::unix::fs::symlink(outside.path(), t.path().join("vendor/code")).unwrap();
        assert!(matches!(
            eval(t.path(), &[]),
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ));
    }

    // Link target loads its `devDependencies` (rejected under `allow-directory=root`); non-top registry `devDependencies` ignored.
    let t = setup();
    write_json(
        &t.path().join("vendor/extra/package.json"),
        &j(r#"{"name":"extra","version":"2.0.0"}"#),
    );
    set_manifest_field(
        &t.path().join("vendor/code/package.json"),
        "devDependencies",
        j(r#"{"extra":"file:../extra"}"#),
    );
    set_manifest_field(
        &t.path().join("package.json"),
        "dependencies",
        j(r#"{"reg":"1.0.0"}"#),
    );
    let mut lock_dev = base_lock();
    lock_dev["packages"][""]["dependencies"] = j(r#"{"reg":"1.0.0"}"#);
    lock_dev["packages"]["node_modules/reg"] = reg_entry_extra(
        "reg",
        "1.0.0",
        j(r#"{"devDependencies":{"ghost":"1.0.0"}}"#),
    );
    lock_dev["packages"]["vendor/code"]["devDependencies"] = j(r#"{"extra":"file:../extra"}"#);
    lock_dev["packages"]["node_modules/extra"] = j(r#"{"resolved":"vendor/extra","link":true}"#);
    lock_dev["packages"]["vendor/extra"] = j(r#"{"version":"2.0.0","dev":true}"#);
    write_json(&t.path().join("package-lock.json"), &lock_dev);
    assert!(eval_with_npm(t.path(), "12.2.3", &["ci"]).is_eligible());
    fs::write(t.path().join(".npmrc"), "allow-directory=root\n").unwrap();
    assert_unsupported_config(
        &eval_with_npm(t.path(), "12.2.3", &["ci"]),
        "allow-directory",
    );
}

#[test]
fn remote_https_tarballs_with_sha512_respect_allow_remote_and_guards() {
    let url = "https://cdn.example.com/pkg/pkg-1.0.0.tgz";
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": url}});
    let pkgs =
        json!({"node_modules/pkg": {"version": "1.0.0", "resolved": url, "integrity": ZERO_SRI}});

    for (rc, ver, ok) in [
        ("", "12.2.3", false),
        ("allow-remote=none\n", "12.2.3", false),
        ("allow-remote=root\n", "12.2.3", true),
        ("allow-remote=all\n", "12.2.3", true),
        ("", "11.21.3", true),
        ("", "10.9.11", true),
    ] {
        let res = eval_lock(
            "ci",
            &[],
            &cfg_rc(rc).with_npm_version(ver),
            &root,
            pkgs.clone(),
        );
        if ok {
            let Eligibility::Eligible(p) = res else {
                panic!("rc={rc:?} npm={ver}")
            };
            let spec = p.prefetch.get("node_modules/pkg").unwrap();
            assert!(!spec.allow_remote_all && spec.is_root);
        } else {
            assert_unsupported_config(&res, "allow-remote");
        }
    }

    let tr_root =
        json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": url, "mid": "1.0.0"}});
    let tr_pkgs = json!({
        "node_modules/mid": reg_entry_extra("mid", "1.0.0", json!({"dependencies": {"pkg": url}})),
        "node_modules/pkg": {"version": "1.0.0", "resolved": url, "integrity": ZERO_SRI},
    });
    assert_unsupported_config(
        &eval_lock(
            "ci",
            &[],
            &cfg_rc("allow-remote=root\n").with_npm_version("12.2.3"),
            &tr_root,
            tr_pkgs.clone(),
        ),
        "allow-remote",
    );
    let cfg_all = cfg_rc("allow-remote=all\n").with_npm_version("12.2.3");
    assert!(eval_lock("ci", &[], &cfg_all, &tr_root, tr_pkgs).is_eligible());

    for (req, res_url, int, ok) in [
        (
            "http://cdn.example.com/p.tgz",
            "http://cdn.example.com/p.tgz",
            Some(ZERO_SRI),
            false,
        ),
        (url, url, None, false),
        (url, url, Some("sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA="), false),
        (
            "https://cdn.example.com/p.tgz#deadbeef",
            "https://cdn.example.com/p.tgz#deadbeef",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/p.git",
            "https://cdn.example.com/p.git",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/dl?v=2",
            "https://cdn.example.com/dl?v=1",
            Some(ZERO_SRI),
            false,
        ),
        (
            "https://cdn.example.com/dl?v=2",
            "https://cdn.example.com/dl?v=2",
            Some(ZERO_SRI),
            true,
        ),
        (
            "https://alice@cdn.example.com/p.tgz",
            "https://bob@cdn.example.com/p.tgz",
            Some(ZERO_SRI),
            false,
        ),
        (
            "npm:pkg@https://cdn.example.com/pkg/pkg-1.0.0.tgz",
            url,
            Some(ZERO_SRI),
            false,
        ),
    ] {
        let mut entry = json!({"version": "1.0.0", "resolved": res_url});
        if let Some(i) = int {
            entry["integrity"] = json!(i);
        }
        let r = json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": req}});
        assert_eq!(
            eval_lock("ci", &[], &cfg_all, &r, json!({"node_modules/pkg": entry})).is_eligible(),
            ok,
            "{req}"
        );
    }
}

// ============================================================================
// Engine Warnings, Recomputed Flags, Invalid Edges, Top Metadata & Script Policy
// ============================================================================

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
                .iter()
                .all(|w| w.node.as_deref() == Some("v22.0.0"))
        );
        plan.engine_warnings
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

    // `npm install` with recomputed flags is resolvable and takes the resolved lockfile on post-resolve.
    let (_d, rt) = npm_runtime_with_version("12.2.3");
    let ev = evaluate_dir_with_integrity_dirs(
        dir.path(),
        None,
        &owned_args(&["install"]),
        linux_glibc(),
        &empty_env(),
        None,
        Some(&rt),
        &IntegrityDirs::default(),
    );
    assert!(
        matches!(
            ev.decision,
            Eligibility::Ineligible(IneligibleReason::DependencyFlags { .. })
        ) && ev.resolvable
    );
    let dirs = IntegrityDirs {
        resolved_lockfile: Some(Arc::from(text.as_str())),
        ..IntegrityDirs::default()
    };
    assert!(
        evaluate_dir_with_integrity_dirs(
            dir.path(),
            None,
            &owned_args(&["install"]),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&rt),
            &dirs
        )
        .decision
        .is_eligible()
    );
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
        assert!(eval_with_npm(d.path(), "12.2.3", &["ci"]).is_eligible());
        assert!(matches!(
            eval_with_npm(d.path(), "12.2.3", &["install"]),
            Eligibility::Ineligible(IneligibleReason::DependencyFlags { .. })
        ));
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
    for (peer_spec, lib_ver) in [("^2.0.0", "1.0.0"), ("^02.0.0", "2.0.0")] {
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

    // `directories.bin` expands via walk on npm <=11.6.0 vs glob on 11.6.1+; collisions & non-string fall back.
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

    // `--all-reasons` checks strict Script Policy for entries left out of the plan (missing integrity).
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
