use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    time::Instant,
};

use npm_reflink_core::{
    eligibility::{
        Eligibility, IneligibleReason, InstallCommand, IntegrityDirs, NpmConfig, NpmRuntime,
        OmitType, PlannedNodeKind, Platform, evaluate_dir, evaluate_dir_all_reasons,
        evaluate_dir_with_integrity_dirs, group_reasons,
    },
    json_format::JsonFormat,
    lockfile::{Lockfile, ProjectManifests},
};
use serde_json::json;
use tempfile::TempDir;

#[cfg(test)]
mod helpers {
    use std::{
        collections::BTreeMap,
        fs,
        path::{Path, PathBuf},
        process::Command,
    };

    use npm_reflink_core::lockfile::ProjectManifests;
    use tempfile::TempDir;

    pub(super) fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
    }

    pub(super) fn load_fixture_lock_and_manifests(
        name: &str,
    ) -> (String, ProjectManifests<'static>) {
        let dir = fixtures_dir().join(name);
        let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
        let manifests = ProjectManifests::load_from_dir(&dir).unwrap();
        (raw, manifests)
    }

    pub(super) fn empty_env() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    pub(super) fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let ty = entry.file_type().unwrap();
            let target = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if ty.is_file() {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// CI sets `NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1` in its npm@latest pass, so exact-path
    /// parity there can never be skipped silently (missing `npm`, or a `--dry-run --json` report
    /// without an `add` array).
    fn path_parity_required() -> bool {
        std::env::var_os("NPM_REFLINK_REQUIRE_NPM_PATH_PARITY").is_some_and(|v| v == "1")
    }

    pub(super) fn npm_available() -> bool {
        let available = npm_version_on_path().is_some();
        assert!(
            available || !path_parity_required(),
            "`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
        );
        available
    }

    /// Reports a skipped exact-path comparison, or fails when CI requires it.
    pub(super) fn skip_path_parity(test: &str) {
        let why = "installed npm's `--dry-run --json` report has no `add` array (npm 10 prints \
                   only counts)";
        assert!(
            !path_parity_required(),
            "{test}: exact-path parity required but {why}"
        );
        eprintln!("{test}: skipping exact-path parity: {why}");
    }

    /// Runs `npm ci --dry-run --ignore-scripts --offline --no-audit --no-fund <extra_args>` in `cwd`
    /// with an isolated `HOME` / `npm_config_userconfig` / cache directory.
    pub(super) fn run_real_npm_ci_dry_run(cwd: &Path, extra_args: &[&str]) -> std::process::Output {
        let mut args = vec![
            "ci",
            "--dry-run",
            "--ignore-scripts",
            "--offline",
            "--no-audit",
            "--no-fund",
        ];
        args.extend_from_slice(extra_args);
        run_real_npm(cwd, &args)
    }

    /// The version of `npm` on `PATH`, or `None` when it cannot run.
    pub(super) fn npm_version_on_path() -> Option<String> {
        static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        VERSION
            .get_or_init(|| {
                if let Ok(version) = std::env::var("NPM_REFLINK_TEST_NPM_VERSION") {
                    return Some(version);
                }
                let out = Command::new("npm").arg("--version").output().ok()?;
                out.status
                    .success()
                    .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            })
            .clone()
    }

    /// Runs `npm <args>` in `cwd` with isolated user and global config files and cache directory.
    pub(super) fn run_real_npm(cwd: &Path, args: &[&str]) -> std::process::Output {
        let scratch = TempDir::new().unwrap();
        let mut cmd = Command::new("npm");
        cmd.current_dir(cwd)
            .args(args)
            .env("npm_config_userconfig", scratch.path().join("empty.npmrc"))
            .env(
                "npm_config_globalconfig",
                scratch.path().join("empty-global.npmrc"),
            )
            .env("npm_config_cache", scratch.path().join("cache"))
            .env("npm_config_update_notifier", "false")
            .env_remove("NODE_ENV")
            .env_remove("npm_config_omit")
            .env_remove("npm_config_include")
            .env_remove("npm_config_production")
            .env_remove("npm_config_install_strategy")
            .env_remove("npm_config_loglevel")
            .env_remove("npm_config_silent")
            .env_remove("npm_config_quiet")
            .env_remove("npm_config_json")
            .env_remove("npm_config_extension_file")
            .env_remove("npm_config_ignore_extension");
        cmd.output().unwrap()
    }

    pub(super) fn parse_npm_dry_run_json_paths(
        stdout: &str,
        cwd: &Path,
    ) -> Option<BTreeMap<String, (String, String)>> {
        let canonical_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        // npm 10 prints `add <name> <version>` lines before the JSON object even with
        // `--json`; npm 11 prints only the object. Parse from the first line opening it.
        let json_start = stdout
            .match_indices('\n')
            .map(|(i, _)| i + 1)
            .chain(std::iter::once(0))
            .filter(|&i| stdout[i..].starts_with('{'))
            .min()
            .unwrap_or(0);
        let json = &stdout[json_start..];
        let val: serde_json::Value = serde_json::from_str(json).unwrap_or_else(|e| {
            panic!("failed to parse npm --dry-run --json output ({e}): {stdout:?}")
        });
        let arr = val.get("add").and_then(|v| v.as_array())?;
        let mut out = BTreeMap::new();
        for item in arr {
            let name = item["name"].as_str().unwrap().to_owned();
            let version = item["version"].as_str().unwrap().to_owned();
            let abs_path = PathBuf::from(item["path"].as_str().unwrap());
            let rel = abs_path
                .strip_prefix(&canonical_cwd)
                .or_else(|_| abs_path.strip_prefix(cwd))
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel, (name, version));
        }
        Some(out)
    }

    /// Removes `packageManager` and `volta` fields from a temp copy of `package.json` so
    /// toolchain shims (`vp`, `corepack`, `volta`) run the active npm version rather than
    /// downloading or downgrading to a pinned historical npm version.
    pub(super) fn strip_package_manager_pins(pkg_json_path: &Path) {
        let raw = fs::read_to_string(pkg_json_path).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if let Some(obj) = val.as_object_mut() {
            obj.remove("packageManager");
            obj.remove("volta");
        }
        fs::write(pkg_json_path, serde_json::to_string_pretty(&val).unwrap()).unwrap();
    }

    /// Sets (or replaces) a top-level field in a `package.json`.
    pub(super) fn set_manifest_field(pkg_json_path: &Path, key: &str, value: serde_json::Value) {
        let raw = fs::read_to_string(pkg_json_path).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        val[key] = value;
        fs::write(pkg_json_path, serde_json::to_string_pretty(&val).unwrap()).unwrap();
    }

    /// Like [`set_manifest_field`], with the value as JSON text written verbatim, so its key
    /// order reaches npm and the gate unchanged.
    pub(super) fn set_manifest_field_raw(pkg_json_path: &Path, key: &str, raw_value: &str) {
        let raw = fs::read_to_string(pkg_json_path).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        val.as_object_mut().unwrap().remove(key);
        let pretty = serde_json::to_string_pretty(&val).unwrap();
        let body = pretty.trim_end().strip_suffix('}').unwrap().trim_end();
        let key = serde_json::to_string(key).unwrap();
        fs::write(
            pkg_json_path,
            format!("{body},\n  {key}: {raw_value}\n}}\n"),
        )
        .unwrap();
    }

    /// Copies the pristine TypeScript fixture, root `overrides` included, without toolchain pins.
    pub(super) fn typescript_copy() -> TempDir {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
        strip_package_manager_pins(&tmp.path().join("package.json"));
        tmp
    }
}

use helpers::*;

/// A runtime whose builtin and default global config files do not exist.
fn no_npm_runtime() -> NpmRuntime {
    NpmRuntime {
        node_exec_path: "/nonexistent-npm-reflink/bin/node".into(),
        npm_dir: "/nonexistent-npm-reflink/lib/node_modules/npm".into(),
        node_version: Some("v22.0.0".to_owned()),
    }
}

/// A runtime whose npm reports `version` and that has no builtin or global config files.
#[cfg(test)]
fn npm_runtime_with_version(version: &str) -> (TempDir, NpmRuntime) {
    let install = TempDir::new().unwrap();
    let npm_dir = install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        serde_json::json!({ "name": "npm", "version": version }).to_string(),
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    };
    (install, runtime)
}

/// [`npm_runtime_with_version`] on Node 26.14 whose Arborist has the modern linked layout that
/// `NpmRuntime::supports_modern_linked_layout` probes for, as npm 11.21+ and 12 do.
#[cfg(test)]
fn modern_linked_npm_runtime(version: &str) -> (TempDir, NpmRuntime) {
    let (install, mut runtime) = npm_runtime_with_version(version);
    runtime.node_version = Some("v26.14.0".to_owned());
    let arborist_dir = runtime
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arborist_dir).unwrap();
    fs::write(arborist_dir.join("reify.js"), "#saveLinkedHiddenLockfile").unwrap();
    fs::write(
        arborist_dir.join("isolated-reifier.js"),
        "isUndeclaredWorkspaceLink peerDependenciesMeta",
    )
    .unwrap();
    fs::write(arborist_dir.join("rebuild.js"), "NODE_PATH").unwrap();
    (install, runtime)
}

/// Sets (or replaces) a field on one `packages` entry of a `package-lock.json`.
#[cfg(test)]
fn set_lock_entry_field(
    lock_path: &std::path::Path,
    loc: &str,
    key: &str,
    value: serde_json::Value,
) {
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(lock_path).unwrap()).unwrap();
    lock["packages"][loc][key] = value;
    fs::write(lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
}

fn manifest_extension_detail(decision: &Eligibility) -> Option<String> {
    match decision {
        Eligibility::Ineligible(IneligibleReason::ManifestExtension { detail }) => {
            Some(detail.clone())
        }
        _ => None,
    }
}

// ============================================================================
// Golden Fixture Tests
// ============================================================================

#[test]
fn golden_typescript_is_eligible_and_filters_platforms_deterministically() {
    let dir = fixtures_dir().join("typescript");
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let lock = Lockfile::parse(&raw).unwrap();
    let manifests = ProjectManifests::load_from_dir(&dir).unwrap();

    // Verify zero-copy borrowing on the real TypeScript lockfile.
    let packages = lock.packages.as_ref().unwrap();
    let (sample_key, sample_pkg) = packages.get_key_value("node_modules/esbuild").unwrap();
    assert!(matches!(sample_key, Cow::Borrowed(_)));
    assert!(matches!(sample_pkg.version, Some(Cow::Borrowed(_))));
    assert!(matches!(sample_pkg.integrity, Some(Cow::Borrowed(_))));

    let darwin = Platform::new("darwin", "arm64", None::<String>);
    let cfg_darwin = NpmConfig::new(darwin.clone()).with_node_version("v22.0.0");
    let decision = Eligibility::evaluate("ci", &[], &cfg_darwin, &lock, &manifests);
    let Eligibility::Eligible(plan_darwin) = decision else {
        panic!("expected TypeScript to be eligible on darwin/arm64, got: {decision:?}");
    };

    assert_eq!(plan_darwin.command, InstallCommand::Ci);
    assert_eq!(plan_darwin.lockfile_version, 2);
    assert_eq!(plan_darwin.nodes.len(), 337);

    let darwin_paths: BTreeSet<&str> = plan_darwin.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(darwin_paths.contains("node_modules/fsevents"));
    assert!(darwin_paths.contains("node_modules/@esbuild/darwin-arm64"));
    assert!(!darwin_paths.contains("node_modules/@esbuild/linux-x64"));
    assert!(!darwin_paths.contains("node_modules/@esbuild/win32-x64"));

    let mutable_paths: Vec<&str> = plan_darwin
        .nodes
        .iter()
        .filter(|n| n.mutable)
        .map(|n| n.path.as_str())
        .collect();
    assert_eq!(
        mutable_paths,
        vec![
            "node_modules/dprint",
            "node_modules/esbuild",
            "node_modules/fsevents"
        ]
    );

    let esbuild_node = plan_darwin
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/esbuild")
        .unwrap();
    assert_eq!(
        esbuild_node.bins.get("esbuild").map(String::as_str),
        Some("bin/esbuild")
    );

    // Determinism: repeated evaluation produces identical JSON.
    let decision2 = Eligibility::evaluate("ci", &[], &cfg_darwin, &lock, &manifests);
    assert_eq!(
        serde_json::to_string(&Eligibility::Eligible(plan_darwin)).unwrap(),
        serde_json::to_string(&decision2).unwrap()
    );

    // Linux glibc includes linux-x64 platform binaries and skips darwin/win32 ones.
    let linux = Platform::new("linux", "x64", Some("glibc"));
    let cfg_linux = NpmConfig::new(linux).with_node_version("v22.0.0");
    let Eligibility::Eligible(plan_linux) =
        Eligibility::evaluate("ci", &[], &cfg_linux, &lock, &manifests)
    else {
        panic!("expected TypeScript to be eligible on linux/x64/glibc");
    };
    let linux_paths: BTreeSet<&str> = plan_linux.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(!linux_paths.contains("node_modules/fsevents"));
    assert!(linux_paths.contains("node_modules/@esbuild/linux-x64"));
    assert!(!linux_paths.contains("node_modules/@esbuild/darwin-arm64"));
}

#[test]
fn golden_gutenberg_falls_back_without_modern_linked_layout() {
    // `no_npm_runtime()` has no Arborist to probe, as on npm 10 and older npm 11.
    let dir = fixtures_dir().join("gutenberg");
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let decision = evaluate_dir(
        &dir,
        &["ci".to_owned()],
        platform,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
            strategy: "linked".to_owned(),
        })
    );
}

/// A checkout of the Gutenberg fixture: the root files plus every workspace's `package.json`,
/// written from its lockfile entry. Returns the checkout and the lockfile entries.
#[cfg(test)]
fn gutenberg_checkout() -> (TempDir, serde_json::Map<String, serde_json::Value>) {
    let src = fixtures_dir().join("gutenberg");
    let checkout = TempDir::new().unwrap();
    copy_dir_recursive(&src, checkout.path());
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(src.join("package-lock.json")).unwrap()).unwrap();
    let packages = lock["packages"].as_object().unwrap().clone();
    for (loc, entry) in &packages {
        if loc.is_empty() || loc.starts_with("node_modules/") || loc.contains("/node_modules/") {
            continue;
        }
        let mut manifest = entry.as_object().unwrap().clone();
        for lock_only in ["hasInstallScript", "dev", "optional", "devOptional", "peer"] {
            manifest.remove(lock_only);
        }
        let ws_dir = checkout.path().join(loc);
        fs::create_dir_all(&ws_dir).unwrap();
        fs::write(
            ws_dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }
    (checkout, packages)
}

#[test]
fn golden_gutenberg_is_eligible_on_modern_linked_npm() {
    use npm_reflink_core::integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest};

    let (checkout, packages) = gutenberg_checkout();
    // `packages/scripts` has an optional peer on the `@wordpress/env` workspace, which Arborist
    // resolves to an external proxy with no link. `packages/wp-build` also lists its optional peer
    // `@wordpress/theme` in `devDependencies`, and the dev edge replaces the peer edge.
    assert_eq!(
        packages["packages/scripts"]["peerDependenciesMeta"]["@wordpress/env"]["optional"],
        true
    );
    assert_eq!(packages["node_modules/@wordpress/env"]["link"], true);
    assert!(packages["packages/wp-build"]["devDependencies"]["@wordpress/theme"].is_string());

    // A warm machine has the SHA-512 of the lockfile's sha1-only tarballs in the integrity memo.
    let store = checkout.path().join(".store");
    let memo = IntegrityMemo::new(&store);
    for entry in packages.values() {
        let Some(sha1) = entry["integrity"]
            .as_str()
            .and_then(Sha1Digest::parse_sri_only)
        else {
            continue;
        };
        memo.put(
            &MemoKey::Sha1(sha1),
            FoundIntegrity {
                sha512: npm_reflink_core::store::Integrity::from_sha512_bytes([7; 64]),
                sha1: Some(sha1),
            },
        )
        .unwrap();
    }
    let dirs = IntegrityDirs {
        store_dir: Some(store),
        cacache_dir: None,
        fetch_misses: false,
        resolved_lockfile: None,
        resolved_key_orders: None,
    };

    for version in ["11.21.3", "12.2.3"] {
        let (_npm, runtime) = modern_linked_npm_runtime(version);
        let darwin = Platform::new("darwin", "arm64", None::<String>);
        let mut cases = vec![
            (darwin.clone(), &["ci"][..]),
            (darwin.clone(), &["install"]),
            (darwin, &["ci", "--omit=optional"]),
        ];
        if version == "12.2.3" {
            let linux = Platform::new("linux", "x64", None::<String>);
            cases.extend([(linux.clone(), &["ci"][..]), (linux, &["install"][..])]);
        }
        for (platform, argv) in cases {
            let os = platform.os.clone();
            let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
            let decision = evaluate_dir_with_integrity_dirs(
                checkout.path(),
                None,
                &argv,
                platform,
                &empty_env(),
                None,
                Some(&runtime),
                &dirs,
            )
            .decision;
            let Eligibility::Eligible(plan) = decision else {
                panic!(
                    "npm {version} {os} {argv:?}: expected Gutenberg to be eligible, got {decision:?}"
                );
            };
            let linked = plan.linked.as_deref().expect("a linked plan");
            assert!(!linked.store_containers.is_empty());
            // Copies of a package that share a store key (an alias such as `string-width-cjs`
            // included) are recorded beside the one that supplied its metadata.
            assert!(
                !linked.shared_source_paths.is_empty(),
                "npm {version} {os} {argv:?}"
            );
            for (location, shared) in &linked.shared_source_paths {
                let source = &linked.source_lockfile_paths[location];
                assert!(!shared.is_empty() && !shared.contains(source), "{location}");
            }
            assert!(
                linked.shared_source_paths
                    ["node_modules/.store/string-width@4.2.3-pOafJdpX49YZnEiEQKTeCw/node_modules/string-width"]
                    .contains("node_modules/string-width-cjs"),
                "npm {version} {os} {argv:?}"
            );
            let paths: BTreeSet<&str> = plan.nodes.iter().map(|n| n.path.as_str()).collect();
            assert!(
                paths.contains("node_modules/@wordpress/scripts"),
                "npm {version} {os} {argv:?}"
            );
            assert!(
                !paths.contains("packages/scripts/node_modules/@wordpress/env"),
                "npm {version} {os} {argv:?}"
            );
            assert!(
                paths.contains("packages/wp-build/node_modules/@wordpress/theme"),
                "npm {version} {os} {argv:?}"
            );
        }
    }
}

/// Regression guard: the TypeScript and workspace fixtures must stay on the Fast-Path Install across
/// both macOS (`darwin/arm64`) and Linux (`linux/x64`) for both `npm ci` and `npm install`.
#[test]
fn typescript_and_workspace_stay_on_fast_path_across_platforms_and_commands() {
    let platforms = [
        Platform::new("darwin", "arm64", None::<String>),
        Platform::new("linux", "x64", None::<String>),
    ];
    let commands = [&["ci"][..], &["install"]];

    for fixture in ["typescript", "workspace-monorepo"] {
        let dir = fixtures_dir().join(fixture);
        for platform in &platforms {
            for argv in commands {
                let argv_owned: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
                let decision = evaluate_dir(
                    &dir,
                    &argv_owned,
                    platform.clone(),
                    &empty_env(),
                    None,
                    Some(&no_npm_runtime()),
                );
                let Eligibility::Eligible(plan) = decision else {
                    panic!(
                        "{fixture} ({}/{} {argv:?}): regressed off Fast-Path: {decision:?}",
                        platform.os, platform.cpu
                    );
                };
                assert!(
                    !plan.nodes.is_empty(),
                    "{fixture} ({}/{} {argv:?}): expected non-empty plan",
                    platform.os,
                    platform.cpu
                );
            }
        }
    }
}

/// A linked project whose optional edges target workspaces: the root's and `ws-a`'s
/// `optionalDependencies`, `ws-d`'s optional peer, and the registry package `ext`'s
/// `optionalDependencies` all name the `ws-b` workspace, which `ext` and `ws-c` also need.
#[cfg(test)]
fn write_optional_workspace_project(dir: &std::path::Path) {
    let write = |rel: &str, value: serde_json::Value| {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    };
    let ws = [
        (
            "ws-a",
            json!({"version": "1.0.0", "optionalDependencies": {"ws-b": "*"}}),
        ),
        (
            "ws-b",
            json!({"version": "2.0.0", "bin": {"wsb": "bin/run.js"}}),
        ),
        (
            "ws-c",
            json!({"version": "1.0.0", "dependencies": {"ws-b": "*"}}),
        ),
        (
            "ws-d",
            json!({
                "version": "1.0.0",
                "peerDependencies": {"ws-b": "^2.0.0"},
                "peerDependenciesMeta": {"ws-b": {"optional": true}}
            }),
        ),
    ];
    let root = json!({
        "name": "root",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": {"ext": "1.0.0"},
        "optionalDependencies": {"ws-b": "*"}
    });
    write("package.json", root.clone());
    let mut packages = serde_json::Map::new();
    packages.insert(String::new(), root);
    packages.insert(
        "node_modules/ext".to_owned(),
        json!({
            "version": "1.0.0",
            "resolved": "https://registry.npmjs.org/ext/-/ext-1.0.0.tgz",
            "integrity": format!("sha512-{}==", "A".repeat(86)),
            "dependencies": {"ws-c": "^1.0.0"},
            "optionalDependencies": {"ws-b": "^2.0.0"}
        }),
    );
    for (name, entry) in ws {
        let mut manifest = entry.clone();
        manifest["name"] = json!(name);
        write(&format!("packages/{name}/package.json"), manifest);
        packages.insert(
            format!("node_modules/{name}"),
            json!({"resolved": format!("packages/{name}"), "link": true}),
        );
        packages.insert(format!("packages/{name}"), entry);
    }
    write(
        "package-lock.json",
        json!({"name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    fs::write(dir.join(".npmrc"), "install-strategy=linked\n").unwrap();
}

#[test]
fn linked_optional_edges_to_workspaces_match_arborist() {
    let dir = TempDir::new().unwrap();
    write_optional_workspace_project(dir.path());

    // `node_modules/.store` and link layout from `IsolatedReifier#createIsolatedTree` on npm
    // 11.21.3 and 12.2.3. An optional edge to a workspace gets no link, but its target still feeds
    // `ext`'s store key as `ws-b@2.0.0::null`, and `ext`'s edge to `ws-c` as `ws-c@undefined::null`.
    let store = "node_modules/.store/ext@1.0.0-jE81bCUe7ign6nbGUNWrSw/node_modules";
    let layout = |omit_optional: bool| {
        let mut nodes = vec![
            (format!("{store}/ext"), None),
            (format!("{store}/ws-c"), Some("packages/ws-c".to_owned())),
            ("node_modules/ext".to_owned(), Some(format!("{store}/ext"))),
            (
                "packages/ws-c/node_modules/ws-b".to_owned(),
                Some("packages/ws-b".to_owned()),
            ),
        ];
        if !omit_optional {
            nodes.push((
                "node_modules/ws-b".to_owned(),
                Some("packages/ws-b".to_owned()),
            ));
        }
        nodes.sort();
        nodes
    };

    for version in ["11.21.3", "12.2.3"] {
        let (_npm, runtime) = modern_linked_npm_runtime(version);
        for (argv, omit_optional) in [
            (&["ci"][..], false),
            (&["install"], false),
            (&["ci", "--omit=optional"], true),
        ] {
            let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
            let decision = evaluate_dir(
                dir.path(),
                &argv,
                Platform::new("darwin", "arm64", None::<String>),
                &empty_env(),
                None,
                Some(&runtime),
            );
            let Eligibility::Eligible(plan) = decision else {
                panic!("npm {version} {argv:?}: expected eligible, got {decision:?}");
            };
            let mut nodes: Vec<(String, Option<String>)> = plan
                .nodes
                .iter()
                .map(|n| {
                    let target = match &n.kind {
                        PlannedNodeKind::Link { link_target } => Some(link_target.clone()),
                        _ => None,
                    };
                    (n.path.clone(), target)
                })
                .collect();
            nodes.sort();
            assert_eq!(nodes, layout(omit_optional), "npm {version} {argv:?}");

            let linked = plan.linked.as_deref().expect("a linked plan");
            let declared: Vec<(&str, bool)> = linked
                .workspaces
                .values()
                .map(|w| (w.name.as_str(), w.declared_at_root))
                .collect();
            assert_eq!(
                declared,
                [
                    ("ws-a", false),
                    ("ws-b", !omit_optional),
                    ("ws-c", false),
                    ("ws-d", false)
                ],
                "npm {version} {argv:?}"
            );
        }
    }
}

/// When several lockfile entries share a `node_modules/.store` key, npm takes the one
/// `makeIdealGraph` reaches first (`isolated-reifier.js#L108-L130`, `L393-L401`).
#[test]
fn linked_store_entry_source_follows_arborist_traversal() {
    let entry = |name: &str, version: &str, extra: serde_json::Value| {
        let mut e = json!({
            "version": version,
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        });
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        e
    };
    // `x` and `y` each nest `leaf@1.0.0` under the same store key.
    let shared = || {
        serde_json::Map::from_iter([
            (
                "node_modules/leaf".to_owned(),
                entry("leaf", "2.0.0", json!({})),
            ),
            (
                "node_modules/x".to_owned(),
                entry("x", "1.0.0", json!({"dependencies": {"leaf": "1.0.0"}})),
            ),
            (
                "node_modules/x/node_modules/leaf".to_owned(),
                entry("leaf", "1.0.0", json!({})),
            ),
            (
                "node_modules/y".to_owned(),
                entry("y", "1.0.0", json!({"dependencies": {"leaf": "1.0.0"}})),
            ),
            (
                "node_modules/y/node_modules/leaf".to_owned(),
                entry("leaf", "1.0.0", json!({})),
            ),
        ])
    };
    let source_of_leaf =
        |root: serde_json::Value, extra: serde_json::Map<String, serde_json::Value>| {
            let dir = TempDir::new().unwrap();
            fs::write(dir.path().join("package.json"), root.to_string()).unwrap();
            fs::write(dir.path().join(".npmrc"), "install-strategy=linked\n").unwrap();
            let mut packages = serde_json::Map::new();
            packages.insert(String::new(), root);
            packages.extend(shared());
            packages.extend(extra);
            let lock = json!({"lockfileVersion": 3, "requires": true, "packages": packages});
            fs::write(dir.path().join("package-lock.json"), lock.to_string()).unwrap();
            let (_npm, runtime) = modern_linked_npm_runtime("11.21.3");
            let decision = evaluate_dir(
                dir.path(),
                &["ci".to_owned()],
                Platform::new("darwin", "arm64", None::<String>),
                &empty_env(),
                None,
                Some(&runtime),
            );
            let Eligibility::Eligible(plan) = decision else {
                panic!("expected eligible, got {decision:?}");
            };
            let linked = plan.linked.expect("a linked plan");
            linked.source_lockfile_paths
            ["node_modules/.store/leaf@1.0.0-1JP792VP3kzaDVTxkyOKzw/node_modules/leaf"]
            .clone()
        };

    // `host` lists `y` as a peer, then `x` and `y` as dependencies: the `y` edge replaces the
    // peer edge and moves after `x` (`edge.js#L99`), so the LIFO walk reaches `y` first.
    assert_eq!(
        source_of_leaf(
            json!({"name": "ra", "version": "1.0.0", "dependencies": {"host": "1.0.0", "leaf": "2.0.0"}}),
            serde_json::Map::from_iter([(
                "node_modules/host".to_owned(),
                entry(
                    "host",
                    "1.0.0",
                    json!({"dependencies": {"x": "1.0.0", "y": "1.0.0"}, "peerDependencies": {"y": "1.0.0"}}),
                ),
            )]),
        ),
        "node_modules/y/node_modules/leaf"
    );
    // `plat` fails the platform check, so it is inert, but the walk still follows its edge to `x`
    // before the root's edge to `y`.
    assert_eq!(
        source_of_leaf(
            json!({
                "name": "rb",
                "version": "1.0.0",
                "dependencies": {"x": "1.0.0", "y": "1.0.0", "leaf": "2.0.0"},
                "optionalDependencies": {"plat": "1.0.0"}
            }),
            serde_json::Map::from_iter([(
                "node_modules/plat".to_owned(),
                entry(
                    "plat",
                    "1.0.0",
                    json!({"optional": true, "os": ["none"], "dependencies": {"x": "1.0.0"}}),
                ),
            )]),
        ),
        "node_modules/x/node_modules/leaf"
    );
}

#[test]
fn golden_workspace_monorepo_is_eligible_with_links_bins_nested_and_platform_filter() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let darwin = Platform::new("darwin", "arm64", None::<String>);
    let decision = evaluate_dir(
        &dir,
        &["ci".to_owned()],
        darwin,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected workspace-monorepo to be eligible, got: {decision:?}");
    };

    let paths: Vec<&str> = plan.nodes.iter().map(|n| n.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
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

    let native = plan
        .nodes
        .iter()
        .find(|n| n.path == "node_modules/native-addon")
        .unwrap();
    assert!(native.mutable);

    // On Windows, `win-only-opt` is included.
    let win = Platform::new("win32", "x64", None::<String>);
    let Eligibility::Eligible(win_plan) = evaluate_dir(
        &dir,
        &["ci".to_owned()],
        win,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    ) else {
        panic!("expected workspace-monorepo eligible on win32");
    };
    assert!(
        win_plan
            .nodes
            .iter()
            .any(|n| n.path == "node_modules/win-only-opt")
    );
}

#[test]
fn golden_out_of_sync_and_v1_lockfile_are_ineligible() {
    let platform = Platform::new("darwin", "arm64", None::<String>);

    let out_of_sync = evaluate_dir(
        &fixtures_dir().join("out-of-sync"),
        &["ci".to_owned()],
        platform.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(matches!(
        out_of_sync,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
    ));

    let v1 = evaluate_dir(
        &fixtures_dir().join("v1-lockfile"),
        &["ci".to_owned()],
        platform,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert_eq!(
        v1,
        Eligibility::Ineligible(IneligibleReason::UnsupportedLockfileVersion { version: Some(1) })
    );
}

/// Every reason the `multi-blocker` fixture has, in the order `--all-reasons` reports them: config
/// first, then root `overrides`, then lockfile entries in path order.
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
            resolved: Some(
                "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567"
                    .to_owned(),
            ),
            detail: format!("incoming dependency spec `{git}` is a Git semver range"),
        },
    ];
    // Registry entries without `resolved` or `integrity` need a SHA-512 from a local source, and
    // this evaluation has neither a Package Store nor an npm cache directory.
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
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let ci = ["ci".to_owned()];
    let expected = multi_blocker_reasons();

    // The default mode stops at the first reason.
    let first = evaluate_dir(
        &dir,
        &ci,
        platform.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert_eq!(first, Eligibility::Ineligible(expected[0].clone()));

    let collect = || {
        evaluate_dir_all_reasons(
            &dir,
            None,
            &ci,
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
        )
        .0
    };
    let all = collect();
    assert_eq!(all, expected);
    assert_eq!(all, collect(), "the order must not change between runs");

    // An eligible project has no reasons, and its default decision is unchanged.
    let typescript = fixtures_dir().join("typescript");
    let (reasons, evaluated) = evaluate_dir_all_reasons(
        &typescript,
        None,
        &ci,
        platform.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert_eq!(reasons, Vec::new());
    assert_eq!(
        evaluated.decision,
        evaluate_dir(
            &typescript,
            &ci,
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
        )
    );

    // Command, flag, and positional reasons do not stop the collection either.
    let (reasons, _) = evaluate_dir_all_reasons(
        &typescript,
        None,
        &["run".to_owned(), "--audit".to_owned(), "extra".to_owned()],
        platform.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert_eq!(
        reasons,
        vec![
            IneligibleReason::UnsupportedCommand {
                command: "run".to_owned(),
            },
            IneligibleReason::UnsupportedFlag {
                flag: "--audit".to_owned(),
            },
            IneligibleReason::PositionalArguments {
                args: vec!["extra".to_owned()],
            },
        ]
    );

    // Reasons that leave nothing to check still stop the collection.
    let (reasons, _) =
        evaluate_dir_all_reasons(&dir, None, &ci, platform, &empty_env(), None, None);
    assert_eq!(reasons, vec![IneligibleReason::UnknownNpmRuntime]);
}

#[test]
fn group_reasons_counts_lockfile_paths_and_keeps_report_order() {
    let groups: Vec<String> = group_reasons(&multi_blocker_reasons())
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        groups,
        vec![
            "unsupported config `bin-links=false`: `bin-links=false` disables executable linking"
                .to_owned(),
            "override `1.1.0` for `left-pad@^1.3.0` conflicts with a direct dependency (npm \
             `EOVERRIDE`)"
                .to_owned(),
            "non-registry resolved: incoming dependency spec \
             `git+https://github.com/example/my-git-pkg.git#semver:^1.0.0` is a Git semver range: \
             1 lockfile entry: node_modules/my-git-pkg"
                .to_owned(),
            "missing integrity: no integrity memo, and npm's cache directory is unknown: 7 \
             lockfile entries: node_modules/no-meta-a, node_modules/no-meta-b, \
             node_modules/no-meta-c, node_modules/no-meta-d, node_modules/no-meta-e, and 2 more"
                .to_owned(),
        ]
    );
}

// ============================================================================
// CLI Command & Safe Flag Allowlist Tests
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
        ("timing=false", Some("1"), &["--timing=false"][..], false),
    ] {
        let mut env = empty_env();
        env.insert("TIME_IT".to_owned(), "true".to_owned());
        if let Some(value) = value {
            env.insert("npm_config_timing".to_owned(), value.to_owned());
        }
        let cfg = NpmConfig::from_sources(
            None,
            None,
            Some(rc),
            &env,
            Platform::new("darwin", "arm64", None::<String>),
        );
        let decision = Eligibility::evaluate("ci", args, &cfg, &lock, &manifests);
        let Eligibility::Eligible(plan) = decision else {
            panic!("{args:?}: {decision:?}");
        };
        assert_eq!(plan.timing, needs_npm, "{rc}, {value:?}, {args:?}");
    }
}

#[test]
fn timing_respects_config_precedence_with_fetch_preferences() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let mut env = empty_env();
    env.insert("npm_config_timing".to_owned(), "true".to_owned());
    let cfg = NpmConfig::from_sources(
        None,
        None,
        Some("timing=false"),
        &env,
        Platform::new("darwin", "arm64", None::<String>),
    );
    for (args, timing) in [
        (&["--prefer-online", "--offline"][..], true),
        (&["--no-prefer-online", "--no-timing"][..], false),
        (&["--prefer-online=false", "--timing=false"][..], false),
        (
            &[
                "--prefer-offline",
                "--prefer-online",
                "--no-timing",
                "--timing",
            ][..],
            true,
        ),
    ] {
        let decision = Eligibility::evaluate("ci", args, &cfg, &lock, &manifests);
        let Eligibility::Eligible(plan) = decision else {
            panic!("{args:?}: {decision:?}");
        };
        assert_eq!(plan.timing, timing, "{args:?}");
    }
}

#[test]
fn cli_commands_and_safe_flag_allowlist() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));

    for cmd in ["ci", "clean-install", "install", "i", "add"] {
        let res = Eligibility::evaluate(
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
        );
        let Eligibility::Eligible(plan) = res else {
            panic!("expected `{cmd}` with safe flags to be eligible, got: {res:?}");
        };
        assert!(plan.ignore_scripts);
        assert_eq!(plan.omit, BTreeSet::from([OmitType::Dev]));
        // `shared-tool` is `dev: true` and must be omitted.
        assert!(
            !plan
                .nodes
                .iter()
                .any(|n| n.path == "node_modules/shared-tool")
        );
    }

    for bad_cmd in ["update", "uninstall", "audit", "run", "exec", "pack"] {
        let res = Eligibility::evaluate(bad_cmd, &[], &cfg, &lock, &manifests);
        assert!(matches!(
            res,
            Eligibility::Ineligible(IneligibleReason::UnsupportedCommand { .. })
        ));
    }

    // Positional package arguments make both `install` and `ci` ineligible.
    for (cmd, argv) in [
        ("install", vec!["lodash"]),
        ("i", vec!["--no-audit", "lodash@4"]),
        ("add", vec!["--", "lodash"]),
        ("ci", vec!["lodash"]),
    ] {
        let res = Eligibility::evaluate(cmd, &argv, &cfg, &lock, &manifests);
        assert!(matches!(
            res,
            Eligibility::Ineligible(IneligibleReason::PositionalArguments { .. })
        ));
    }

    // Unsupported flags are rejected.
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
        let res = Eligibility::evaluate("ci", &[bad_flag], &cfg, &lock, &manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
            ),
            "expected `{bad_flag}` to be rejected as UnsupportedFlag, got: {res:?}"
        );
    }

    // `--install-strategy` is parsed as a CLI flag: `nested`/`shallow` and `linked` without
    // modern linked-layout support report `UnsupportedInstallStrategy`, while bogus values report
    // `InvalidFlagValue`.
    for (flag, strategy) in [
        ("--install-strategy=linked", "linked"),
        ("--install-strategy=nested", "nested"),
        ("--install-strategy=shallow", "shallow"),
    ] {
        assert_eq!(
            Eligibility::evaluate("ci", &[flag], &cfg, &lock, &manifests),
            Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
                strategy: strategy.to_owned(),
            }),
            "expected `{flag}` to report UnsupportedInstallStrategy"
        );
    }
    let linked_cfg = cfg.clone().with_modern_linked_layout(true);
    let linked_plan = match Eligibility::evaluate(
        "ci",
        &["--install-strategy=linked"],
        &linked_cfg,
        &lock,
        &manifests,
    ) {
        Eligibility::Eligible(plan) => plan,
        other => panic!(
            "expected `--install-strategy=linked` with modern npm to be eligible, got: {other:?}"
        ),
    };
    assert!(linked_plan.is_linked());

    // Invalid flag values are rejected.
    for bad_argv in [
        vec!["--loglevel=bogus"],
        vec!["--loglevel"],
        vec!["--omit=bogus"],
        vec!["--include=bogus"],
        vec!["--ignore-scripts=maybe"],
    ] {
        let res = Eligibility::evaluate("ci", &bad_argv, &cfg, &lock, &manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
            ),
            "expected `{bad_argv:?}` to fail with InvalidFlagValue, got: {res:?}"
        );
    }
}

// ============================================================================
// npm Config Precedence, `.npmrc`, Env Expansion, and Invalid Values
// ============================================================================

#[test]
fn npm_config_disk_precedence_and_userconfig_env() {
    let tmp = TempDir::new().unwrap();
    let project_dir = tmp.path().join("project");
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), &project_dir);

    let global_rc = tmp.path().join("global.npmrc");
    let user_rc = tmp.path().join("custom-user.npmrc");
    let project_rc = project_dir.join(".npmrc");

    fs::write(&global_rc, "install-strategy = nested\nomit[] = peer\n").unwrap();
    fs::write(
        &user_rc,
        "install-strategy = shallow\nignore-scripts = true\n",
    )
    .unwrap();
    fs::write(
        &project_rc,
        "install-strategy = ${MY_STRAT}\nomit[] = dev\n",
    )
    .unwrap();

    let mut env = BTreeMap::new();
    env.insert("MY_STRAT".to_owned(), "hoisted".to_owned());
    env.insert(
        "npm_config_userconfig".to_owned(),
        user_rc.display().to_string(),
    );
    env.insert(
        "NPM_CONFIG_GLOBALCONFIG".to_owned(),
        global_rc.display().to_string(),
    );

    let platform = Platform::new("darwin", "arm64", None::<String>);
    let decision = evaluate_dir(
        &project_dir,
        &["ci".to_owned()],
        platform.clone(),
        &env,
        Some(tmp.path()),
        Some(&no_npm_runtime()),
    );
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected project hoisted + user ignore-scripts to be eligible, got: {decision:?}");
    };
    assert!(plan.ignore_scripts);
    assert_eq!(plan.omit, BTreeSet::from([OmitType::Dev]));

    // CLI `--include=dev` overrides project `.npmrc` `omit[] = dev`.
    let Eligibility::Eligible(plan_inc) = evaluate_dir(
        &project_dir,
        &["ci".to_owned(), "--include=dev".to_owned()],
        platform.clone(),
        &env,
        Some(tmp.path()),
        Some(&no_npm_runtime()),
    ) else {
        panic!("expected eligible with --include=dev");
    };
    assert!(plan_inc.omit.is_empty());

    // Env overrides project `.npmrc`.
    env.insert(
        "NPM_CONFIG_INSTALL_STRATEGY".to_owned(),
        "linked".to_owned(),
    );
    let env_override = evaluate_dir(
        &project_dir,
        &["ci".to_owned()],
        platform,
        &env,
        Some(tmp.path()),
        Some(&no_npm_runtime()),
    );
    assert_eq!(
        env_override,
        Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
            strategy: "linked".to_owned(),
        })
    );
}

#[test]
fn config_tree_affecting_options_and_package_lock_ci_vs_install() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let platform = Platform::new("darwin", "arm64", None::<String>);

    // `package-lock=false` makes `install` ineligible, while `npm ci` ignores it (`ci.js#L54`).
    let cfg_no_lock = NpmConfig::from_sources(
        None,
        None,
        Some("package-lock = false"),
        &empty_env(),
        platform.clone(),
    );
    assert!(matches!(
        Eligibility::evaluate("install", &[], &cfg_no_lock, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
            if key == "package-lock"
    ));
    assert!(Eligibility::evaluate("ci", &[], &cfg_no_lock, &lock, &manifests).is_eligible());

    // Other tree-affecting config flags in `.npmrc` make both `ci` and `install` ineligible.
    for (rc, expected_key) in [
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
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &empty_env(), platform.clone());
        let res = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
                    if key == expected_key
            ),
            "expected `{rc}` to trigger UnsupportedConfigOption({expected_key}), got: {res:?}"
        );
    }

    // `legacy-bundling=true` -> nested, `global-style=true` -> shallow.
    let cfg_nested = NpmConfig::from_sources(
        None,
        None,
        Some("legacy-bundling = true"),
        &empty_env(),
        platform.clone(),
    );
    assert_eq!(
        Eligibility::evaluate("ci", &[], &cfg_nested, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
            strategy: "nested".to_owned(),
        })
    );

    let cfg_shallow = NpmConfig::from_sources(
        None,
        None,
        Some("global-style = true"),
        &empty_env(),
        platform.clone(),
    );
    assert_eq!(
        Eligibility::evaluate("ci", &[], &cfg_shallow, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::UnsupportedInstallStrategy {
            strategy: "shallow".to_owned(),
        })
    );

    // `NODE_ENV=production` defaults `omit` to `[Dev]`, overridden by `--no-production`.
    let mut prod_env = BTreeMap::new();
    prod_env.insert("NODE_ENV".to_owned(), "production".to_owned());
    let cfg_prod = NpmConfig::from_sources(None, None, None, &prod_env, platform.clone());
    let Eligibility::Eligible(plan_prod) =
        Eligibility::evaluate("ci", &[], &cfg_prod, &lock, &manifests)
    else {
        panic!("expected eligible under NODE_ENV=production");
    };
    assert_eq!(plan_prod.omit, BTreeSet::from([OmitType::Dev]));

    let Eligibility::Eligible(plan_no_prod) =
        Eligibility::evaluate("ci", &["--no-production"], &cfg_prod, &lock, &manifests)
    else {
        panic!("expected eligible under --no-production");
    };
    assert!(plan_no_prod.omit.is_empty());

    // `os` config override affects optional package filtering (`build-ideal-tree.js#L220`).
    let cfg_win_override =
        NpmConfig::from_sources(None, None, Some("os = win32"), &empty_env(), platform);
    let Eligibility::Eligible(plan_win_override) =
        Eligibility::evaluate("ci", &[], &cfg_win_override, &lock, &manifests)
    else {
        panic!("expected eligible with os=win32 override");
    };
    assert!(
        plan_win_override
            .nodes
            .iter()
            .any(|n| n.path == "node_modules/win-only-opt")
    );
}

#[test]
fn npm12_install_config_keys_fall_back_via_cli_rc_and_env() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let default_cfg = NpmConfig::new(platform.clone());

    // Unsupported npm 12+ config keys must continue to fall back via CLI, `.npmrc`, and env.
    let always_unsupported = [
        ("allow-scripts-pending", "true", "--allow-scripts-pending"),
        ("allow-scripts-pin", "false", "--no-allow-scripts-pin"),
    ];

    for (key, value, cli_flag) in always_unsupported {
        // 1. CLI flag after command (`ci` and `install`, including alongside `--ignore-scripts`).
        for cmd in ["ci", "install"] {
            for argv in [&[cli_flag][..], &[cli_flag, "--ignore-scripts"][..]] {
                let res = Eligibility::evaluate(cmd, argv, &default_cfg, &lock, &manifests);
                assert!(
                    matches!(
                        res,
                        Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
                    ),
                    "expected CLI `{cmd} {argv:?}` to trigger UnsupportedFlag, got: {res:?}"
                );
            }
        }

        // 2. Pre-command CLI flag rejected by `split_npm_argv`.
        let split_res =
            npm_reflink_core::eligibility::split_npm_argv(&[cli_flag.to_owned(), "ci".to_owned()]);
        assert!(
            matches!(split_res, Err(IneligibleReason::UnsupportedFlag { .. })),
            "expected pre-command `{cli_flag}` to be rejected, got: {split_res:?}"
        );

        // 3. `.npmrc` config key.
        let rc = format!("{key} = {value}");
        let cfg_rc = NpmConfig::from_sources(None, None, Some(&rc), &empty_env(), platform.clone());
        for argv in [&[][..], &["--ignore-scripts"][..]] {
            let res = Eligibility::evaluate("ci", argv, &cfg_rc, &lock, &manifests);
            assert!(
                matches!(
                    res,
                    Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                        key: ref k,
                        ..
                    }) if k == key
                ),
                "expected `.npmrc` `{rc}` (argv={argv:?}) to trigger UnsupportedConfigOption({key}), got: {res:?}"
            );
        }

        // 4. `npm_config_*` environment variable.
        let mut env = BTreeMap::new();
        env.insert(
            format!("npm_config_{}", key.replace('-', "_")),
            value.to_owned(),
        );
        let cfg_env = NpmConfig::from_sources(None, None, None, &env, platform.clone());
        let res = Eligibility::evaluate("ci", &[], &cfg_env, &lock, &manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                    key: ref k,
                    ..
                }) if k == key
            ),
            "expected env for `{key}={value}` to trigger UnsupportedConfigOption({key}), got: {res:?}"
        );
    }

    // `allow-git`, `allow-remote`, `allow-directory`, and `allow-file` only govern non-registry
    // sources, so valid `.npmrc` and `npm_config_*` values stay eligible on registry-only and
    // workspace-linked lockfiles, while invalid values and CLI flags still fall back to npm.
    let (ts_raw, ts_manifests) = load_fixture_lock_and_manifests("typescript");
    let ts_lock = Lockfile::parse(&ts_raw).unwrap();
    let (git_raw, git_manifests) = load_fixture_lock_and_manifests("git-dep");
    let git_lock = Lockfile::parse(&git_raw).unwrap();

    for key in ["allow-git", "allow-remote", "allow-directory", "allow-file"] {
        let cli_flag = format!("--{key}=none");
        for cmd in ["ci", "install"] {
            for argv in [
                &[cli_flag.as_str()][..],
                &[cli_flag.as_str(), "--ignore-scripts"][..],
            ] {
                let res = Eligibility::evaluate(cmd, argv, &default_cfg, &lock, &manifests);
                assert!(
                    matches!(
                        res,
                        Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
                    ),
                    "expected CLI `{cmd} {argv:?}` to trigger UnsupportedFlag, got: {res:?}"
                );
            }
        }
        let split_res = npm_reflink_core::eligibility::split_npm_argv(&[cli_flag, "ci".to_owned()]);
        assert!(
            matches!(split_res, Err(IneligibleReason::UnsupportedFlag { .. })),
            "expected pre-command `--{key}=none` to be rejected, got: {split_res:?}"
        );

        for value in ["all", "none", "root"] {
            let rc = format!("{key} = {value}");
            let cfg_rc =
                NpmConfig::from_sources(None, None, Some(&rc), &empty_env(), platform.clone())
                    .with_node_version("v22.0.0");
            let mut env = BTreeMap::new();
            env.insert(
                format!("npm_config_{}", key.replace('-', "_")),
                value.to_owned(),
            );
            let cfg_env = NpmConfig::from_sources(None, None, None, &env, platform.clone())
                .with_node_version("v22.0.0");

            for (label, cfg) in [("rc", &cfg_rc), ("env", &cfg_env)] {
                for cmd in ["ci", "install"] {
                    assert!(
                        Eligibility::evaluate(cmd, &[], cfg, &lock, &manifests).is_eligible(),
                        "expected workspace-monorepo with {label} `{key}={value}` ({cmd}) to be eligible"
                    );
                    assert!(
                        Eligibility::evaluate(cmd, &[], cfg, &ts_lock, &ts_manifests).is_eligible(),
                        "expected typescript with {label} `{key}={value}` ({cmd}) to be eligible"
                    );
                }
            }
        }

        // Invalid values in `.npmrc` or env still fall back with `InvalidConfig`.
        let bad_rc = format!("{key} = bogus");
        let cfg_bad_rc =
            NpmConfig::from_sources(None, None, Some(&bad_rc), &empty_env(), platform.clone());
        assert!(
            matches!(
                Eligibility::evaluate("ci", &[], &cfg_bad_rc, &lock, &manifests),
                Eligibility::Ineligible(IneligibleReason::InvalidConfig { key: ref k, .. })
                    if k == key
            ),
            "expected invalid `.npmrc` `{bad_rc}` to trigger InvalidConfig"
        );
        let mut bad_env = BTreeMap::new();
        bad_env.insert(
            format!("npm_config_{}", key.replace('-', "_")),
            "bogus".to_owned(),
        );
        let cfg_bad_env = NpmConfig::from_sources(None, None, None, &bad_env, platform.clone());
        assert!(
            matches!(
                Eligibility::evaluate("ci", &[], &cfg_bad_env, &lock, &manifests),
                Eligibility::Ineligible(IneligibleReason::InvalidConfig { key: ref k, .. })
                    if k == key
            ),
            "expected invalid env `{key}=bogus` to trigger InvalidConfig"
        );
    }

    // A Git lockfile entry `allow-git = all` lets npm fetch is planned as a Git node.
    let cfg_allow_git_all = NpmConfig::from_sources(
        None,
        None,
        Some("allow-git = all\nallow-remote = all\nallow-directory = all\nallow-file = all"),
        &empty_env(),
        platform.clone(),
    )
    .with_npm_major(Some(12));
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_allow_git_all, &git_lock, &git_manifests),
        Eligibility::Eligible(ref plan)
            if plan.nodes.iter().any(|n| matches!(n.kind, PlannedNodeKind::Git { .. }))
    ));

    // Under a restrictive `allow-remote` (`none` or `root`), npm only exempts a tarball when the
    // effective fetch URL after `replace-registry-host` matches `pickRegistry(pkg)`.
    // 1. Custom `registry` + `replace-registry-host=never` keeps public `registry.npmjs.org` pins
    //    on a different origin, so restrictive `allow-remote` (and unset `allow-remote`, which
    //    defaults to `none` in npm 12) must fall back to npm.
    for mode in ["none", "root"] {
        let rc = format!(
            "registry = https://mirror.example.com/\nreplace-registry-host = never\nallow-remote = {mode}\n"
        );
        let cfg = NpmConfig::from_sources(None, None, Some(&rc), &empty_env(), platform.clone())
            .with_node_version("v22.0.0");
        let res = Eligibility::evaluate("ci", &[], &cfg, &ts_lock, &ts_manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                    ref key,
                    ref value,
                    ..
                }) if key == "allow-remote" && value == mode
            ),
            "expected custom registry + replace-registry-host=never + allow-remote={mode} to fall back, got: {res:?}"
        );
    }
    let cfg_never_unset = NpmConfig::from_sources(
        None,
        None,
        Some("registry = https://mirror.example.com/\nreplace-registry-host = never\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_node_version("v22.0.0");
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_never_unset, &ts_lock, &ts_manifests),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    // Explicit `allow-remote=all` disables npm's remote-tarball gate, so public pins remain eligible.
    let cfg_never_all = NpmConfig::from_sources(
        None,
        None,
        Some(
            "registry = https://mirror.example.com/\nreplace-registry-host = never\nallow-remote = all\n",
        ),
        &empty_env(),
        platform.clone(),
    )
    .with_node_version("v22.0.0");
    assert!(
        Eligibility::evaluate("ci", &[], &cfg_never_all, &ts_lock, &ts_manifests).is_eligible()
    );

    // 2. Default `replace-registry-host=npmjs` (and `always`) rewrites `registry.npmjs.org` pins
    //    to the custom mirror, so npm's registry exemption holds even under `allow-remote=none`.
    for rrh in ["npmjs", "always"] {
        let rc = format!(
            "registry = https://mirror.example.com/npm/\nreplace-registry-host = {rrh}\nallow-remote = none\n"
        );
        let cfg = NpmConfig::from_sources(None, None, Some(&rc), &empty_env(), platform.clone())
            .with_node_version("v22.0.0");
        assert!(
            Eligibility::evaluate("ci", &[], &cfg, &ts_lock, &ts_manifests).is_eligible(),
            "expected custom mirror + replace-registry-host={rrh} + allow-remote=none to stay eligible"
        );
    }

    // 3. A scoped registry mismatch (`@corp:registry` pointing elsewhere while the lockfile pins
    //    `registry.npmjs.org`) fails npm's `#isRegistryResolvedTarball` check and must fall back.
    let scoped_pub_manifest =
        serde_json::json!({ "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } })
            .to_string();
    let scoped_pub_manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(&scoped_pub_manifest).unwrap(),
        workspaces: BTreeMap::new(),
    };
    let scoped_pub_lock = Lockfile::parse(
        r#"{
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } },
                "node_modules/@corp/foo": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz",
                    "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
                }
            }
        }"#,
    )
    .unwrap();
    let cfg_scoped_mismatch = NpmConfig::from_sources(
        None,
        None,
        Some("@corp:registry = https://npm.corp.example/registry/\nallow-remote = none\n"),
        &empty_env(),
        platform.clone(),
    );
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &[],
            &cfg_scoped_mismatch,
            &scoped_pub_lock,
            &scoped_pub_manifests
        ),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
            if key == "allow-remote"
    ));

    // 3b. When the default `registry` or a URL-valued `replace-registry-host` uses a host form we
    //     cannot normalize (e.g. an internationalized domain name that Node's `new URL` rewrites
    //     via IDNA), Fast-Path must defer to npm even when a scoped registry matches the original
    //     unrewritten pin.
    for rc in [
        "registry = https://bücher.example/\n@corp:registry = https://registry.npmjs.org/\nallow-remote = none\n",
        "registry = https://mirror.example.com/\n@corp:registry = https://registry.npmjs.org/\nreplace-registry-host = https://registry.npmjs.org%2e/\nallow-remote = none\n",
    ] {
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &empty_env(), platform.clone());
        let res = Eligibility::evaluate("ci", &[], &cfg, &scoped_pub_lock, &scoped_pub_manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                    ref key,
                    ref value,
                    ..
                }) if key == "allow-remote" && value == "none"
            ),
            "expected indeterminate rewrite `{rc}` to defer to npm under allow-remote=none, got: {res:?}"
        );
    }

    // 4. A lockfile entry with no incoming dependency edges fails `node.isRegistryDependency` in
    //    npm (`edgesIn.size === 0`), so restrictive `allow-remote` must fall back. Without a known
    //    npm, the unflagged orphan already falls back as an entry npm may prune.
    let orphan_manifest = serde_json::json!({ "name": "app", "version": "1.0.0" }).to_string();
    let orphan_manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(&orphan_manifest).unwrap(),
        workspaces: BTreeMap::new(),
    };
    let orphan_lock = Lockfile::parse(
        r#"{
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "app", "version": "1.0.0" },
                "node_modules/orphan": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/orphan/-/orphan-1.0.0.tgz",
                    "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
                }
            }
        }"#,
    )
    .unwrap();
    let cfg_allow_remote_none = NpmConfig::from_sources(
        None,
        None,
        Some("allow-remote = none\n"),
        &empty_env(),
        platform.clone(),
    );
    let orphan = Eligibility::evaluate(
        "ci",
        &[],
        &cfg_allow_remote_none,
        &orphan_lock,
        &orphan_manifests,
    );
    assert!(
        matches!(
            &orphan,
            Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { key, .. })
                if key == "allow-remote"
        ) || matches!(
            &orphan,
            Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { path, .. })
                if path == "node_modules/orphan"
        ),
        "{orphan:?}"
    );

    // `allow-scripts` via CLI or env throws `EALLOWSCRIPTS` on project installs and must fall back,
    // while `.npmrc` `allow-scripts` is parsed for `ScriptPolicy::resolve`.
    for cmd in ["ci", "install"] {
        for argv in [
            &["--allow-scripts=foo"][..],
            &["--allow-scripts=foo", "--ignore-scripts"][..],
        ] {
            let res = Eligibility::evaluate(cmd, argv, &default_cfg, &lock, &manifests);
            assert!(
                matches!(
                    res,
                    Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
                ),
                "expected CLI `{cmd} {argv:?}` to trigger UnsupportedFlag, got: {res:?}"
            );
        }
    }
    let split_allow = npm_reflink_core::eligibility::split_npm_argv(&[
        "--allow-scripts=foo".to_owned(),
        "ci".to_owned(),
    ]);
    assert!(matches!(
        split_allow,
        Err(IneligibleReason::UnsupportedFlag { .. })
    ));
    let mut env_allow = BTreeMap::new();
    env_allow.insert("npm_config_allow_scripts".to_owned(), "foo".to_owned());
    let cfg_env_allow = NpmConfig::from_sources(None, None, None, &env_allow, platform.clone());
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_env_allow, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
            if key == "allow-scripts"
    ));

    // Supported script-policy keys (`strict-allow-scripts`, `dangerously-allow-all-scripts`, and
    // `.npmrc allow-scripts`) are accepted by eligibility and forwarded to `ScriptPolicy::resolve`.
    let cfg_rc_allow = NpmConfig::from_sources(
        None,
        None,
        Some(
            "allow-scripts = esbuild\nstrict-allow-scripts = true\ndangerously-allow-all-scripts = true\nforeground-scripts = true",
        ),
        &empty_env(),
        platform.clone(),
    );
    let Eligibility::Eligible(plan) =
        Eligibility::evaluate("ci", &[], &cfg_rc_allow, &lock, &manifests)
    else {
        panic!("expected supported script-policy config keys to remain eligible");
    };
    assert!(plan.strict_allow_scripts);
    assert!(plan.dangerously_allow_all_scripts);
    assert!(plan.foreground_scripts);

    let Eligibility::Eligible(cli_plan) = Eligibility::evaluate(
        "ci",
        &[
            "--strict-allow-scripts",
            "--dangerously-allow-all-scripts",
            "--foreground-scripts",
        ],
        &default_cfg,
        &lock,
        &manifests,
    ) else {
        panic!("expected CLI script-policy flags to remain eligible");
    };
    assert!(cli_plan.strict_allow_scripts);
    assert!(cli_plan.dangerously_allow_all_scripts);
    assert!(cli_plan.foreground_scripts);
}

/// npm's `umask` config reaches the Plan from `.npmrc` and `npm_config_umask` with npm's parsing
/// (`@npmcli/config` `lib/umask.js`). A value that clears execute bits, an invalid value, and the
/// `--umask` flag all fall back to npm.
#[test]
fn npm_umask_config_reaches_the_plan_or_falls_back() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let platform = Platform::new("darwin", "arm64", None::<String>);

    let plan_umask = |project_rc: Option<&str>, env: &[(&str, &str)]| {
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let cfg = NpmConfig::from_sources(None, None, project_rc, &env, platform.clone());
        Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests)
    };

    let Eligibility::Eligible(plan) = plan_umask(None, &[]) else {
        panic!("default config must stay eligible");
    };
    assert_eq!(plan.npm_umask, 0);

    for (rc, expected) in [
        ("umask=0022\n", 0o022),
        ("umask = 022\n", 0o022),
        ("umask=0o002\n", 0o002),
        // A decimal value: npm reads `18` as `0o22`.
        ("umask=18\n", 0o022),
        ("umask=00\n", 0),
    ] {
        let Eligibility::Eligible(plan) = plan_umask(Some(rc), &[]) else {
            panic!("`{rc}` must stay eligible");
        };
        assert_eq!(plan.npm_umask, expected, "`{rc}`");
    }

    // `npm_config_umask` beats the project `.npmrc`.
    let Eligibility::Eligible(plan) =
        plan_umask(Some("umask=0022\n"), &[("npm_config_umask", "002")])
    else {
        panic!("env umask must stay eligible");
    };
    assert_eq!(plan.npm_umask, 0o002);

    // Clearing an execute bit changes how pacote marks package bins, so npm extracts.
    for (rc, env) in [
        (Some("umask=027\n"), &[][..]),
        (None, &[("npm_config_umask", "0077")][..]),
    ] {
        let res = plan_umask(rc, env);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
                    if key == "umask"
            ),
            "{rc:?} {env:?}: {res:?}"
        );
    }

    // npm rejects a lone `0`, so a project cannot rely on its value.
    for rc in ["umask=0\n", "umask=abc\n", "umask=0x12\n", "umask=true\n"] {
        let res = plan_umask(Some(rc), &[]);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::InvalidConfig { ref key, .. })
                    if key == "umask"
            ),
            "`{rc}`: {res:?}"
        );
    }

    let default_cfg = NpmConfig::new(platform.clone());
    for argv in [&["--umask=022"][..], &["--umask", "022"][..]] {
        let res = Eligibility::evaluate("ci", argv, &default_cfg, &lock, &manifests);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
            ),
            "{argv:?}: {res:?}"
        );
    }
}

/// npm's `color` (`[Boolean, 'always']`) reaches the plan for the install UI. It never makes an
/// install fall back: a value nopt would drop leaves the default.
#[test]
fn npm_color_config_reaches_the_plan() {
    let (raw, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw).unwrap();
    let platform = Platform::new("darwin", "arm64", None::<String>);

    let plan_color = |project_rc: Option<&str>, env: &[(&str, &str)]| {
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let cfg = NpmConfig::from_sources(None, None, project_rc, &env, platform.clone());
        match Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests) {
            Eligibility::Eligible(plan) => plan.color,
            other => panic!("{project_rc:?} {env:?} must stay eligible: {other:?}"),
        }
    };

    assert!(plan_color(None, &[]));
    for (rc, expected) in [
        ("color=false\n", false),
        ("color=true\n", true),
        ("color=always\n", true),
        ("color=bogus\n", true),
    ] {
        assert_eq!(plan_color(Some(rc), &[]), expected, "`{rc}`");
    }
    // `npm_config_color` beats the project `.npmrc`.
    assert!(!plan_color(
        Some("color=always\n"),
        &[("npm_config_color", "false")]
    ));
    assert!(plan_color(
        Some("color=false\n"),
        &[("npm_config_color", "always")]
    ));
}

// ============================================================================
// Platform Filtering, Optional Sets, Omit (`devOptional`), Non-Registry, Manifest Sync
// ============================================================================

#[test]
fn optional_set_prunes_transitive_optional_deps_and_preserves_shared_deps() {
    let lock_json = r#"{
        "name": "opt-set-demo",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": {
                "name": "opt-set-demo",
                "version": "1.0.0",
                "dependencies": {
                    "required-a": "1.0.0"
                },
                "optionalDependencies": {
                    "win-opt": "1.0.0"
                }
            },
            "node_modules/required-a": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/required-a/-/required-a-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
                "dependencies": {
                    "shared-leaf": "1.0.0"
                }
            },
            "node_modules/shared-leaf": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/shared-leaf/-/shared-leaf-1.0.0.tgz",
                "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=="
            },
            "node_modules/win-opt": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/win-opt/-/win-opt-1.0.0.tgz",
                "integrity": "sha512-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg==",
                "optional": true,
                "os": ["win32"],
                "dependencies": {
                    "opt-only-child": "1.0.0",
                    "shared-leaf": "1.0.0"
                }
            },
            "node_modules/opt-only-child": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/opt-only-child/-/opt-only-child-1.0.0.tgz",
                "integrity": "sha512-AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAw==",
                "optional": true
            }
        }
    }"#;
    let pkg_json = r#"{
        "name": "opt-set-demo",
        "version": "1.0.0",
        "dependencies": { "required-a": "1.0.0" },
        "optionalDependencies": { "win-opt": "1.0.0" }
    }"#;

    let lock = Lockfile::parse(lock_json).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(pkg_json).unwrap(),
        workspaces: BTreeMap::new(),
    };

    let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));
    let Eligibility::Eligible(plan) = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests)
    else {
        panic!("expected eligible");
    };
    let paths: Vec<&str> = plan.nodes.iter().map(|n| n.path.as_str()).collect();
    // `win-opt` AND its exclusive child `opt-only-child` are skipped; `shared-leaf` is kept.
    assert_eq!(
        paths,
        vec!["node_modules/required-a", "node_modules/shared-leaf"]
    );
}

#[test]
fn required_incompatible_platform_and_dev_optional_omit_rules() {
    let lock_json = r#"{
        "name": "platform-demo",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": {
                "name": "platform-demo",
                "version": "1.0.0",
                "dependencies": {
                    "linux-only": "1.0.0"
                },
                "devDependencies": {
                    "dev-pkg": "1.0.0"
                },
                "optionalDependencies": {
                    "opt-pkg": "1.0.0"
                }
            },
            "node_modules/linux-only": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/linux-only/-/linux-only-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
                "os": ["linux"],
                "libc": ["glibc"]
            },
            "node_modules/dev-pkg": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/dev-pkg/-/dev-pkg-1.0.0.tgz",
                "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==",
                "dev": true,
                "dependencies": {
                    "dev-opt-shared": "1.0.0"
                }
            },
            "node_modules/opt-pkg": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/opt-pkg/-/opt-pkg-1.0.0.tgz",
                "integrity": "sha512-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg==",
                "optional": true,
                "dependencies": {
                    "dev-opt-shared": "1.0.0"
                }
            },
            "node_modules/dev-opt-shared": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/dev-opt-shared/-/dev-opt-shared-1.0.0.tgz",
                "integrity": "sha512-AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAw==",
                "devOptional": true
            }
        }
    }"#;
    let pkg_json = r#"{
        "name": "platform-demo",
        "version": "1.0.0",
        "dependencies": { "linux-only": "1.0.0" },
        "devDependencies": { "dev-pkg": "1.0.0" },
        "optionalDependencies": { "opt-pkg": "1.0.0" }
    }"#;

    let lock = Lockfile::parse(lock_json).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(pkg_json).unwrap(),
        workspaces: BTreeMap::new(),
    };

    // On macOS or Linux musl, required `linux-only` fails platform check -> Ineligible.
    let cfg_darwin = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_darwin, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. })
            if path == "node_modules/linux-only"
    ));

    let cfg_musl = NpmConfig::new(Platform::new("linux", "x64", Some("musl")));
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_musl, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. })
            if path == "node_modules/linux-only"
    ));

    // On Linux glibc, eligible. Check `devOptional` omit semantics (`node.js#L513`).
    let cfg_glibc = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
    let Eligibility::Eligible(omit_dev) =
        Eligibility::evaluate("ci", &["--omit=dev"], &cfg_glibc, &lock, &manifests)
    else {
        panic!("expected eligible on linux/glibc");
    };
    let paths_dev: Vec<&str> = omit_dev.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(paths_dev.contains(&"node_modules/dev-opt-shared"));
    assert!(!paths_dev.contains(&"node_modules/dev-pkg"));

    let Eligibility::Eligible(omit_both) = Eligibility::evaluate(
        "ci",
        &["--omit=dev", "--omit=optional"],
        &cfg_glibc,
        &lock,
        &manifests,
    ) else {
        panic!("expected eligible on linux/glibc with --omit=dev --omit=optional");
    };
    let paths_both: Vec<&str> = omit_both.nodes.iter().map(|n| n.path.as_str()).collect();
    assert_eq!(paths_both, vec!["node_modules/linux-only"]);
}

#[test]
fn rejects_file_tarball_remote_url_missing_integrity_sha1_and_accepts_custom_registry() {
    let base_pkg =
        r#"{ "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } }"#;
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(base_pkg).unwrap(),
        workspaces: BTreeMap::new(),
    };
    let platform = Platform::new("darwin", "arm64", None::<String>);

    // 1. Custom scoped registry -> eligible when `@corp:registry` is configured.
    let custom_reg_lock = r#"{
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } },
            "node_modules/@corp/foo": {
                "version": "1.0.0",
                "resolved": "https://npm.corp.example/registry/@corp/foo/-/foo-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
            }
        }
    }"#;
    let lock = Lockfile::parse(custom_reg_lock).unwrap();

    // Without `@corp:registry`, arbitrary host is rejected as non-registry remote URL.
    let default_cfg = NpmConfig::new(platform.clone());
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &default_cfg, &lock, &manifests),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));

    // With `@corp:registry`, accepted!
    let corp_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("@corp:registry = https://npm.corp.example/registry/"),
        &empty_env(),
        platform.clone(),
    );
    assert!(Eligibility::evaluate("ci", &[], &corp_cfg, &lock, &manifests).is_eligible());

    // 2. File tarball -> NonRegistryResolved.
    let file_tgz_lock = r#"{
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } },
            "node_modules/@corp/foo": {
                "version": "1.0.0",
                "resolved": "file:vendor/foo-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
            }
        }
    }"#;
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &[],
            &default_cfg,
            &Lockfile::parse(file_tgz_lock).unwrap(),
            &manifests
        ),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));

    // 3. Missing integrity -> MissingIntegrity.
    let no_int_lock = r#"{
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } },
            "node_modules/@corp/foo": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz"
            }
        }
    }"#;
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &[],
            &default_cfg,
            &Lockfile::parse(no_int_lock).unwrap(),
            &manifests
        ),
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity { .. })
    ));

    // 4. SHA-1 only integrity -> UnsupportedIntegrity.
    let sha1_lock = r#"{
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "@corp/foo": "1.0.0" } },
            "node_modules/@corp/foo": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/@corp/foo/-/foo-1.0.0.tgz",
                "integrity": "sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA="
            }
        }
    }"#;
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &[],
            &default_cfg,
            &Lockfile::parse(sha1_lock).unwrap(),
            &manifests
        ),
        Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity { .. })
    ));
}

#[test]
fn rejects_workspace_manifest_drift_and_untracked_workspace() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    let platform = Platform::new("darwin", "arm64", None::<String>);

    // Baseline is eligible.
    assert!(
        evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime())
        )
        .is_eligible()
    );

    // Edit workspace dependency spec -> ManifestOutOfSync.
    let pkg_a_path = tmp.path().join("packages/pkg-a/package.json");
    let orig = fs::read_to_string(&pkg_a_path).unwrap();
    fs::write(&pkg_a_path, orig.replace("^1.3.0", "^1.4.0")).unwrap();
    let res = evaluate_dir(
        tmp.path(),
        &["ci".to_owned()],
        platform.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(matches!(
        res,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "packages/pkg-a"
    ));

    // Restore pkg-a and add an untracked workspace on disk -> WorkspaceOutOfSync.
    fs::write(&pkg_a_path, orig).unwrap();
    let pkg_c_dir = tmp.path().join("packages/pkg-c");
    fs::create_dir_all(&pkg_c_dir).unwrap();
    fs::write(
        pkg_c_dir.join("package.json"),
        r#"{ "name": "@demo/pkg-c", "version": "1.0.0" }"#,
    )
    .unwrap();
    let res_ws = evaluate_dir(
        tmp.path(),
        &["ci".to_owned()],
        platform,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(matches!(
        res_ws,
        Eligibility::Ineligible(IneligibleReason::WorkspaceOutOfSync { .. })
    ));
}

// ============================================================================
// Real `npm` Parity Tests (skipped cleanly if `npm` is absent)
// ============================================================================

#[test]
fn real_npm_parity_typescript_matches_exact_package_paths() {
    if !npm_available() {
        eprintln!(
            "skipping real_npm_parity_typescript_matches_exact_package_paths: `npm` not found"
        );
        return;
    }

    let tmp = typescript_copy();
    let host = Platform::detect_best_effort();

    // 1. Default `npm ci --dry-run --json` vs our Plan (exact path -> (name, version) equality).
    let out = run_real_npm_ci_dry_run(tmp.path(), &["--json"]);
    assert!(
        out.status.success(),
        "real npm ci --dry-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let Some(npm_pkgs) =
        parse_npm_dry_run_json_paths(&String::from_utf8_lossy(&out.stdout), tmp.path())
    else {
        skip_path_parity("real_npm_parity_typescript_matches_exact_package_paths");
        return;
    };

    let Eligibility::Eligible(plan) = evaluate_dir(
        tmp.path(),
        &["ci".to_owned()],
        host.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    ) else {
        panic!("expected TypeScript to be eligible");
    };

    let our_pkgs: BTreeMap<String, (String, String)> = plan
        .nodes
        .iter()
        .map(|node| {
            (
                node.path.clone(),
                (node.name.clone(), node.version.clone().unwrap_or_default()),
            )
        })
        .collect();
    assert_eq!(
        our_pkgs, npm_pkgs,
        "our Fast-Path Plan must match real npm ci --dry-run path-for-path"
    );

    // 2. `--omit=optional` parity.
    let out_no_opt = run_real_npm_ci_dry_run(tmp.path(), &["--omit=optional", "--json"]);
    assert!(out_no_opt.status.success());
    let npm_no_opt =
        parse_npm_dry_run_json_paths(&String::from_utf8_lossy(&out_no_opt.stdout), tmp.path())
            .unwrap();

    let Eligibility::Eligible(plan_no_opt) = evaluate_dir(
        tmp.path(),
        &["ci".to_owned(), "--omit=optional".to_owned()],
        host.clone(),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    ) else {
        panic!("expected TypeScript --omit=optional eligible");
    };
    let our_no_opt: BTreeMap<String, (String, String)> = plan_no_opt
        .nodes
        .iter()
        .map(|node| {
            (
                node.path.clone(),
                (node.name.clone(), node.version.clone().unwrap_or_default()),
            )
        })
        .collect();
    assert_eq!(our_no_opt, npm_no_opt);

    // 3. `--omit=dev` parity (TypeScript only has devDependencies -> 0 packages).
    let out_no_dev = run_real_npm_ci_dry_run(tmp.path(), &["--omit=dev", "--json"]);
    assert!(out_no_dev.status.success());
    let npm_no_dev =
        parse_npm_dry_run_json_paths(&String::from_utf8_lossy(&out_no_dev.stdout), tmp.path())
            .unwrap();
    let Eligibility::Eligible(plan_no_dev) = evaluate_dir(
        tmp.path(),
        &["ci".to_owned(), "--omit=dev".to_owned()],
        host,
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    ) else {
        panic!("expected TypeScript --omit=dev eligible");
    };
    assert!(npm_no_dev.is_empty());
    assert!(plan_no_dev.nodes.is_empty());
}

#[test]
fn real_npm_parity_rejects_out_of_sync_and_workspace_drift_and_bad_platform() {
    if !npm_available() {
        eprintln!("skipping real_npm_parity_rejects_*: `npm` not found");
        return;
    }

    let host = Platform::detect_best_effort();

    // 1. Root out-of-sync fixture: both real npm ci and npm-reflink reject it.
    let tmp_oos = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("out-of-sync"), tmp_oos.path());
    let npm_oos = run_real_npm_ci_dry_run(tmp_oos.path(), &[]);
    assert!(
        !npm_oos.status.success(),
        "expected real npm ci to reject out-of-sync fixture"
    );
    assert!(matches!(
        evaluate_dir(
            tmp_oos.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime())
        ),
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
    ));

    // 2. Workspace drift: both real npm ci and npm-reflink reject it.
    let tmp_ws = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp_ws.path());
    let pkg_a = tmp_ws.path().join("packages/pkg-a/package.json");
    let orig = fs::read_to_string(&pkg_a).unwrap();
    fs::write(&pkg_a, orig.replace("^1.3.0", "^9.9.9")).unwrap();
    let npm_ws = run_real_npm_ci_dry_run(tmp_ws.path(), &[]);
    assert!(
        !npm_ws.status.success(),
        "expected real npm ci to reject workspace out-of-sync"
    );
    assert!(matches!(
        evaluate_dir(
            tmp_ws.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime())
        ),
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
    ));

    // 3. Required package with incompatible OS: both real npm ci (`EBADPLATFORM`) and npm-reflink reject it.
    let tmp_plat = TempDir::new().unwrap();
    fs::write(
        tmp_plat.path().join("package.json"),
        r#"{ "name": "bad-plat", "version": "1.0.0", "dependencies": { "impossible": "1.0.0" } }"#,
    )
    .unwrap();
    fs::write(
        tmp_plat.path().join("package-lock.json"),
        r#"{
            "name": "bad-plat",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "bad-plat", "version": "1.0.0", "dependencies": { "impossible": "1.0.0" } },
                "node_modules/impossible": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/impossible/-/impossible-1.0.0.tgz",
                    "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
                    "os": ["plan9-impossible-os"]
                }
            }
        }"#,
    )
    .unwrap();
    let npm_plat = run_real_npm_ci_dry_run(tmp_plat.path(), &[]);
    assert!(
        !npm_plat.status.success(),
        "expected real npm ci to fail with EBADPLATFORM"
    );
    assert!(matches!(
        evaluate_dir(
            tmp_plat.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime())
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { .. })
    ));

    // 4. `package-lock=false` in `.npmrc`: real `npm ci` ignores it (`ci.js#L54`) and succeeds.
    let tmp_pl = typescript_copy();
    fs::write(tmp_pl.path().join(".npmrc"), "package-lock = false\n").unwrap();
    let npm_pl = run_real_npm_ci_dry_run(tmp_pl.path(), &[]);
    assert!(
        npm_pl.status.success(),
        "expected real npm ci to succeed even with package-lock=false: {}",
        String::from_utf8_lossy(&npm_pl.stderr)
    );
    assert!(
        evaluate_dir(
            tmp_pl.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime())
        )
        .is_eligible()
    );
    assert!(matches!(
        evaluate_dir(tmp_pl.path(), &["install".to_owned()], host, &empty_env(), None, Some(&no_npm_runtime())),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
            if key == "package-lock"
    ));
}

/// Benchmarks parse + evaluate of the vendored TypeScript lockfile. Run in release mode with:
/// `cargo test --release -p npm-reflink-core --test eligibility bench_typescript_parse_and_evaluate -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_typescript_parse_and_evaluate() {
    let dir = fixtures_dir().join("typescript");
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(&dir).unwrap();
    let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));

    // Warmup
    for _ in 0..5 {
        let lock = Lockfile::parse(&raw).unwrap();
        let res = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests);
        assert!(res.is_eligible());
    }

    let iters = 100u32;
    let start = Instant::now();
    for _ in 0..iters {
        let lock = Lockfile::parse(&raw).unwrap();
        let res = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests);
        assert!(res.is_eligible());
    }
    let elapsed = start.elapsed();
    let per_iter_ms = elapsed.as_secs_f64() * 1000.0 / f64::from(iters);
    eprintln!(
        "TypeScript lockfile parse + evaluate: {per_iter_ms:.3} ms/iter ({iters} iterations, total {:.2} ms)",
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        per_iter_ms < 10.0,
        "expected TypeScript parse + evaluate < 10 ms in release mode, got {per_iter_ms:.3} ms"
    );
}

// ============================================================================
// Overrides, workspace glob syntax and global config discovery
// ============================================================================

fn monorepo_plan_paths(
    dir: &std::path::Path,
    env: &BTreeMap<String, String>,
    runtime: &NpmRuntime,
) -> BTreeSet<String> {
    let decision = evaluate_dir(
        dir,
        &["ci".to_owned()],
        Platform::new("darwin", "arm64", None::<String>),
        env,
        None,
        Some(runtime),
    );
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected workspace-monorepo to be eligible, got: {decision:?}");
    };
    plan.nodes.into_iter().map(|n| n.path).collect()
}

#[test]
fn unknown_npm_runtime_is_ineligible() {
    let decision = evaluate_dir(
        &fixtures_dir().join("workspace-monorepo"),
        &["ci".to_owned()],
        Platform::new("darwin", "arm64", None::<String>),
        &empty_env(),
        None,
        None,
    );
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::UnknownNpmRuntime)
    );
}

#[test]
fn typescript_root_overrides_are_verified_against_the_locked_tree() {
    let evaluate = |dir: &std::path::Path| {
        evaluate_dir(
            dir,
            &["ci".to_owned()],
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
        )
    };
    // The pristine fixture declares `"typescript@*": "$typescript"`, which resolves to the root
    // `devDependencies` spec `^5.9.3` that the locked `typescript@5.9.3` satisfies.
    assert!(evaluate(&fixtures_dir().join("typescript")).is_eligible());

    // An empty `overrides` object changes nothing in npm.
    let tmp = typescript_copy();
    set_manifest_field(
        &tmp.path().join("package.json"),
        "overrides",
        serde_json::json!({}),
    );
    assert!(evaluate(tmp.path()).is_eligible());

    // Syntax outside the verified subset falls back with the offending override named.
    set_manifest_field(
        &tmp.path().join("package.json"),
        "overrides",
        serde_json::json!({ "has-flag": "latest" }),
    );
    let Eligibility::Ineligible(reason @ IneligibleReason::UnsupportedOverride { .. }) =
        evaluate(tmp.path())
    else {
        panic!("expected a dist-tag override to be unsupported");
    };
    assert!(
        reason.to_string().contains("`has-flag` value `latest`"),
        "{reason}"
    );
}

/// Sets root `overrides` on the TypeScript fixture after its lockfile was generated and checks
/// that the gate and real `npm ci --dry-run` agree on each case.
#[test]
fn real_npm_parity_root_overrides() {
    enum Expect {
        Eligible,
        NotSatisfied(&'static str),
        Conflict(&'static str),
        Unsupported(&'static str),
    }
    // Raw JSON, because key order decides which same-name rule applies.
    let cases = [
        // Root-level override the locked `has-flag@4.0.0` satisfies.
        (r#"{ "has-flag": "^4.0.0" }"#, Expect::Eligible),
        // Nested override that holds across `mocha`'s subtree, including the hoisted
        // `supports-color@7.2.0` it reaches through `log-symbols` and `chalk`.
        (
            r#"{ "mocha": { "supports-color": "^8.1.1 || ^7.1.0" } }"#,
            Expect::Eligible,
        ),
        // Two unrelated flat overrides whose subtrees share hoisted packages with dependencies
        // (`debug`, `minimatch`, `find-up`).
        (
            r#"{ "eslint": "$eslint", "mocha": "$mocha" }"#,
            Expect::Eligible,
        ),
        // Two unrelated nested overrides with disjoint rules sharing hoisted `debug -> ms`.
        (
            r#"{ "eslint": { "unused-a": "1.0.0" }, "mocha": { "unused-b": "2.0.0" } }"#,
            Expect::Eligible,
        ),
        // Two unrelated nested overrides with compatible ranges on the same rule key (`ms`).
        (
            r#"{ "eslint": { "ms": "^2.1.3" }, "mocha": { "ms": "^2.0.0" } }"#,
            Expect::Eligible,
        ),
        // Two unrelated nested overrides with genuinely conflicting ranges for the same key fall
        // back (npm 11.2+ rejects the lockfile via `Edge#error`; npm 10 and 11.0 to 11.1 accept it).
        (
            r#"{ "eslint": { "unused-x": "1.0.0" }, "mocha": { "unused-x": "2.0.0" } }"#,
            Expect::Unsupported("conflicting overrides"),
        ),
        // Same-name selectors for the hoisted `glob@10.5.0` and `mocha`'s nested `glob@8.1.0`.
        (
            r#"{ "glob@10": "$glob", "glob@8": "8.1.0" }"#,
            Expect::Eligible,
        ),
        // Both rules match `glob@^8.1.0`, but `glob@10` comes first and keeps `^10.5.0`...
        (
            r#"{ "glob@10": "$glob", "glob@>=8": "8.1.0" }"#,
            Expect::Eligible,
        ),
        // ...while `glob@>=8` first also takes the root `glob@^10.5.0` edge (npm `EOVERRIDE`).
        (
            r#"{ "glob@>=8": "8.1.0", "glob@10": "$glob" }"#,
            Expect::Conflict("glob"),
        ),
        // A `*` key names a package `*`, so the rule and its nested rules never apply.
        (
            r#"{ "*": { "glob": "1.0.0" }, "mocha": { "*": "9.9.9" } }"#,
            Expect::Eligible,
        ),
        // Transitive-only override added after lockfile generation: the root dependency maps
        // still match, but no locked `has-flag` satisfies it.
        (
            r#"{ "has-flag": "3.0.0" }"#,
            Expect::NotSatisfied("node_modules/has-flag"),
        ),
        // Nested override: only `chalk`'s edge changes, and the hoisted `supports-color@7.2.0`
        // does not satisfy it.
        (
            r#"{ "chalk": { "supports-color": "8.1.1" } }"#,
            Expect::NotSatisfied("node_modules/supports-color"),
        ),
        // Override that changes a root `devDependencies` spec (npm `EOVERRIDE`).
        (
            r#"{ "typescript": "5.0.0" }"#,
            Expect::Conflict("typescript"),
        ),
    ];
    let npm = npm_available();
    let npm_ver = npm_version_on_path();
    // npm 11.2.0 added `OverrideSet.doOverrideSetsConflict` to `Edge#error`; npm 10 and npm 11.0
    // to 11.1 accept conflicting rules in unrelated override sets.
    let npm_checks_override_set_conflicts = npm_ver
        .as_deref()
        .and_then(|v| {
            let mut parts = v.split('.').map(|part| part.parse::<u32>().ok());
            Some((parts.next()??, parts.next()??))
        })
        .is_none_or(|version| version >= (11, 2));
    let (_rt_tmp, runtime) = npm_runtime_with_version(npm_ver.as_deref().unwrap_or("11.20.0"));
    let host = Platform::detect_best_effort();
    for (overrides, expect) in cases {
        let tmp = typescript_copy();
        set_manifest_field_raw(&tmp.path().join("package.json"), "overrides", overrides);
        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&runtime),
        );
        match (&expect, &decision) {
            (Expect::Eligible, Eligibility::Eligible(_)) => {}
            (
                Expect::NotSatisfied(path),
                Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { path: p, .. }),
            ) if p == path => {}
            (
                Expect::Conflict(expected),
                Eligibility::Ineligible(IneligibleReason::OverrideConflict { name, .. }),
            ) if name == expected => {}
            (
                Expect::Unsupported(needle),
                Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail }),
            ) if detail.contains(needle) => {}
            _ => panic!("unexpected decision for {overrides}: {decision:?}"),
        }
        if !npm {
            eprintln!("skipping real npm check for {overrides}: `npm` not found");
            continue;
        }

        let out = run_real_npm_ci_dry_run(tmp.path(), &["--json", "--loglevel=verbose"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        match (expect, decision) {
            (Expect::Eligible, Eligibility::Eligible(plan)) => {
                assert!(
                    out.status.success(),
                    "expected real npm ci to accept {overrides}: {stderr}"
                );
                let Some(npm_pkgs) =
                    parse_npm_dry_run_json_paths(&String::from_utf8_lossy(&out.stdout), tmp.path())
                else {
                    skip_path_parity("real_npm_parity_root_overrides");
                    continue;
                };
                let our_pkgs: BTreeMap<String, (String, String)> = plan
                    .nodes
                    .into_iter()
                    .map(|n| (n.path, (n.name, n.version.unwrap_or_default())))
                    .collect();
                assert_eq!(our_pkgs, npm_pkgs, "plan differs from npm for {overrides}");
            }
            // Online npm reports the lockfile out of sync; offline it fails fetching the
            // packument it needs to re-resolve the stale edge.
            (Expect::NotSatisfied(_), _) => assert!(
                !out.status.success()
                    && (stderr.contains("in sync") || stderr.contains("ENOTCACHED")),
                "expected real npm ci to reject {overrides}: {stderr}"
            ),
            (Expect::Conflict(_), _) => assert!(
                !out.status.success() && stderr.contains("conflicts with direct dependency"),
                "expected real npm ci to raise EOVERRIDE for {overrides}: {stderr}"
            ),
            (Expect::Unsupported(_), _) if npm_checks_override_set_conflicts => assert!(
                !out.status.success()
                    && (stderr.contains("in sync") || stderr.contains("ENOTCACHED")),
                "expected real npm {npm_ver:?} ci to reject conflicting {overrides}: {stderr}"
            ),
            (Expect::Unsupported(_), _) => {}
            (Expect::Eligible, _) => unreachable!(),
        }
    }
}

#[test]
fn early_npm11_preserves_structural_override_fallback() {
    let tmp = TempDir::new().unwrap();
    let pkg = serde_json::json!({
        "name": "unrelated-flat",
        "version": "1.0.0",
        "dependencies": { "pkg-a": "^1.0.0", "pkg-b": "^1.0.0" },
        "overrides": { "pkg-a": "^1.0.0", "pkg-b": "^1.0.0" }
    });
    let lock = serde_json::json!({
        "name": "unrelated-flat",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "unrelated-flat",
                "version": "1.0.0",
                "dependencies": { "pkg-a": "^1.0.0", "pkg-b": "^1.0.0" }
            },
            "node_modules/pkg-a": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
                "dependencies": { "shared-pkg": "^1.0.0" }
            },
            "node_modules/pkg-b": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/pkg-b/-/pkg-b-1.0.0.tgz",
                "integrity": "sha512-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA==",
                "dependencies": { "shared-pkg": "^1.0.0" }
            },
            "node_modules/shared-pkg": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/shared-pkg/-/shared-pkg-1.0.0.tgz",
                "integrity": "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA==",
                "dependencies": { "leaf-pkg": "^1.0.0" }
            },
            "node_modules/leaf-pkg": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/leaf-pkg/-/leaf-pkg-1.0.0.tgz",
                "integrity": "sha512-DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDA=="
            }
        }
    });
    fs::write(
        tmp.path().join("package.json"),
        serde_json::to_string_pretty(&pkg).unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let eval = |runtime: &NpmRuntime| {
        evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(runtime),
        )
    };

    // npm 11.2.0–11.6.2 preserve the structural fallback.
    for ver in ["11.2.0", "11.6.2"] {
        let (_dir, rt) = npm_runtime_with_version(ver);
        let decision = eval(&rt);
        assert!(
            matches!(
                &decision,
                Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
                    if detail.contains("unrelated overrides `pkg-a` and `pkg-b`")
            ),
            "expected structural fallback on npm {ver}, got {decision:?}"
        );
    }
    // npm 11.6.3 falls back for any non-empty overrides (its `Edge#error` passes
    // `this.#to.overrides` to `doOverrideSetsConflict` without guarding that it is defined).
    {
        let (_dir, rt) = npm_runtime_with_version("11.6.3");
        let decision = eval(&rt);
        assert!(
            matches!(
                &decision,
                Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
                    if detail.contains("npm 11.6.3")
            ),
            "expected npm 11.6.3 fallback, got {decision:?}"
        );
    }
    assert!(
        matches!(
            eval(&no_npm_runtime()),
            Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { .. })
        ),
        "unknown runtime should stay conservative"
    );

    // npm 10, npm 11.0–11.1 (whose `edge.js` is npm 10's), npm 11.6.4+, and npm 12+ accept
    // non-conflicting unrelated override contexts.
    for ver in [
        "10.9.3", "10.9.11", "11.0.0", "11.1.0", "11.6.4", "11.21.3", "12.2.3",
    ] {
        let (_dir, rt) = npm_runtime_with_version(ver);
        let decision = eval(&rt);
        assert!(
            decision.is_eligible(),
            "expected Eligible on npm {ver}, got {decision:?}"
        );
    }

    // Installed Arborist files take precedence over package.json version when present.
    let make_arborist = |ver: &str, edge_js: &str, override_set_js: &str| {
        let (dir, rt) = npm_runtime_with_version(ver);
        let lib = rt.npm_dir.join("node_modules/@npmcli/arborist/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("edge.js"), edge_js).unwrap();
        fs::write(lib.join("override-set.js"), override_set_js).unwrap();
        (dir, rt)
    };

    let (_d1, rt_structural) = make_arborist(
        "11.6.2",
        "} else if (this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static doOverrideSetsConflict (first, second) { return this.findSpecificOverrideSet(first, second) === undefined }",
    );
    assert!(matches!(
        eval(&rt_structural),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
            if detail.contains("unrelated overrides `pkg-a` and `pkg-b`")
    ));

    // Faithful published npm 11.6.3 `edge.js` line: `this.#to.overrides` appears as an argument
    // to `doOverrideSetsConflict` without being guarded beforehand.
    let (_d2, rt_1163_bug) = make_arborist(
        "11.6.3",
        "} else if (this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static haveConflictingRules (first, second) { return false }",
    );
    assert!(matches!(
        eval(&rt_1163_bug),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
            if detail.contains("npm 11.6.3")
    ));

    let (_d3, rt_semantic) = make_arborist(
        "11.6.4",
        "} else if (this.overrides && this.#to.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static haveConflictingRules (first, second) { return false }",
    );
    assert!(eval(&rt_semantic).is_eligible());

    let (_d4, rt_npm10) = make_arborist("10.9.11", "if (!this.satisfiedBy(this.#to)) {}", "");
    assert!(eval(&rt_npm10).is_eligible());

    // Even a single simple override (no incomparable contexts) falls back on npm 11.6.3 while
    // staying eligible on npm 11.6.2 and npm 11.6.4.
    set_manifest_field(
        &tmp.path().join("package.json"),
        "overrides",
        serde_json::json!({ "leaf-pkg": "1.0.0" }),
    );
    assert!(eval(&rt_structural).is_eligible());
    assert!(matches!(
        eval(&rt_1163_bug),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
            if detail.contains("npm 11.6.3")
    ));
    let (_d_1163_ver_only, rt_1163_ver_only) = npm_runtime_with_version("11.6.3");
    assert!(matches!(
        eval(&rt_1163_ver_only),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { detail })
            if detail.contains("npm 11.6.3")
    ));
    assert!(eval(&rt_semantic).is_eligible());
}

/// Verifies version-qualified `name@range` overrides that replace a dependency with a different
/// major version:
/// - npm 11.2+ and 12+ (`getEdgeRule` matches `edge.rawSpec`) accept them in any lockfile key order.
/// - npm 10 and npm 11.0–11.1 (`getEdgeRule` matches `edge.spec`) accept them only when
///   `#resolveNodes` reloads the edge an even number of times and `from` cannot inherit a
///   same-name override rule from an ancestor or dependency edge, and reject odd-reload or
///   inherited-rule orders.
#[test]
fn version_qualified_major_overrides_match_real_npm_and_runtime_detection() {
    let sri_a = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let sri_b = "sha512-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA==";
    let sri_c = "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA==";

    // Raw JSON strings to preserve exact `packages` key order.
    // Tuple: (label, pkg, lock, expect_effective_spec, expect_raw_spec, assert_real_on_early_npm11)
    let cases = [
        (
            "nested-even",
            r#"{
                "name": "ov-nested-even",
                "version": "1.0.0",
                "dependencies": { "pkg-target": "^7.0.0", "pkg-parent": "^5.0.0" },
                "overrides": { "pkg-target@10": "14.0.2", "pkg-target@11": "14.0.2" }
            }"#,
            format!(
                r#"{{
                "name": "ov-nested-even",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-nested-even", "version": "1.0.0", "dependencies": {{ "pkg-target": "^7.0.0", "pkg-parent": "^5.0.0" }} }},
                    "node_modules/pkg-target": {{ "version": "7.2.3", "resolved": "https://registry.npmjs.org/pkg-target/-/pkg-target-7.2.3.tgz", "integrity": "{sri_a}" }},
                    "node_modules/pkg-parent": {{ "version": "5.0.10", "resolved": "https://registry.npmjs.org/pkg-parent/-/pkg-parent-5.0.10.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-target": "^10.3.7" }} }},
                    "node_modules/pkg-parent/node_modules/pkg-target": {{ "version": "14.0.2", "resolved": "https://registry.npmjs.org/pkg-target/-/pkg-target-14.0.2.tgz", "integrity": "{sri_c}" }}
                }}
            }}"#
            ),
            true,
            true,
            true,
        ),
        (
            "hoisted-z-after-c-odd",
            r#"{
                "name": "ov-hoisted-odd",
                "version": "1.0.0",
                "dependencies": { "pkg-z": "^1.0.0" },
                "overrides": { "pkg-c@^1": "2.0.0" }
            }"#,
            format!(
                r#"{{
                "name": "ov-hoisted-odd",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-hoisted-odd", "version": "1.0.0", "dependencies": {{ "pkg-z": "^1.0.0" }} }},
                    "node_modules/pkg-c": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-2.0.0.tgz", "integrity": "{sri_a}" }},
                    "node_modules/pkg-z": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-z/-/pkg-z-1.0.0.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-c": "^1.0.0" }} }}
                }}
            }}"#
            ),
            false,
            true,
            true,
        ),
        (
            "nested-a-c-anmc-odd",
            r#"{
                "name": "ov-nested-odd",
                "version": "1.0.0",
                "dependencies": { "pkg-a": "^1.0.0", "pkg-c": "^0.5.0" },
                "overrides": { "pkg-c@^1": "2.0.0" }
            }"#,
            format!(
                r#"{{
                "name": "ov-nested-odd",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-nested-odd", "version": "1.0.0", "dependencies": {{ "pkg-a": "^1.0.0", "pkg-c": "^0.5.0" }} }},
                    "node_modules/pkg-a": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-c": "^1.0.0" }} }},
                    "node_modules/pkg-c": {{ "version": "0.5.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-0.5.0.tgz", "integrity": "{sri_b}" }},
                    "node_modules/pkg-a/node_modules/pkg-c": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-2.0.0.tgz", "integrity": "{sri_c}" }}
                }}
            }}"#
            ),
            false,
            true,
            true,
        ),
        (
            "inherited-same-name-ancestor",
            r#"{
                "name": "ov-inherited-ancestor",
                "version": "1.0.0",
                "dependencies": { "pkg-z": "^1.0.0" },
                "overrides": { "pkg-c@^1": "2.0.0", "pkg-c@^0.5": "3.0.0" }
            }"#,
            format!(
                r#"{{
                "name": "ov-inherited-ancestor",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-inherited-ancestor", "version": "1.0.0", "dependencies": {{ "pkg-z": "^1.0.0" }} }},
                    "node_modules/pkg-c": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-2.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-a": "^1.0.0" }} }},
                    "node_modules/pkg-c/node_modules/pkg-a": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-c": "^0.5.0" }} }},
                    "node_modules/pkg-c/node_modules/pkg-a/node_modules/pkg-c": {{ "version": "3.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-3.0.0.tgz", "integrity": "{sri_c}" }},
                    "node_modules/pkg-z": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-z/-/pkg-z-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-c": "^2.0.0" }} }}
                }}
            }}"#
            ),
            false,
            true,
            false,
        ),
        (
            "inherited-via-dep-edge",
            r#"{
                "name": "ov-inherited-dep",
                "version": "1.0.0",
                "dependencies": { "pkg-z": "^1.0.0" },
                "overrides": { "pkg-c@^1": "2.0.0", "pkg-c@^0.5": "3.0.0" }
            }"#,
            format!(
                r#"{{
                "name": "ov-inherited-dep",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-inherited-dep", "version": "1.0.0", "dependencies": {{ "pkg-z": "^1.0.0" }} }},
                    "node_modules/pkg-x": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-x/-/pkg-x-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-a": "^1.0.0" }} }},
                    "node_modules/pkg-c": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-2.0.0.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-x": "^1.0.0" }} }},
                    "node_modules/pkg-x/node_modules/pkg-a": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz", "integrity": "{sri_c}", "dependencies": {{ "pkg-c": "^0.5.0" }} }},
                    "node_modules/pkg-x/node_modules/pkg-a/node_modules/pkg-c": {{ "version": "3.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-3.0.0.tgz", "integrity": "{sri_a}" }},
                    "node_modules/pkg-z": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-z/-/pkg-z-1.0.0.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-c": "^2.0.0" }} }}
                }}
            }}"#
            ),
            false,
            true,
            false,
        ),
        (
            "temporary-hoisted-target",
            r#"{
                "name": "ov-temp-target",
                "version": "1.0.0",
                "dependencies": { "pkg-y": "^1.0.0", "pkg-z": "^1.0.0" },
                "overrides": { "pkg-c@^1": "2.0.0", "pkg-c@^0.5": "3.0.0" }
            }"#,
            format!(
                r#"{{
                "name": "ov-temp-target",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {{
                    "": {{ "name": "ov-temp-target", "version": "1.0.0", "dependencies": {{ "pkg-y": "^1.0.0", "pkg-z": "^1.0.0" }} }},
                    "node_modules/pkg-x": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-x/-/pkg-x-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-a": "^1.0.0" }} }},
                    "node_modules/pkg-c": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-2.0.0.tgz", "integrity": "{sri_b}", "dependencies": {{ "pkg-x": "^2.0.0" }} }},
                    "node_modules/pkg-c/node_modules/pkg-x": {{ "version": "2.0.0", "resolved": "https://registry.npmjs.org/pkg-x/-/pkg-x-2.0.0.tgz", "integrity": "{sri_c}" }},
                    "node_modules/pkg-x/node_modules/pkg-a": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-c": "^0.5.0" }} }},
                    "node_modules/pkg-x/node_modules/pkg-a/node_modules/pkg-c": {{ "version": "3.0.0", "resolved": "https://registry.npmjs.org/pkg-c/-/pkg-c-3.0.0.tgz", "integrity": "{sri_b}" }},
                    "node_modules/pkg-y": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-y/-/pkg-y-1.0.0.tgz", "integrity": "{sri_c}", "dependencies": {{ "pkg-x": "^1.0.0" }} }},
                    "node_modules/pkg-z": {{ "version": "1.0.0", "resolved": "https://registry.npmjs.org/pkg-z/-/pkg-z-1.0.0.tgz", "integrity": "{sri_a}", "dependencies": {{ "pkg-c": "^2.0.0" }} }}
                }}
            }}"#
            ),
            false,
            true,
            false,
        ),
    ];

    let make_arborist = |ver: &str, edge_js: &str, override_set_js: &str| {
        let (dir, rt) = npm_runtime_with_version(ver);
        let lib = rt.npm_dir.join("node_modules/@npmcli/arborist/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("edge.js"), edge_js).unwrap();
        fs::write(lib.join("override-set.js"), override_set_js).unwrap();
        (dir, rt)
    };
    let (_d10, rt10) = make_arborist(
        "10.9.9",
        "if (!this.satisfiedBy(this.#to)) {}",
        "getEdgeRule (edge) { let spec = npa(`${edge.name}@${edge.spec}`) }\ngetNodeRule (node) {}",
    );
    let (_d11_1, rt11_1) = make_arborist(
        "11.1.0",
        "if (!this.satisfiedBy(this.#to)) {}",
        "getEdgeRule (edge) { let spec = npa(`${edge.name}@${edge.spec}`) }\ngetNodeRule (node) {}",
    );
    let (_d11, rt11) = make_arborist(
        "11.21.1",
        "} else if (this.overrides && this.#to.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "getEdgeRule (edge) { let spec = npa(`${edge.name}@${edge.rawSpec || edge.spec}`) }\ngetNodeRule (node) {}\nstatic haveConflictingRules (first, second) { return false }",
    );
    let (_d10_ver, rt10_ver) = npm_runtime_with_version("10.9.9");
    let (_d11_0_ver, rt11_0_ver) = npm_runtime_with_version("11.0.0");
    let (_d11_1_ver, rt11_1_ver) = npm_runtime_with_version("11.1.0");
    let (_d11_2_ver, rt11_2_ver) = npm_runtime_with_version("11.2.0");
    let (_d12_ver, rt12_ver) = npm_runtime_with_version("12.2.0");

    let npm = npm_available();
    let npm_ver = npm_version_on_path();
    let npm_semver = npm_ver.as_deref().and_then(|v| {
        let mut parts = v.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next()?.parse::<u32>().ok()?;
        let patch = parts
            .next()?
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse::<u32>()
            .ok()?;
        Some((major, minor, patch))
    });
    let real_matches_raw_spec =
        npm_semver.is_some_and(|(major, minor, _)| major >= 12 || (major == 11 && minor >= 2));
    let real_is_early_npm11 = matches!(npm_semver, Some((11, 0 | 1, _)));
    let host = Platform::detect_best_effort();

    for (label, pkg, lock, expect_effective_spec, expect_raw_spec, assert_real_on_early_npm11) in
        cases
    {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("package.json"), pkg).unwrap();
        fs::write(tmp.path().join("package-lock.json"), &lock).unwrap();

        for (name, rt, expected) in [
            ("npm 10 arborist", &rt10, expect_effective_spec),
            ("npm 10 version-only", &rt10_ver, expect_effective_spec),
            ("npm 11.0 version-only", &rt11_0_ver, expect_effective_spec),
            ("npm 11.1 arborist", &rt11_1, expect_effective_spec),
            ("npm 11.1 version-only", &rt11_1_ver, expect_effective_spec),
            ("unknown runtime", &no_npm_runtime(), expect_effective_spec),
            ("npm 11.2 version-only", &rt11_2_ver, expect_raw_spec),
            ("npm 11 arborist", &rt11, expect_raw_spec),
            ("npm 12 version-only", &rt12_ver, expect_raw_spec),
        ] {
            let decision = evaluate_dir(
                tmp.path(),
                &["ci".to_owned()],
                host.clone(),
                &empty_env(),
                None,
                Some(rt),
            );
            assert_eq!(
                decision.is_eligible(),
                expected,
                "{label} on {name}: expected eligible={expected}, got {decision:?}"
            );
        }

        // Major-only `with_npm_major(Some(11))` cannot distinguish npm 11.0–11.1 from 11.2+ and
        // must stay conservative, whereas `Some(12)` unambiguously matches `edge.rawSpec`.
        let lockfile = Lockfile::parse(&lock).unwrap();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: npm_reflink_core::lockfile::Manifest::parse(pkg).unwrap(),
            workspaces: BTreeMap::new(),
        };
        for (major, expected) in [
            (10, expect_effective_spec),
            (11, expect_effective_spec),
            (12, expect_raw_spec),
        ] {
            let cfg = NpmConfig::new(host.clone()).with_npm_major(Some(major));
            let decision = Eligibility::evaluate("ci", &[], &cfg, &lockfile, &manifests);
            assert_eq!(
                decision.is_eligible(),
                expected,
                "{label} with major-only npm {major}: expected eligible={expected}, got {decision:?}"
            );
        }

        if npm && npm_ver.as_deref() != Some("11.6.3") {
            let out = run_real_npm_ci_dry_run(tmp.path(), &["--json", "--loglevel=verbose"]);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if real_is_early_npm11 && !assert_real_on_early_npm11 {
                // Early npm 11 conservatively falls back on inherited-rule cases; verify no false positive.
                assert!(!expect_effective_spec);
            } else {
                let expected_real = if real_matches_raw_spec {
                    expect_raw_spec
                } else {
                    expect_effective_spec
                };
                assert_eq!(
                    out.status.success(),
                    expected_real,
                    "{label}: real npm {:?} disagreed (expected success={expected_real}): {stderr}",
                    npm_ver
                );
            }
        }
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
            serde_json::json!([pattern]),
        );
        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
        );
        assert_eq!(
            decision,
            Eligibility::Ineligible(IneligibleReason::UnsupportedWorkspacePattern {
                pattern: pattern.to_owned()
            }),
            "pattern {pattern}"
        );
    }
}

#[test]
fn workspace_wildcards_skip_dot_directories_like_npm() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    let hidden = tmp.path().join("packages/.hidden");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(
        hidden.join("package.json"),
        r#"{ "name": "@demo/hidden", "version": "1.0.0" }"#,
    )
    .unwrap();

    // `packages/*` must not pick up `packages/.hidden`, so the lockfile stays in sync.
    monorepo_plan_paths(tmp.path(), &empty_env(), &no_npm_runtime());
    if npm_available() {
        let out = run_real_npm_ci_dry_run(tmp.path(), &[]);
        assert!(
            out.status.success(),
            "expected real npm ci to ignore a dot-directory workspace: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn global_config_follows_prefix_builtin_and_node_location() {
    let project = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), project.path());
    let baseline = monorepo_plan_paths(project.path(), &empty_env(), &no_npm_runtime());
    assert!(baseline.contains("node_modules/shared-tool"));

    let omit_dev_npmrc = |dir: &std::path::Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("npmrc"), "omit=dev\n").unwrap();
    };

    // 1. `npm_config_prefix` moves the default global config to `<prefix>/etc/npmrc`.
    let prefix = TempDir::new().unwrap();
    omit_dev_npmrc(&prefix.path().join("etc"));
    let mut env = empty_env();
    env.insert(
        "NPM_CONFIG_PREFIX".to_owned(),
        prefix.path().display().to_string(),
    );
    let with_prefix = monorepo_plan_paths(project.path(), &env, &no_npm_runtime());
    assert!(!with_prefix.contains("node_modules/shared-tool"));

    // 2. `PREFIX` sets the default global prefix when no config sets `prefix`.
    let mut env = empty_env();
    env.insert("PREFIX".to_owned(), prefix.path().display().to_string());
    let with_env_prefix = monorepo_plan_paths(project.path(), &env, &no_npm_runtime());
    assert!(!with_env_prefix.contains("node_modules/shared-tool"));

    // 3. Otherwise the prefix is two levels above node (`<prefix>/bin/node`).
    let install = TempDir::new().unwrap();
    omit_dev_npmrc(&install.path().join("etc"));
    let runtime = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir: install.path().join("lib/node_modules/npm"),
        node_version: Some("v22.0.0".to_owned()),
    };
    let with_node_prefix = monorepo_plan_paths(project.path(), &empty_env(), &runtime);
    assert!(!with_node_prefix.contains("node_modules/shared-tool"));

    // 4. npm's builtin `<npm>/npmrc` applies below every other layer.
    let npm_install = TempDir::new().unwrap();
    omit_dev_npmrc(&npm_install.path().join("lib/node_modules/npm"));
    let runtime = NpmRuntime {
        node_exec_path: npm_install.path().join("bin/node"),
        npm_dir: npm_install.path().join("lib/node_modules/npm"),
        node_version: Some("v22.0.0".to_owned()),
    };
    let with_builtin = monorepo_plan_paths(project.path(), &empty_env(), &runtime);
    assert!(!with_builtin.contains("node_modules/shared-tool"));
    // ...and the project `.npmrc` still wins over it.
    fs::write(project.path().join(".npmrc"), "omit=\n").unwrap();
    let project_wins = monorepo_plan_paths(project.path(), &empty_env(), &runtime);
    assert_eq!(project_wins, baseline);
}

#[test]
fn real_npm_parity_global_config_from_prefix() {
    if !npm_available() {
        eprintln!("skipping real_npm_parity_global_config_from_prefix: `npm` not found");
        return;
    }
    let project = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), project.path());
    let prefix = TempDir::new().unwrap();
    fs::create_dir_all(prefix.path().join("etc")).unwrap();
    fs::write(prefix.path().join("etc/npmrc"), "omit=dev\n").unwrap();

    // Same isolation as `run_real_npm_ci_dry_run`, but without pinning `globalconfig`, so npm
    // derives it from `npm_config_prefix`.
    let scratch = TempDir::new().unwrap();
    let out = std::process::Command::new("npm")
        .current_dir(project.path())
        .args([
            "ci",
            "--dry-run",
            "--ignore-scripts",
            "--offline",
            "--no-audit",
            "--no-fund",
            "--json",
        ])
        .env("npm_config_userconfig", scratch.path().join("empty.npmrc"))
        .env("npm_config_cache", scratch.path().join("cache"))
        .env("npm_config_update_notifier", "false")
        .env("npm_config_prefix", prefix.path())
        .env_remove("npm_config_globalconfig")
        .env_remove("NODE_ENV")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "real npm ci --dry-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut env = empty_env();
    env.insert(
        "npm_config_prefix".to_owned(),
        prefix.path().display().to_string(),
    );
    let ours = monorepo_plan_paths(project.path(), &env, &no_npm_runtime());
    assert!(!ours.contains("node_modules/shared-tool"));

    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(npm_pkgs) = parse_npm_dry_run_json_paths(&stdout, project.path()) else {
        skip_path_parity("real_npm_parity_global_config_from_prefix");
        return;
    };
    let npm_paths: BTreeSet<String> = npm_pkgs.into_keys().collect();
    assert!(
        !npm_paths.contains("node_modules/shared-tool"),
        "npm kept the dev dependency: {npm_paths:?}"
    );
    assert_eq!(ours, npm_paths);
}

/// Every kind of npm 12 manifest extension state falls back when npm may read it (npm 12 or an
/// unknown version). npm 10 and 11 never read root `packageExtensions`, `extension-file` or
/// `.npm-extension` files, so those stay eligible there, while lockfile extension state falls back
/// on every version.
#[test]
fn manifest_extension_state_falls_back_by_npm_version() {
    type Setup = fn(&std::path::Path);
    // (case, setup, falls back on npm 10 and 11 too, expected reason fragment)
    let cases: Vec<(&str, Setup, bool, &str)> = vec![
        (
            "root packageExtensions rule",
            |dir| {
                set_manifest_field(
                    &dir.join("package.json"),
                    "packageExtensions",
                    serde_json::json!({ "left-pad@^1": { "peerDependencies": { "ms": "*" } } }),
                );
            },
            false,
            "the root `package.json` declares `packageExtensions`",
        ),
        (
            "empty root packageExtensions",
            |dir| {
                set_manifest_field(
                    &dir.join("package.json"),
                    "packageExtensions",
                    serde_json::json!({}),
                );
            },
            false,
            "declares `packageExtensions`",
        ),
        (
            "null root packageExtensions",
            |dir| {
                set_manifest_field(
                    &dir.join("package.json"),
                    "packageExtensions",
                    serde_json::Value::Null,
                );
            },
            false,
            "declares `packageExtensions`",
        ),
        (
            "root .npm-extension.mjs",
            |dir| fs::write(dir.join(".npm-extension.mjs"), "export {}\n").unwrap(),
            false,
            "`.npm-extension.mjs` is present at the project root",
        ),
        (
            "root .npm-extension.cjs directory",
            |dir| fs::create_dir(dir.join(".npm-extension.cjs")).unwrap(),
            false,
            "`.npm-extension.cjs` is present at the project root",
        ),
        (
            "workspace .npm-extension.cjs",
            |dir| fs::write(dir.join("packages/pkg-b/.npm-extension.cjs"), "\n").unwrap(),
            false,
            "`.npm-extension.cjs` is present in workspace `packages/pkg-b`",
        ),
        (
            "extension-file in project config",
            |dir| fs::write(dir.join(".npmrc"), "extension-file=tools/ext.cjs\n").unwrap(),
            false,
            "`extension-file` is set to `tools/ext.cjs` in project config",
        ),
        (
            "lockfile root packageExtensionsHash",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "",
                    "packageExtensionsHash",
                    serde_json::json!("sha512-AAAA"),
                );
            },
            true,
            "the lockfile root entry records `packageExtensionsHash`",
        ),
        (
            "lockfile root npmExtensionHash",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "",
                    "npmExtensionHash",
                    serde_json::Value::Null,
                );
            },
            true,
            "the lockfile root entry records `npmExtensionHash`",
        ),
        (
            "lockfile packageExtensionsApplied",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "node_modules/left-pad",
                    "packageExtensionsApplied",
                    serde_json::json!({ "selector": "left-pad" }),
                );
            },
            true,
            "lockfile entry `node_modules/left-pad` records `packageExtensionsApplied`",
        ),
        (
            "lockfile npmExtensionApplied",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "packages/pkg-b/node_modules/left-pad",
                    "npmExtensionApplied",
                    serde_json::json!({ "dependencies": ["ms"] }),
                );
            },
            true,
            "lockfile entry `packages/pkg-b/node_modules/left-pad` records `npmExtensionApplied`",
        ),
    ];

    let npm10 = npm_runtime_with_version("10.9.11");
    let npm11 = npm_runtime_with_version("11.21.3");
    let npm12 = npm_runtime_with_version("12.2.3");
    let npm13_pre = npm_runtime_with_version("13.0.0-pre.0");
    let runtimes = [
        ("npm 10", &npm10.1, false),
        ("npm 11", &npm11.1, false),
        ("npm 12", &npm12.1, true),
        ("npm 13 prerelease", &npm13_pre.1, true),
        ("unknown npm", &no_npm_runtime(), true),
    ];
    let evaluate = |dir: &std::path::Path, runtime: &NpmRuntime, env: &BTreeMap<String, String>| {
        evaluate_dir(
            dir,
            &["ci".to_owned()],
            Platform::new("darwin", "arm64", None::<String>),
            env,
            None,
            Some(runtime),
        )
    };

    for (runtime_name, runtime, reads_extensions) in &runtimes {
        let pristine = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), pristine.path());
        assert!(
            evaluate(pristine.path(), runtime, &empty_env()).is_eligible(),
            "{runtime_name}: the fixture without extension state must stay eligible"
        );

        for (case, setup, on_every_npm, fragment) in &cases {
            let tmp = TempDir::new().unwrap();
            copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
            setup(tmp.path());
            let decision = evaluate(tmp.path(), runtime, &empty_env());
            if *reads_extensions || *on_every_npm {
                let detail = manifest_extension_detail(&decision)
                    .unwrap_or_else(|| panic!("{runtime_name}, {case}: {decision:?}"));
                assert!(
                    detail.contains(fragment),
                    "{runtime_name}, {case}: {detail}"
                );
            } else {
                assert!(
                    decision.is_eligible(),
                    "{runtime_name}, {case}: npm without manifest extensions must stay eligible, \
                     got {decision:?}"
                );
            }
        }

        // `extension-file` from env, user, global or builtin config makes npm 12 throw
        // `ENPMEXTENSIONCONFIG`; npm 10 and 11 do not know the key. An env `null` is the path
        // `<cwd>/null`, since npm parses only non-path `'null'` strings to `null`.
        for value in [".npm-extension.mjs", "null"] {
            let mut env = empty_env();
            env.insert("npm_config_extension_file".to_owned(), value.to_owned());
            let decision = evaluate(pristine.path(), runtime, &env);
            if *reads_extensions {
                let detail = manifest_extension_detail(&decision).unwrap_or_else(|| {
                    panic!("{runtime_name}, env extension-file={value}: {decision:?}")
                });
                assert!(detail.contains("in env config"), "{detail}");
            } else {
                assert!(decision.is_eligible(), "{runtime_name}: {decision:?}");
            }
        }

        let mut user_env = empty_env();
        let user_rc = TempDir::new().unwrap();
        fs::write(user_rc.path().join("npmrc"), "extension-file=ext.mjs\n").unwrap();
        user_env.insert(
            "npm_config_userconfig".to_owned(),
            user_rc.path().join("npmrc").display().to_string(),
        );
        let decision = evaluate(pristine.path(), runtime, &user_env);
        assert_eq!(
            manifest_extension_detail(&decision).is_some(),
            *reads_extensions,
            "{runtime_name}, user extension-file: {decision:?}"
        );

        // `extension-file=null` unsets it (npm only acts on a non-null value), and a project-level
        // `null` masks a user-level path.
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
        fs::write(tmp.path().join(".npmrc"), "extension-file=null\n").unwrap();
        assert!(
            evaluate(tmp.path(), runtime, &empty_env()).is_eligible(),
            "{runtime_name}, null project extension-file"
        );
        assert!(
            evaluate(tmp.path(), runtime, &user_env).is_eligible(),
            "{runtime_name}, null project extension-file over a user path"
        );

        // `--extension-file` and `--ignore-extension` are unsupported flags on every version.
        for flag in ["--extension-file=ext.mjs", "--ignore-extension"] {
            let decision = evaluate_dir(
                pristine.path(),
                &["ci".to_owned(), flag.to_owned()],
                Platform::new("darwin", "arm64", None::<String>),
                &empty_env(),
                None,
                Some(runtime),
            );
            assert!(
                matches!(
                    decision,
                    Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
                ),
                "{runtime_name}, {flag}: {decision:?}"
            );
        }
    }

    // `ignore-extension` and `ignore-scripts` leave the root file in play: `npm ci` still hashes it.
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    fs::write(tmp.path().join(".npm-extension.mjs"), "export {}\n").unwrap();
    fs::write(
        tmp.path().join(".npmrc"),
        "ignore-extension=true\nignore-scripts=true\n",
    )
    .unwrap();
    assert!(manifest_extension_detail(&evaluate(tmp.path(), &npm12.1, &empty_env())).is_some());

    // An npm 11 that ships Arborist's extension modules is treated like npm 12.
    let backport = npm_runtime_with_version("11.99.0");
    let arborist_lib = backport.1.npm_dir.join("node_modules/@npmcli/arborist/lib");
    fs::create_dir_all(&arborist_lib).unwrap();
    fs::write(arborist_lib.join("package-extensions.js"), "").unwrap();
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    fs::write(tmp.path().join(".npm-extension.cjs"), "\n").unwrap();
    assert!(manifest_extension_detail(&evaluate(tmp.path(), &backport.1, &empty_env())).is_some());
    assert!(evaluate(tmp.path(), &npm11.1, &empty_env()).is_eligible());
}

/// A dangling `.npm-extension.mjs` symlink falls back: npm 12 treats it as absent, but the gate
/// does not resolve extension paths.
#[cfg(unix)]
#[test]
fn dangling_npm_extension_symlink_falls_back_on_npm_12() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    std::os::unix::fs::symlink("missing.mjs", tmp.path().join(".npm-extension.mjs")).unwrap();
    let npm12 = npm_runtime_with_version("12.2.3");
    let decision = evaluate_dir(
        tmp.path(),
        &["ci".to_owned()],
        Platform::new("darwin", "arm64", None::<String>),
        &empty_env(),
        None,
        Some(&npm12.1),
    );
    let detail = manifest_extension_detail(&decision).unwrap_or_else(|| panic!("{decision:?}"));
    assert!(detail.contains("`.npm-extension.mjs` is present at the project root"));
}

/// npm 10 and 11 read a root `npm-shrinkwrap.json` before `package-lock.json`; npm 12 ignores it
/// and reads `package-lock.json`. With npm's version unknown, a shrinkwrap falls back.
#[test]
fn root_shrinkwrap_is_read_only_before_npm_12() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), tmp.path());
    let lock_path = tmp.path().join("package-lock.json");
    fs::copy(&lock_path, tmp.path().join("npm-shrinkwrap.json")).unwrap();
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
    lock["lockfileVersion"] = serde_json::json!(4);
    fs::write(&lock_path, lock.to_string()).unwrap();

    let evaluate = |runtime: &NpmRuntime| {
        evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(runtime),
        )
    };
    for version in ["10.9.11", "11.21.3"] {
        let (_install, runtime) = npm_runtime_with_version(version);
        let decision = evaluate(&runtime);
        assert!(decision.is_eligible(), "npm {version}: {decision:?}");
    }
    for version in ["12.2.3", "13.0.0-pre.0"] {
        let (_install, runtime) = npm_runtime_with_version(version);
        let decision = evaluate(&runtime);
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::UnsupportedLockfileVersion { .. })
            ),
            "npm {version}: {decision:?}"
        );
    }
    let decision = evaluate(&no_npm_runtime());
    assert!(
        matches!(
            &decision,
            Eligibility::Ineligible(IneligibleReason::InvalidLockfile { detail })
                if detail.contains("`npm-shrinkwrap.json` is present")
        ),
        "unknown npm: {decision:?}"
    );

    // Stale extension state only in a v3 `package-lock.json` falls back on npm 12, which reads it,
    // and stays eligible on npm 11, which reads the clean shrinkwrap.
    lock["lockfileVersion"] = serde_json::json!(3);
    fs::write(&lock_path, lock.to_string()).unwrap();
    set_lock_entry_field(
        &lock_path,
        "",
        "npmExtensionHash",
        serde_json::json!("sha512-AAAA"),
    );
    let (_npm12, runtime) = npm_runtime_with_version("12.2.3");
    let decision = evaluate(&runtime);
    let detail = manifest_extension_detail(&decision).unwrap_or_else(|| panic!("{decision:?}"));
    assert!(detail.contains("`npmExtensionHash`"), "{detail}");
    let (_npm11, runtime) = npm_runtime_with_version("11.21.3");
    assert!(evaluate(&runtime).is_eligible());
}

/// Adds manifest extension state after the lockfile was generated and checks that the gate and
/// real `npm ci --dry-run` agree for the `npm` on `PATH`: npm 12 rejects each stale case and the
/// gate falls back, while npm 10 and 11 accept them and the gate matches their tree.
#[test]
fn real_npm_parity_manifest_extensions() {
    if !npm_available() {
        eprintln!("skipping real_npm_parity_manifest_extensions: `npm` not found");
        return;
    }
    let Some(version) = npm_version_on_path() else {
        panic!("`npm --version` failed");
    };
    let major: u32 = version.split('.').next().unwrap().parse().unwrap();
    let reads_extensions = major >= 12;
    let (_install, runtime) = npm_runtime_with_version(&version);
    let host = Platform::detect_best_effort();

    enum Rejection {
        /// Stale extension state: npm 12 rejects with this message.
        Stale(&'static str),
        /// The lockfile carries extension state that the project no longer has.
        StaleLockState(&'static str),
    }
    type Setup = fn(&std::path::Path);
    let cases: Vec<(&str, Setup, Rejection)> = vec![
        (
            "packageExtensions added after locking",
            |dir| {
                set_manifest_field(
                    &dir.join("package.json"),
                    "packageExtensions",
                    serde_json::json!({ "left-pad": { "dependencies": { "ms": "^2.1.3" } } }),
                );
            },
            Rejection::Stale("Missing: packageExtensions state from lock file"),
        ),
        (
            "empty packageExtensions added after locking",
            |dir| {
                set_manifest_field(
                    &dir.join("package.json"),
                    "packageExtensions",
                    serde_json::json!({}),
                );
            },
            Rejection::Stale("Missing: packageExtensions state from lock file"),
        ),
        (
            ".npm-extension.mjs added after locking",
            |dir| {
                fs::write(
                    dir.join(".npm-extension.mjs"),
                    "export function transformManifest (pkg) { return pkg }\n",
                )
                .unwrap();
            },
            Rejection::Stale("Missing: .npm-extension state from lock file"),
        ),
        (
            "extension-file added to project config after locking",
            |dir| {
                fs::create_dir(dir.join("tools")).unwrap();
                fs::write(
                    dir.join("tools/ext.cjs"),
                    "module.exports = { transformManifest: pkg => pkg }\n",
                )
                .unwrap();
                fs::write(dir.join(".npmrc"), "extension-file=tools/ext.cjs\n").unwrap();
            },
            Rejection::Stale("Missing: .npm-extension state from lock file"),
        ),
        (
            ".npm-extension removed after locking",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "",
                    "npmExtensionHash",
                    serde_json::json!("sha512-AAAA"),
                );
            },
            Rejection::StaleLockState(
                "Invalid: lock file records .npm-extension state but no .npm-extension file is \
                 present",
            ),
        ),
        (
            "packageExtensions removed after locking",
            |dir| {
                set_lock_entry_field(
                    &dir.join("package-lock.json"),
                    "",
                    "packageExtensionsHash",
                    serde_json::json!("sha512-AAAA"),
                );
            },
            Rejection::StaleLockState(
                "Invalid: lock file records packageExtensions state but package.json has none",
            ),
        ),
    ];

    for (case, setup, rejection) in cases {
        let tmp = typescript_copy();
        setup(tmp.path());
        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&runtime),
        );
        let out = run_real_npm_ci_dry_run(tmp.path(), &["--json"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lock_state = matches!(rejection, Rejection::StaleLockState(_));
        if reads_extensions {
            let (Rejection::Stale(message) | Rejection::StaleLockState(message)) = rejection;
            assert!(
                !out.status.success() && stderr.contains("EUSAGE") && stderr.contains(message),
                "npm {version}, {case}: expected npm ci to reject the lockfile: {stderr}"
            );
        } else {
            assert!(
                out.status.success(),
                "npm {version}, {case}: expected npm ci to ignore manifest extensions: {stderr}"
            );
        }
        if reads_extensions || lock_state {
            assert!(
                manifest_extension_detail(&decision).is_some(),
                "npm {version}, {case}: expected the gate to fall back, got {decision:?}"
            );
            continue;
        }
        let Eligibility::Eligible(plan) = decision else {
            panic!("npm {version}, {case}: expected the gate to stay eligible, got {decision:?}");
        };
        let Some(npm_pkgs) =
            parse_npm_dry_run_json_paths(&String::from_utf8_lossy(&out.stdout), tmp.path())
        else {
            skip_path_parity("real_npm_parity_manifest_extensions");
            continue;
        };
        let our_pkgs: BTreeMap<String, (String, String)> = plan
            .nodes
            .into_iter()
            .map(|n| (n.path, (n.name, n.version.unwrap_or_default())))
            .collect();
        assert_eq!(
            our_pkgs, npm_pkgs,
            "npm {version}, {case}: plan differs from npm"
        );
    }

    // A workspace's own `.npm-extension` file makes npm 12 warn; npm 10 and 11 ignore it.
    let mono = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("workspace-monorepo"), mono.path());
    fs::write(
        mono.path().join("packages/pkg-a/.npm-extension.mjs"),
        "export function transformManifest (pkg) { return pkg }\n",
    )
    .unwrap();
    let out = run_real_npm_ci_dry_run(mono.path(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "npm {version}: {stderr}");
    let warned = stderr.contains("\".npm-extension\" in workspace pkg-a is ignored");
    assert_eq!(warned, reads_extensions, "npm {version}: {stderr}");
    let decision = evaluate_dir(
        mono.path(),
        &["ci".to_owned()],
        Platform::new("darwin", "arm64", None::<String>),
        &empty_env(),
        None,
        Some(&runtime),
    );
    assert_eq!(
        manifest_extension_detail(&decision).is_some(),
        reads_extensions,
        "npm {version}, workspace .npm-extension: {decision:?}"
    );

    // Extension state that npm 12 itself locked is up to date, so npm accepts it; the gate still
    // falls back because it does not verify extensions.
    if !reads_extensions {
        eprintln!(
            "npm {version} cannot lock manifest extension state; skipping the up-to-date case"
        );
        return;
    }
    let tmp = typescript_copy();
    set_manifest_field(
        &tmp.path().join("package.json"),
        "packageExtensions",
        serde_json::json!({ "left-pad": { "dependencies": { "ms": "^2.1.3" } } }),
    );
    fs::write(
        tmp.path().join(".npm-extension.mjs"),
        "export function transformManifest (pkg) { return pkg }\n",
    )
    .unwrap();
    let relock = run_real_npm(
        tmp.path(),
        &[
            "install",
            "--package-lock-only",
            "--offline",
            "--no-audit",
            "--no-fund",
        ],
    );
    assert!(
        relock.status.success(),
        "npm {version}: relock failed: {}",
        String::from_utf8_lossy(&relock.stderr)
    );
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join("package-lock.json")).unwrap())
            .unwrap();
    assert!(
        lock["packages"][""]["packageExtensionsHash"].is_string(),
        "{lock:#}"
    );
    assert!(lock["packages"][""]["npmExtensionHash"].is_string());
    let out = run_real_npm_ci_dry_run(tmp.path(), &[]);
    assert!(
        out.status.success(),
        "npm {version}: expected npm ci to accept up-to-date extension state: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let decision = evaluate_dir(
        tmp.path(),
        &["ci".to_owned()],
        host,
        &empty_env(),
        None,
        Some(&runtime),
    );
    let detail = manifest_extension_detail(&decision).unwrap_or_else(|| panic!("{decision:?}"));
    assert!(detail.contains("`packageExtensionsHash`"), "{detail}");
}

#[test]
fn real_npm_parity_allow_remote_with_replace_registry_host_never() {
    let host = Platform::detect_best_effort();
    let enforces_allow_remote = if npm_available() {
        npm_version_on_path().is_some_and(|version| {
            let mut parts = version.split('.');
            let major = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let minor = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let ok = major > 11 || (major == 11 && minor >= 19);
            if !ok {
                eprintln!(
                    "npm {version} predates allow-remote enforcement; skipping real npm check"
                );
            }
            ok
        })
    } else {
        false
    };

    let cases = [
        (
            "custom registry with canonical public pin",
            "https://mirror.example.com/",
            "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz",
        ),
        (
            "registry equal to tarball URL with trailing slash",
            "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz/",
            "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz",
        ),
        (
            "dot-segment traversal escaping non-root registry path",
            "https://registry.npmjs.org/npm/",
            "https://registry.npmjs.org/npm/../foo/-/foo-1.0.0.tgz",
        ),
    ];

    for (label, registry, resolved) in cases {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join("package.json"),
            r#"{ "name": "allow-remote-parity", "version": "1.0.0", "dependencies": { "foo": "1.0.0" } }"#,
        )
        .unwrap();
        fs::write(
            tmp.path().join("package-lock.json"),
            format!(
                r#"{{
                    "name": "allow-remote-parity",
                    "version": "1.0.0",
                    "lockfileVersion": 3,
                    "requires": true,
                    "packages": {{
                        "": {{ "name": "allow-remote-parity", "version": "1.0.0", "dependencies": {{ "foo": "1.0.0" }} }},
                        "node_modules/foo": {{
                            "version": "1.0.0",
                            "resolved": "{resolved}",
                            "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
                        }}
                    }}
                }}"#
            ),
        )
        .unwrap();
        fs::write(
            tmp.path().join(".npmrc"),
            format!("registry = {registry}\nreplace-registry-host = never\nallow-remote = none\n"),
        )
        .unwrap();

        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            host.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
        );
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                    ref key,
                    ref value,
                    ..
                }) if key == "allow-remote" && value == "none"
            ),
            "{label}: expected Fast-Path to defer to npm under allow-remote=none, got: {decision:?}"
        );

        if enforces_allow_remote {
            let out = run_real_npm(
                tmp.path(),
                &[
                    "ci",
                    "--offline",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                ],
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success() && stderr.contains("EALLOWREMOTE"),
                "{label}: expected real npm ci to fail with EALLOWREMOTE, got: {stderr}"
            );
        }
    }
}

const GIT_RESOLVED: &str =
    "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";
const GIT_SPEC: &str =
    "git+https://github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";

/// Writes a project whose root depends on `my-git-pkg` through `spec` (a lockfile entry resolved
/// to `resolved`), or, with `transitive`, on a registry package `via` that does.
#[cfg(test)]
fn write_git_project(dir: &std::path::Path, spec: &str, resolved: &str, transitive: bool) {
    let root_deps = if transitive {
        serde_json::json!({ "via": "^1.0.0" })
    } else {
        serde_json::json!({ "my-git-pkg": spec })
    };
    let mut packages = serde_json::json!({
        "": { "name": "app", "version": "1.0.0", "dependencies": root_deps },
        "node_modules/my-git-pkg": { "version": "1.0.0", "resolved": resolved, "license": "MIT" },
    });
    if transitive {
        packages["node_modules/via"] = serde_json::json!({
            "version": "1.0.0",
            "resolved": "https://registry.npmjs.org/via/-/via-1.0.0.tgz",
            "integrity": format!("sha512-{}==", "A".repeat(86)),
            "dependencies": { "my-git-pkg": spec },
        });
    }
    fs::write(
        dir.join("package.json"),
        serde_json::json!({ "name": "app", "version": "1.0.0", "dependencies": root_deps })
            .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("package-lock.json"),
        serde_json::json!({
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        })
        .to_string(),
    )
    .unwrap();
}

/// With the prefetch on, an entry without a SHA-512 is fetched first only in a plan without Git
/// dependencies: the hook plans again after fetching, and a Git session keeps one plan. A Git
/// dependency that only that entry reaches counts too, though a linked layout leaves it out of
/// the first plan, so the install falls back before the hook fetches anything.
#[test]
fn an_entry_without_a_sha512_behind_a_git_dependency_is_not_fetched_first() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_git_project(dir, GIT_SPEC, GIT_RESOLVED, true);
    let lock_path = dir.join("package-lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
    let sha1 = format!("sha1-{}=", "A".repeat(27));
    lock["packages"]["node_modules/via"]["integrity"] = sha1.clone().into();
    fs::write(&lock_path, lock.to_string()).unwrap();
    let (_npm, runtime) = modern_linked_npm_runtime("11.21.3");
    let store = tmp.path().join("store");
    let cacache = tmp.path().join("_cacache");
    for npmrc in ["", "install-strategy=linked\n"] {
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        for fetch_misses in [false, true] {
            let dirs = IntegrityDirs {
                store_dir: Some(store.clone()),
                cacache_dir: Some(cacache.clone()),
                fetch_misses,
                resolved_lockfile: None,
                resolved_key_orders: None,
            };
            let decision = evaluate_dir_with_integrity_dirs(
                dir,
                None,
                &["ci".to_owned()],
                Platform::new("darwin", "arm64", None::<String>),
                &BTreeMap::new(),
                None,
                Some(&runtime),
                &dirs,
            )
            .decision;
            assert!(
                matches!(
                    &decision,
                    Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity { path, integrity, .. })
                        if path == "node_modules/via" && *integrity == sha1
                ),
                "{npmrc:?} fetch_misses={fetch_misses}: {decision:?}"
            );
        }
    }
}

#[cfg(test)]
fn evaluate_git_project(
    dir: &std::path::Path,
    npm_version: &str,
    env: &[(&str, &str)],
) -> Eligibility {
    let (_install, runtime) = npm_runtime_with_version(npm_version);
    let env: BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    evaluate_dir(
        dir,
        &["ci".to_owned()],
        Platform::new("darwin", "arm64", None::<String>),
        &env,
        None,
        Some(&runtime),
    )
}

#[cfg(test)]
fn git_node(decision: &Eligibility) -> (String, bool) {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected a plan, got {decision:?}");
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
        .unwrap_or_else(|| panic!("no Git node in {plan:?}"))
}

#[cfg(test)]
fn ineligible_detail(decision: &Eligibility) -> String {
    match decision {
        Eligibility::Ineligible(reason) => reason.to_string(),
        Eligibility::Eligible(plan) => panic!("expected a fallback, got {plan:?}"),
    }
}

#[test]
fn git_entries_are_planned_as_npm_would_fetch_them() {
    let project = TempDir::new().unwrap();
    write_git_project(project.path(), GIT_SPEC, GIT_RESOLVED, false);

    // npm 10 has no `allow-git`; npm 11 defaults it to `all`.
    for version in ["10.9.9", "11.6.2"] {
        let decision = evaluate_git_project(project.path(), version, &[]);
        assert_eq!(
            git_node(&decision),
            (GIT_RESOLVED.to_owned(), true),
            "npm {version}"
        );
    }
    // npm 12 defaults `allow-git` to `none`: npm refuses the fetch, so only npm can report it.
    let npm12 = evaluate_git_project(project.path(), "12.2.3", &[]);
    assert!(
        matches!(
            &npm12,
            Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { key, value, .. })
                if key == "allow-git" && value == "none"
        ),
        "{npm12:?}"
    );
    for mode in ["all", "root"] {
        let decision =
            evaluate_git_project(project.path(), "12.2.3", &[("npm_config_allow_git", mode)]);
        assert_eq!(
            git_node(&decision),
            (GIT_RESOLVED.to_owned(), true),
            "{mode}"
        );
    }

    // `allow-git=root` refuses a Git dependency of a dependency.
    let transitive = TempDir::new().unwrap();
    write_git_project(transitive.path(), GIT_SPEC, GIT_RESOLVED, true);
    assert_eq!(
        git_node(&evaluate_git_project(transitive.path(), "11.6.2", &[])),
        (GIT_RESOLVED.to_owned(), false)
    );
    let root_only = evaluate_git_project(
        transitive.path(),
        "12.2.3",
        &[("npm_config_allow_git", "root")],
    );
    assert!(
        ineligible_detail(&root_only).contains("allow-git"),
        "{root_only:?}"
    );

    // Hosted shortcuts, URL spellings and specs without a commit name the same entry, as
    // `dep-valid.js` compares `hosted.ssh()`.
    for spec in [
        "github:example/my-git-pkg",
        "example/my-git-pkg#main",
        "git+ssh://git@github.com/example/my-git-pkg.git",
        "git+ssh://git@github.com:example/my-git-pkg.git",
        "git+ssh://git@github.com/example/my-git-pkg",
        "git+https://github.com/example/my-git-pkg",
        "git://github.com/example/my-git-pkg.git",
        "github:example/my-git-pkg#0123456789abcdef0123456789abcdef01234567",
    ] {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), spec, GIT_RESOLVED, false);
        assert_eq!(
            git_node(&evaluate_git_project(dir.path(), "11.6.2", &[])).0,
            GIT_RESOLVED,
            "{spec}"
        );
    }
}

#[test]
fn git_entries_npm_might_handle_differently_fall_back() {
    let sha256 = "0123456789abcdef".repeat(4);
    let sha256_resolved = format!("git+ssh://git@github.com/example/my-git-pkg.git#{sha256}");
    // (what, spec, resolved, npm version, environment, expected detail)
    type Case<'a> = (
        &'a str,
        String,
        String,
        &'a str,
        Vec<(&'a str, &'a str)>,
        &'a str,
    );
    let cases: Vec<Case<'_>> = vec![
        // npm 10's pacote reads only a 40-digit commit as pinned.
        (
            "SHA-256 commit on npm 10",
            "github:example/my-git-pkg".to_owned(),
            sha256_resolved.clone(),
            "10.9.9",
            vec![],
            "SHA-256",
        ),
        (
            "a spec naming another commit",
            GIT_SPEC.replace("0123", "fedc"),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "names another commit",
        ),
        (
            "an upper-case commit, which `hosted.ssh()` compares as written",
            "git+https://github.com/example/my-git-pkg.git#0123456789ABCDEF0123456789ABCDEF01234567"
                .to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "names another commit",
        ),
        (
            "a spec naming another hosted repository",
            "github:example/other-pkg".to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "may name another repository",
        ),
        (
            "a spec naming another local repository (stale `resolved`)",
            "git+file:///tmp/repo-b".to_owned(),
            "git+file:///tmp/repo-a#0123456789abcdef0123456789abcdef01234567".to_owned(),
            "11.6.2",
            vec![],
            "may name another repository",
        ),
        (
            "a spec on a host whose form isn't read exactly",
            "git+ssh://git@github.com:22/example/my-git-pkg.git".to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "may name another repository",
        ),
        (
            "a semver range",
            "github:example/my-git-pkg#semver:^1.0.0".to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "semver range",
        ),
        (
            "a path spec",
            "./my-git-pkg".to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![],
            "not a Git spec",
        ),
        (
            "an unpinned resolved URL",
            GIT_SPEC.to_owned(),
            "git+ssh://git@github.com/example/my-git-pkg.git#main".to_owned(),
            "11.6.2",
            vec![],
            "Git dependency",
        ),
        (
            "`replace-registry-host=always`",
            GIT_SPEC.to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![("npm_config_replace_registry_host", "always")],
            "replace-registry-host",
        ),
        (
            "`allow-git=none` on npm 11",
            GIT_SPEC.to_owned(),
            GIT_RESOLVED.to_owned(),
            "11.6.2",
            vec![("npm_config_allow_git", "none")],
            "allow-git",
        ),
    ];
    for (what, spec, resolved, version, env, needle) in cases {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), &spec, &resolved, false);
        let detail = ineligible_detail(&evaluate_git_project(dir.path(), version, &env));
        assert!(detail.contains(needle), "{what}: {detail}");
    }

    // npm 11 reads a SHA-256 commit as pinned.
    let dir = TempDir::new().unwrap();
    write_git_project(
        dir.path(),
        &format!("github:example/my-git-pkg#{sha256}"),
        &sha256_resolved,
        false,
    );
    assert_eq!(
        git_node(&evaluate_git_project(dir.path(), "11.6.2", &[])).0,
        sha256_resolved
    );
}

/// npm records an `integrity` for a hosted Git dependency (the tarball it packed) and keeps it,
/// though pacote never checks it. The plan keeps it too.
#[test]
fn git_entries_keep_the_lockfile_integrity() {
    let dir = TempDir::new().unwrap();
    write_git_project(dir.path(), GIT_SPEC, GIT_RESOLVED, false);
    let integrity = format!("sha512-{}==", "A".repeat(86));
    set_lock_entry_field(
        &dir.path().join("package-lock.json"),
        "node_modules/my-git-pkg",
        "integrity",
        serde_json::json!(integrity),
    );
    let Eligibility::Eligible(plan) = evaluate_git_project(dir.path(), "11.6.2", &[]) else {
        panic!("expected a plan");
    };
    let kinds: Vec<_> = plan.nodes.iter().map(|n| n.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![PlannedNodeKind::Git {
            resolved: GIT_RESOLVED.to_owned(),
            integrity: Some(integrity),
            root_dependency: true,
        }]
    );
}

#[test]
fn legacy_peer_deps_accepted_from_cli_rc_env_and_pre_command_flags() {
    let (raw_lock, manifests) = load_fixture_lock_and_manifests("workspace-monorepo");
    let lock = Lockfile::parse(&raw_lock).unwrap();
    let platform = Platform::new("darwin", "arm64", None::<&str>);

    // 1. CLI flags (`--legacy-peer-deps`, `--legacy-peer-deps=true`, `--no-legacy-peer-deps`).
    let cfg = NpmConfig::from_sources(None, None, None, &empty_env(), platform.clone());
    for argv in [
        &["--legacy-peer-deps"][..],
        &["--legacy-peer-deps=true"][..],
        &["--legacy-peer-deps=false"][..],
        &["--no-legacy-peer-deps"][..],
    ] {
        let res = Eligibility::evaluate("ci", argv, &cfg, &lock, &manifests);
        assert!(
            res.is_eligible(),
            "expected {argv:?} to be eligible on workspace-monorepo, got {res:?}"
        );
    }

    // Invalid CLI flag values (including explicitly empty `--legacy-peer-deps=`) must be rejected.
    for bad_flag in ["--legacy-peer-deps=maybe", "--legacy-peer-deps="] {
        let bad = Eligibility::evaluate("ci", &[bad_flag], &cfg, &lock, &manifests);
        assert!(
            matches!(
                bad,
                Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
            ),
            "expected InvalidFlagValue for `{bad_flag}`, got {bad:?}"
        );
    }

    // 2. `.npmrc`, `npm_config_legacy_peer_deps`, and conflicting env aliases.
    let rc_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("legacy-peer-deps = true"),
        &empty_env(),
        platform.clone(),
    );
    assert!(Eligibility::evaluate("ci", &[], &rc_cfg, &lock, &manifests).is_eligible());
    assert!(Eligibility::evaluate("install", &[], &rc_cfg, &lock, &manifests).is_eligible());

    let mut env = empty_env();
    env.insert("npm_config_legacy_peer_deps".to_owned(), "true".to_owned());
    let env_cfg = NpmConfig::from_sources(None, None, None, &env, platform.clone());
    assert!(Eligibility::evaluate("ci", &[], &env_cfg, &lock, &manifests).is_eligible());

    // Agreeing uppercase + lowercase aliases stay eligible.
    let mut agreeing_env = env.clone();
    agreeing_env.insert("NPM_CONFIG_LEGACY_PEER_DEPS".to_owned(), "true".to_owned());
    let agreeing_cfg = NpmConfig::from_sources(None, None, None, &agreeing_env, platform.clone());
    assert!(Eligibility::evaluate("ci", &[], &agreeing_cfg, &lock, &manifests).is_eligible());

    // Conflicting uppercase + lowercase aliases must fall back to npm, including when one alias
    // interpolates to an empty string (`${PEER_MODE}` with `PEER_MODE=`).
    for (upper_val, extra_var) in [("false", None), ("${PEER_MODE}", Some(("PEER_MODE", "")))] {
        let mut conflicting_env = env.clone();
        conflicting_env.insert(
            "NPM_CONFIG_LEGACY_PEER_DEPS".to_owned(),
            upper_val.to_owned(),
        );
        if let Some((k, v)) = extra_var {
            conflicting_env.insert(k.to_owned(), v.to_owned());
        }
        let conflicting_cfg =
            NpmConfig::from_sources(None, None, None, &conflicting_env, platform.clone());
        let conflict = Eligibility::evaluate("ci", &[], &conflicting_cfg, &lock, &manifests);
        assert!(
            matches!(
                conflict,
                Eligibility::Ineligible(IneligibleReason::InvalidConfig { ref key, .. })
                    if key == "legacy-peer-deps"
            ),
            "expected InvalidConfig on conflicting env aliases ({upper_val}), got {conflict:?}"
        );
    }

    // 3. Pre-command flag (`npm --legacy-peer-deps ci`), while `--legacy-peer-deps= ci` falls back.
    let fake_install = TempDir::new().unwrap();
    let fake_rt = NpmRuntime {
        node_exec_path: fake_install.path().join("bin/node"),
        npm_dir: fake_install.path().join("lib/node_modules/npm"),
        node_version: Some("v22.0.0".to_owned()),
    };
    let pre_argv = [
        "--legacy-peer-deps".to_owned(),
        "ci".to_owned(),
        "--no-audit".to_owned(),
    ];
    let pre = evaluate_dir(
        &fixtures_dir().join("workspace-monorepo"),
        &pre_argv,
        platform.clone(),
        &empty_env(),
        Some(fake_install.path()),
        Some(&fake_rt),
    );
    assert!(
        pre.is_eligible(),
        "expected pre-command `--legacy-peer-deps ci` to be eligible, got {pre:?}"
    );
    let empty_pre_argv = [
        "--legacy-peer-deps=".to_owned(),
        "ci".to_owned(),
        "--no-audit".to_owned(),
    ];
    let empty_pre = evaluate_dir(
        &fixtures_dir().join("workspace-monorepo"),
        &empty_pre_argv,
        platform,
        &empty_env(),
        Some(fake_install.path()),
        Some(&fake_rt),
    );
    assert!(
        matches!(
            empty_pre,
            Eligibility::Ineligible(IneligibleReason::InvalidFlagValue { .. })
        ),
        "expected pre-command `--legacy-peer-deps= ci` to be ineligible, got {empty_pre:?}"
    );
}

#[test]
fn legacy_peer_deps_validates_flags_pruning_overrides_and_optional_set() {
    let platform = Platform::new("darwin", "arm64", None::<&str>);
    let rc_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("legacy-peer-deps = true"),
        &empty_env(),
        platform.clone(),
    );
    let default_cfg = NpmConfig::from_sources(None, None, None, &empty_env(), platform);
    let int_a = format!("sha512-{}A==", "A".repeat(85));
    let int_b = format!("sha512-{}A==", "B".repeat(85));
    let int_c = format!("sha512-{}A==", "C".repeat(85));

    let eval_json = |cfg: &NpmConfig, pkg: serde_json::Value, lock: serde_json::Value| {
        let pkg_s = pkg.to_string();
        let lock_s = lock.to_string();
        let root = npm_reflink_core::lockfile::Manifest::parse(&pkg_s).unwrap();
        let parsed_lock = Lockfile::parse(&lock_s).unwrap();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root,
            workspaces: BTreeMap::new(),
        };
        Eligibility::evaluate("ci", &[], cfg, &parsed_lock, &manifests)
    };

    // 1. Conflicting / missing transitive `peerDependencies` stays eligible when all locked
    //    packages are reached via non-peer edges with matching flags.
    let res = eval_json(
        &rc_cfg,
        serde_json::json!({
            "name": "c1",
            "version": "1.0.0",
            "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" }
        }),
        serde_json::json!({
            "name": "c1", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {
                    "name": "c1", "version": "1.0.0",
                    "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" }
                },
                "node_modules/peer-host": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer-host/-/peer-host-1.0.0.tgz",
                    "integrity": int_a,
                    "peerDependencies": { "peer-lib": "^2.0.0", "uninstalled-peer": "^1.0.0" }
                },
                "node_modules/peer-lib": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer-lib/-/peer-lib-1.0.0.tgz",
                    "integrity": int_b
                }
            }
        }),
    );
    assert!(res.is_eligible(), "expected eligible, got {res:?}");

    // 2. Root `peerDependencies` matching lockfile with no peer-only package stays eligible.
    let res = eval_json(
        &rc_cfg,
        serde_json::json!({
            "name": "c2", "version": "1.0.0",
            "dependencies": { "peer-host": "1.0.0" },
            "peerDependencies": { "peer-lib": "^1.0.0" }
        }),
        serde_json::json!({
            "name": "c2", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {
                    "name": "c2", "version": "1.0.0",
                    "dependencies": { "peer-host": "1.0.0" },
                    "peerDependencies": { "peer-lib": "^1.0.0" }
                },
                "node_modules/peer-host": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer-host/-/peer-host-1.0.0.tgz",
                    "integrity": int_a
                }
            }
        }),
    );
    assert!(res.is_eligible(), "expected eligible, got {res:?}");

    // 3. Lockfile with a peer-only entry (`peer: true`) must fall back because Arborist prunes it.
    let res = eval_json(
        &rc_cfg,
        serde_json::json!({
            "name": "c3", "version": "1.0.0",
            "dependencies": { "peer-host": "1.0.0" }
        }),
        serde_json::json!({
            "name": "c3", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {
                    "name": "c3", "version": "1.0.0",
                    "dependencies": { "peer-host": "1.0.0" }
                },
                "node_modules/peer-host": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer-host/-/peer-host-1.0.0.tgz",
                    "integrity": int_a,
                    "peerDependencies": { "peer-lib": "^1.0.0" }
                },
                "node_modules/peer-lib": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/peer-lib/-/peer-lib-1.0.0.tgz",
                    "integrity": int_b,
                    "peer": true
                }
            }
        }),
    );
    assert!(
        matches!(
            res,
            Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                ref key,
                ref detail,
                ..
            }) if key == "legacy-peer-deps" && detail.contains("prunes")
        ),
        "expected prune fallback, got {res:?}"
    );

    // 4. Lockfile whose `dev` flag depended on a prod package's `peerDependencies` edge must fall
    //    back because `calcDepFlags` without peer edges flips `shared` to `dev: true`.
    let res = eval_json(
        &rc_cfg,
        serde_json::json!({
            "name": "c4", "version": "1.0.0",
            "dependencies": { "prod-a": "1.0.0" },
            "devDependencies": { "dev-b": "1.0.0" }
        }),
        serde_json::json!({
            "name": "c4", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {
                    "name": "c4", "version": "1.0.0",
                    "dependencies": { "prod-a": "1.0.0" },
                    "devDependencies": { "dev-b": "1.0.0" }
                },
                "node_modules/prod-a": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/prod-a/-/prod-a-1.0.0.tgz",
                    "integrity": int_a,
                    "peerDependencies": { "shared": "^1.0.0" }
                },
                "node_modules/dev-b": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/dev-b/-/dev-b-1.0.0.tgz",
                    "integrity": int_b,
                    "dev": true,
                    "dependencies": { "shared": "^1.0.0" }
                },
                "node_modules/shared": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/shared/-/shared-1.0.0.tgz",
                    "integrity": int_c
                }
            }
        }),
    );
    assert!(
        matches!(
            res,
            Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                ref key,
                ref detail,
                ..
            }) if key == "legacy-peer-deps" && detail.contains("dependency flags")
        ),
        "expected dep-flag fallback, got {res:?}"
    );

    // 5. Overlap of `dev` and `optional` (`devOptional: true`) matches `calcDepFlags`.
    let res = eval_json(
        &rc_cfg,
        serde_json::json!({
            "name": "c5", "version": "1.0.0",
            "devDependencies": { "dev-b": "1.0.0" },
            "optionalDependencies": { "opt-c": "1.0.0" }
        }),
        serde_json::json!({
            "name": "c5", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": {
                    "name": "c5", "version": "1.0.0",
                    "devDependencies": { "dev-b": "1.0.0" },
                    "optionalDependencies": { "opt-c": "1.0.0" }
                },
                "node_modules/dev-b": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/dev-b/-/dev-b-1.0.0.tgz",
                    "integrity": int_a,
                    "dev": true,
                    "dependencies": { "shared": "^1.0.0" }
                },
                "node_modules/opt-c": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/opt-c/-/opt-c-1.0.0.tgz",
                    "integrity": int_b,
                    "optional": true,
                    "dependencies": { "shared": "^1.0.0" }
                },
                "node_modules/shared": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/shared/-/shared-1.0.0.tgz",
                    "integrity": int_c,
                    "devOptional": true
                }
            }
        }),
    );
    assert!(
        res.is_eligible(),
        "expected devOptional match to be eligible, got {res:?}"
    );

    // 6. Root `overrides` targeting a `peerDependencies` edge is ignored under
    //    `legacy-peer-deps=true` (matching Arborist, which omits peer edges), while failing
    //    without `legacy-peer-deps`.
    let override_pkg = serde_json::json!({
        "name": "c6", "version": "1.0.0",
        "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" },
        "overrides": { "peer-host": { "peer-lib": "2.0.0" } }
    });
    let override_lock = serde_json::json!({
        "name": "c6", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": {
                "name": "c6", "version": "1.0.0",
                "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" }
            },
            "node_modules/peer-host": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/peer-host/-/peer-host-1.0.0.tgz",
                "integrity": int_a,
                "peerDependencies": { "peer-lib": "^1.0.0" }
            },
            "node_modules/peer-lib": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/peer-lib/-/peer-lib-1.0.0.tgz",
                "integrity": int_b
            }
        }
    });
    assert!(
        eval_json(&rc_cfg, override_pkg.clone(), override_lock.clone()).is_eligible(),
        "override on ignored peer edge should stay eligible under legacy-peer-deps"
    );
    assert!(
        !eval_json(&default_cfg, override_pkg, override_lock).is_eligible(),
        "override on active peer edge should fail without legacy-peer-deps"
    );
}

/// `Plan::prefetch` holds exactly the registry nodes whose fetch the hook can repeat as Arborist's
/// `#extractOrLink` makes it: a SHA-512 `integrity` and a `resolved` that `#registryResolved`
/// leaves as it is. npm 11 and 12 pass `allowRemote: 'all'` for a registry tarball with an
/// incoming registry edge; npm 10 has no such option.
#[test]
fn plan_prefetch_lists_nodes_the_hook_can_fetch_as_npm() {
    use npm_reflink_core::eligibility::PrefetchSpec;

    const SHA: &str = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(
            r#"{ "name": "app", "version": "1.0.0",
                 "dependencies": { "foo": "1.0.0", "alias": "npm:bar@1.0.0" } }"#,
        )
        .unwrap(),
        workspaces: BTreeMap::new(),
    };
    let lock_json = |foo_resolved: &str, bar_resolved: &str| {
        serde_json::json!({
                "name": "app",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "packages": {
                    "": { "name": "app", "version": "1.0.0",
                          "dependencies": { "foo": "1.0.0", "alias": "npm:bar@1.0.0" } },
                    "node_modules/foo": {
                        "version": "1.0.0",
                        "resolved": foo_resolved,
                        "integrity": SHA
                    },
                    "node_modules/alias": {
                        "name": "bar",
                        "version": "1.0.0",
                        "resolved": bar_resolved,
                        "integrity": SHA
                    }
                }
        })
        .to_string()
    };
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let plan_for = |lock: &Lockfile<'_>, project_rc: Option<&str>, major: u32| {
        let config =
            NpmConfig::from_sources(None, None, project_rc, &BTreeMap::new(), platform.clone())
                .with_npm_major(Some(major));
        match Eligibility::evaluate("ci", &[], &config, lock, &manifests) {
            Eligibility::Eligible(plan) => plan.prefetch,
            Eligibility::Ineligible(reason) => panic!("npm {major}: {reason}"),
        }
    };
    let spec = |allow_remote_all| PrefetchSpec {
        allow_remote_all,
        is_root: false,
    };
    let public_raw = lock_json(
        "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz",
        "https://registry.npmjs.org/bar/-/bar-1.0.0.tgz",
    );
    let public = Lockfile::parse(&public_raw).unwrap();

    // npm 10: both nodes, no `allowRemote`.
    let prefetch = plan_for(&public, None, 10);
    assert_eq!(prefetch.get("node_modules/foo"), Some(&spec(false)));
    assert_eq!(prefetch.get("node_modules/alias"), Some(&spec(false)));

    // npm 11 and 12: both with `allowRemote: 'all'`.
    for major in [11, 12] {
        let prefetch = plan_for(&public, None, major);
        assert_eq!(
            prefetch.get("node_modules/foo"),
            Some(&spec(true)),
            "{major}"
        );
        assert_eq!(
            prefetch.get("node_modules/alias"),
            Some(&spec(true)),
            "{major}"
        );
    }

    // Arborist picks the alias's registry by its folder name. Both names here are unscoped, so
    // they map to the same registry and the alias is prefetched; with `@corp:registry`, a folder
    // `@corp/alias` for the package `bar` maps elsewhere and is left to npm.
    let prefetch = plan_for(&public, Some("allow-remote=root"), 11);
    assert_eq!(prefetch.get("node_modules/alias"), Some(&spec(true)));
    let scoped_alias_raw = public_raw
        .replace("\"alias\"", "\"@corp/alias\"")
        .replace("node_modules/alias", "node_modules/@corp/alias");
    let scoped_alias = Lockfile::parse(&scoped_alias_raw).unwrap();
    let scoped_manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(
            r#"{ "name": "app", "version": "1.0.0",
                 "dependencies": { "foo": "1.0.0", "@corp/alias": "npm:bar@1.0.0" } }"#,
        )
        .unwrap(),
        workspaces: BTreeMap::new(),
    };
    let config = NpmConfig::from_sources(
        None,
        None,
        Some("@corp:registry=https://npm.corp.example/\nallow-remote=all"),
        &BTreeMap::new(),
        platform.clone(),
    )
    .with_npm_major(Some(12));
    match Eligibility::evaluate("ci", &[], &config, &scoped_alias, &scoped_manifests) {
        Eligibility::Eligible(plan) => {
            assert_eq!(plan.prefetch.get("node_modules/foo"), Some(&spec(true)));
            assert_eq!(plan.prefetch.get("node_modules/@corp/alias"), None);
        }
        Eligibility::Ineligible(reason) => panic!("{reason}"),
    }

    // A mirror that `replace-registry-host` rewrites to: Arborist fetches another URL than
    // `resolved`, so neither node is prefetched.
    let mirror_rc = "registry=https://mirror.example/npm/\nreplace-registry-host=always";
    for major in [10, 11, 12] {
        assert!(
            plan_for(&public, Some(mirror_rc), major).is_empty(),
            "{major}"
        );
    }

    // `resolved` already on the configured mirror: no rewrite, so both are prefetched.
    let on_mirror_raw = lock_json(
        "https://mirror.example/npm/foo/-/foo-1.0.0.tgz",
        "https://mirror.example/npm/bar/-/bar-1.0.0.tgz",
    );
    let on_mirror = Lockfile::parse(&on_mirror_raw).unwrap();
    let prefetch = plan_for(&on_mirror, Some("registry=https://mirror.example/npm/"), 11);
    assert_eq!(prefetch.len(), 2);
}

#[test]
fn bundled_dependencies_are_eligible_and_never_emit_false_missing_integrity() {
    use npm_reflink_core::lockfile::Manifest;

    let platform = Platform::new("darwin", "arm64", None::<String>);
    let sha = npm_reflink_core::store::Integrity::from_sha512_bytes([0x55; 64]).to_sri();
    let sha2 = npm_reflink_core::store::Integrity::from_sha512_bytes([0x66; 64]).to_sri();
    let sha3 = npm_reflink_core::store::Integrity::from_sha512_bytes([0x77; 64]).to_sri();

    // Registry bundler with:
    // - bundled child WITHOUT `integrity` or `resolved`
    // - scoped bundled child WITH `integrity` and `resolved`
    // - deeply nested transitive bundled grandchild
    // - non-bundled nested dependency alongside bundled children
    // - Git bundler with a bundled child
    let lock_json = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": {
                "name": "app",
                "version": "1.0.0",
                "dependencies": {
                    "bundler-reg": "1.0.0",
                    "bundler-git": "git+https://example.test/org/bundler-git.git#0123456789abcdef0123456789abcdef01234567",
                    "normal-dep": "2.0.0"
                }
            },
            "node_modules/bundler-reg": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/bundler-reg/-/bundler-reg-1.0.0.tgz",
                "integrity": sha,
                "bundleDependencies": ["inner-a", "@demo/inner-b"],
                "dependencies": {
                    "inner-a": "1.0.0",
                    "@demo/inner-b": "1.0.0",
                    "normal-dep": "1.0.0"
                }
            },
            "node_modules/bundler-reg/node_modules/inner-a": {
                "version": "1.0.0",
                "inBundle": true,
                "hasInstallScript": true,
                "bin": { "inner-a": "cli.js" },
                "dependencies": { "deep-leaf": "1.0.0" }
            },
            "node_modules/bundler-reg/node_modules/inner-a/node_modules/deep-leaf": {
                "version": "1.0.0",
                "inBundle": true
            },
            "node_modules/bundler-reg/node_modules/@demo/inner-b": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/@demo/inner-b/-/inner-b-1.0.0.tgz",
                "integrity": sha3,
                "inBundle": true
            },
            "node_modules/bundler-reg/node_modules/normal-dep": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/normal-dep/-/normal-dep-1.0.0.tgz",
                "integrity": sha2
            },
            "node_modules/bundler-git": {
                "version": "1.0.0",
                "resolved": "git+https://example.test/org/bundler-git.git#0123456789abcdef0123456789abcdef01234567",
                "bundleDependencies": ["git-inner"],
                "dependencies": { "git-inner": "1.0.0" }
            },
            "node_modules/bundler-git/node_modules/git-inner": {
                "version": "1.0.0",
                "inBundle": true
            },
            "node_modules/normal-dep": {
                "version": "2.0.0",
                "resolved": "https://registry.npmjs.org/normal-dep/-/normal-dep-2.0.0.tgz",
                "integrity": sha3
            }
        }
    })
    .to_string();
    let lockfile = Lockfile::parse(&lock_json).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: Manifest::parse(
            r#"{
                "name": "app",
                "version": "1.0.0",
                "dependencies": {
                    "bundler-reg": "1.0.0",
                    "bundler-git": "git+https://example.test/org/bundler-git.git#0123456789abcdef0123456789abcdef01234567",
                    "normal-dep": "2.0.0"
                },
                "overrides": {
                    "inner-a": "9.9.9"
                }
            }"#,
        )
        .unwrap(),
        workspaces: BTreeMap::new(),
    };
    let config = NpmConfig::new(platform.clone()).with_npm_major(Some(11));

    let plan = match Eligibility::evaluate("ci", &[], &config, &lockfile, &manifests) {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => panic!("expected eligible, got: {reason}"),
    };
    assert!(plan.rebuild_bundle);

    let by_path: BTreeMap<&str, _> = plan.nodes.iter().map(|n| (n.path.as_str(), n)).collect();
    assert!(by_path["node_modules/bundler-reg"].has_bundle_dependencies);
    assert!(!by_path["node_modules/bundler-reg"].in_bundle);
    assert!(by_path["node_modules/bundler-git"].has_bundle_dependencies);
    assert!(matches!(
        &by_path["node_modules/bundler-reg/node_modules/inner-a"].kind,
        PlannedNodeKind::Bundled {
            bundler,
            resolved: None,
            integrity: None,
        } if bundler == "node_modules/bundler-reg"
    ));
    assert!(by_path["node_modules/bundler-reg/node_modules/inner-a"].in_bundle);
    assert!(matches!(
        &by_path["node_modules/bundler-reg/node_modules/inner-a/node_modules/deep-leaf"].kind,
        PlannedNodeKind::Bundled { bundler, .. } if bundler == "node_modules/bundler-reg"
    ));
    assert!(matches!(
        &by_path["node_modules/bundler-reg/node_modules/@demo/inner-b"].kind,
        PlannedNodeKind::Bundled {
            bundler,
            resolved: Some(_),
            integrity: Some(_),
        } if bundler == "node_modules/bundler-reg"
    ));
    assert!(matches!(
        &by_path["node_modules/bundler-reg/node_modules/normal-dep"].kind,
        PlannedNodeKind::Package { .. }
    ));
    assert!(!by_path["node_modules/bundler-reg/node_modules/normal-dep"].in_bundle);
    assert!(matches!(
        &by_path["node_modules/bundler-git/node_modules/git-inner"].kind,
        PlannedNodeKind::Bundled { bundler, .. } if bundler == "node_modules/bundler-git"
    ));
    // Bundled children are never prefetched independently.
    assert!(
        !plan
            .prefetch
            .contains_key("node_modules/bundler-reg/node_modules/inner-a")
    );
    assert!(
        !plan
            .prefetch
            .contains_key("node_modules/bundler-reg/node_modules/@demo/inner-b")
    );
    assert!(plan.prefetch.contains_key("node_modules/bundler-reg"));
    assert!(
        plan.prefetch
            .contains_key("node_modules/bundler-reg/node_modules/normal-dep")
    );

    // `--no-rebuild-bundle`, `.npmrc`, and `npm_config_rebuild_bundle` all set `rebuild_bundle: false`.
    let plan_no_rb = match Eligibility::evaluate(
        "ci",
        &["--no-rebuild-bundle"],
        &config,
        &lockfile,
        &manifests,
    ) {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => {
            panic!("expected eligible with --no-rebuild-bundle: {reason}")
        }
    };
    assert!(!plan_no_rb.rebuild_bundle);

    let rc_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("rebuild-bundle=false\n"),
        &BTreeMap::new(),
        platform.clone(),
    )
    .with_npm_major(Some(11));
    let plan_rc = match Eligibility::evaluate("ci", &[], &rc_cfg, &lockfile, &manifests) {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => {
            panic!("expected eligible with .npmrc rebuild-bundle: {reason}")
        }
    };
    assert!(!plan_rc.rebuild_bundle);

    let mut env = BTreeMap::new();
    env.insert("npm_config_rebuild_bundle".to_owned(), "false".to_owned());
    let env_cfg =
        NpmConfig::from_sources(None, None, None, &env, platform.clone()).with_npm_major(Some(11));
    let plan_env = match Eligibility::evaluate("ci", &[], &env_cfg, &lockfile, &manifests) {
        Eligibility::Eligible(plan) => plan,
        Eligibility::Ineligible(reason) => {
            panic!("expected eligible with env rebuild-bundle: {reason}")
        }
    };
    assert!(!plan_env.rebuild_bundle);

    // `plan --all-reasons` on an orphan `inBundle: true` entry without `integrity` reports ONLY
    // `BundledDependency` and NEVER a false-positive `MissingIntegrity`.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"orphan-app","version":"1.0.0","dependencies":{"orphan-pkg":"1.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("package-lock.json"),
        serde_json::json!({
            "name": "orphan-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": {
                    "name": "orphan-app",
                    "version": "1.0.0",
                    "dependencies": { "orphan-pkg": "1.0.0" }
                },
                "node_modules/orphan-pkg": {
                    "version": "1.0.0",
                    "inBundle": true
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let fake_npm = TempDir::new().unwrap();
    fs::write(
        fake_npm.path().join("package.json"),
        r#"{"name":"npm","version":"11.20.0"}"#,
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: fake_npm.path().join("bin/node"),
        npm_dir: fake_npm.path().to_path_buf(),
        node_version: Some("v22.0.0".to_owned()),
    };
    let (reasons, _) = evaluate_dir_all_reasons(
        dir.path(),
        None,
        &["ci".to_owned()],
        platform,
        &BTreeMap::new(),
        None,
        Some(&runtime),
    );
    assert_eq!(reasons.len(), 1, "unexpected reasons: {reasons:?}");
    assert!(
        matches!(
            &reasons[0],
            IneligibleReason::BundledDependency { path, .. } if path == "node_modules/orphan-pkg"
        ),
        "expected BundledDependency, got: {reasons:?}"
    );
}

#[test]
fn workspace_override_forwarding_tracks_arborist_runtime_and_clears_gutenberg_overrides() {
    let sri_plugin = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let sri_eslint = "sha512-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA==";
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("packages/eslint-plugin")).unwrap();
    fs::write(
        tmp.path().join("package.json"),
        serde_json::json!({
            "name": "ws-override-fixture",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "devDependencies": { "eslint": "^10.0.0" },
            "overrides": {
                "eslint-plugin-import": { "eslint": "^10.0.0" }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("packages/eslint-plugin/package.json"),
        serde_json::json!({
            "name": "@demo/eslint-plugin",
            "version": "1.0.0",
            "dependencies": { "eslint-plugin-import": "^2.32.0" }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::json!({
            "name": "ws-override-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ws-override-fixture",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "devDependencies": { "eslint": "^10.0.0" }
                },
                "packages/eslint-plugin": {
                    "name": "@demo/eslint-plugin",
                    "version": "1.0.0",
                    "dependencies": { "eslint-plugin-import": "^2.32.0" }
                },
                "node_modules/@demo/eslint-plugin": {
                    "resolved": "packages/eslint-plugin",
                    "link": true
                },
                "node_modules/eslint-plugin-import": {
                    "version": "2.32.0",
                    "resolved": "https://registry.npmjs.org/eslint-plugin-import/-/eslint-plugin-import-2.32.0.tgz",
                    "integrity": sri_plugin,
                    "peerDependencies": {
                        "eslint": "^2 || ^3 || ^4 || ^5 || ^6 || ^7.2.0 || ^8 || ^9"
                    }
                },
                "node_modules/eslint": {
                    "version": "10.10.0",
                    "resolved": "https://registry.npmjs.org/eslint/-/eslint-10.10.0.tgz",
                    "integrity": sri_eslint
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let platform = Platform::new("darwin", "arm64", None::<String>);
    let eval = |runtime: &NpmRuntime| {
        evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            platform.clone(),
            &empty_env(),
            None,
            Some(runtime),
        )
    };

    // Semver fallback: npm 10, 11.0–11.13, 11.15–11.17, and unknown runtimes stay conservative.
    for ver in ["10.9.11", "11.0.0", "11.13.0", "11.15.0", "11.17.0"] {
        let (_d, rt) = npm_runtime_with_version(ver);
        assert!(!rt.forwards_workspace_overrides(), "npm {ver}");
        assert!(
            matches!(
                eval(&rt),
                Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { ref from, .. })
                    if from == "node_modules/eslint-plugin-import"
            ),
            "expected conservative override rejection on npm {ver}, got {:?}",
            eval(&rt)
        );
    }
    assert!(matches!(
        eval(&no_npm_runtime()),
        Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { .. })
    ));

    // npm 11.14.x falls back due to npm/cli#9357.
    for ver in ["11.14.0", "11.14.1"] {
        let (_d, rt) = npm_runtime_with_version(ver);
        assert!(!rt.forwards_workspace_overrides(), "npm {ver}");
        assert!(
            matches!(
                eval(&rt),
                Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { ref detail })
                    if detail.contains("npm 11.14.x")
            ),
            "expected npm 11.14.x fallback on npm {ver}, got {:?}",
            eval(&rt)
        );
    }

    // npm 11.18+ and 12+ forward root overrides across workspace links.
    for ver in ["11.18.0", "11.21.3", "12.0.0", "12.2.3"] {
        let (_d, rt) = npm_runtime_with_version(ver);
        assert!(rt.forwards_workspace_overrides(), "npm {ver}");
        assert!(
            eval(&rt).is_eligible(),
            "expected Eligible on npm {ver}, got {:?}",
            eval(&rt)
        );
    }

    // Arborist file probes take precedence over package.json semver.
    let make_arborist = |ver: &str, link_js: &str, build_ideal_tree_js: Option<&str>| {
        let (dir, rt) = npm_runtime_with_version(ver);
        let lib = rt.npm_dir.join("node_modules/@npmcli/arborist/lib");
        fs::create_dir_all(lib.join("arborist")).unwrap();
        fs::write(lib.join("link.js"), link_js).unwrap();
        if let Some(bit) = build_ideal_tree_js {
            fs::write(lib.join("arborist/build-ideal-tree.js"), bit).unwrap();
        }
        (dir, rt)
    };

    let (_d_no_fwd, rt_no_fwd) = make_arborist("11.21.3", "class Link extends Node {}", None);
    assert!(matches!(
        eval(&rt_no_fwd),
        Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { .. })
    ));

    let (_d_1114, rt_1114) = make_arborist(
        "11.21.3",
        "recalculateOutEdgesOverrides () { if (this.target) { this.target.updateOverridesEdgeInAdded(this.overrides) } }",
        None,
    );
    assert!(matches!(
        eval(&rt_1114),
        Eligibility::Ineligible(IneligibleReason::UnsupportedOverride { ref detail })
            if detail.contains("npm 11.14.x")
    ));

    let (_d_direct_only, rt_direct_only) = make_arborist(
        "11.21.3",
        "recalculateOutEdgesOverrides () { for (const rule of this.overrides.ruleset.values()) { if (this.target.edgesOut.has(rule.name)) {} } }",
        None,
    );
    assert!(matches!(
        eval(&rt_direct_only),
        Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { .. })
    ));

    let (_d_missing_bit, rt_missing_bit) = make_arborist(
        "11.21.3",
        "recalculateOutEdgesOverrides () { if (!overrideMatchesSubtree(this.overrides, this.target)) return }",
        Some("class IdealTreeBuilder { #resolveLinks () {} }"),
    );
    assert!(matches!(
        eval(&rt_missing_bit),
        Eligibility::Ineligible(IneligibleReason::OverrideNotSatisfied { .. })
    ));

    let (_d_full, rt_full) = make_arborist(
        "10.9.11",
        "recalculateOutEdgesOverrides () { if (!overrideMatchesSubtree(this.overrides, this.target)) return }",
        Some("if (link.overrides) { link.target.updateOverridesEdgeInAdded(link.overrides) }"),
    );
    assert!(eval(&rt_full).is_eligible());

    // Major-only `with_npm_major`: `Some(12)` forwards; `Some(11)` and `Some(10)` stay conservative.
    let lock_raw = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let lock = Lockfile::parse(&lock_raw).unwrap();
    let manifests = ProjectManifests::load_from_dir(tmp.path()).unwrap();
    for (major, expect_ok) in [
        (None, false),
        (Some(10), false),
        (Some(11), false),
        (Some(12), true),
    ] {
        let cfg = NpmConfig::new(platform.clone()).with_npm_major(major);
        let decision = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests);
        assert_eq!(
            decision.is_eligible(),
            expect_ok,
            "with_npm_major({major:?}) gave {decision:?}"
        );
    }

    // Real WordPress/gutenberg fixture: override verification passes on npm 11.18+ / 12+ and
    // fails with `OverrideNotSatisfied` on npm 10 / conservative runtimes.
    let gutenberg_dir = fixtures_dir().join("gutenberg");
    let has_override_reason = |reasons: &[IneligibleReason]| {
        reasons.iter().any(|r| {
            matches!(
                r,
                IneligibleReason::OverrideNotSatisfied { .. }
                    | IneligibleReason::OverrideConflict { .. }
                    | IneligibleReason::UnsupportedOverride { .. }
            )
        })
    };
    let (_d_g10, rt_g10) = npm_runtime_with_version("10.9.11");
    let (g10_reasons, _) = evaluate_dir_all_reasons(
        &gutenberg_dir,
        None,
        &["ci".to_owned()],
        platform.clone(),
        &empty_env(),
        None,
        Some(&rt_g10),
    );
    assert!(
        g10_reasons.iter().any(|r| matches!(
            r,
            IneligibleReason::OverrideNotSatisfied { from, .. }
                if from == "node_modules/eslint-plugin-import"
        )),
        "expected eslint-plugin-import override failure on npm 10, got {g10_reasons:?}"
    );
    for ver in ["11.21.3", "12.2.3"] {
        let (_d_g, rt_g) = npm_runtime_with_version(ver);
        let (reasons, _) = evaluate_dir_all_reasons(
            &gutenberg_dir,
            None,
            &["ci".to_owned()],
            platform.clone(),
            &empty_env(),
            None,
            Some(&rt_g),
        );
        assert!(
            !has_override_reason(&reasons),
            "expected no override errors on gutenberg with npm {ver}, got {reasons:?}"
        );
    }
}

#[test]
fn engine_strict_enforces_root_workspace_and_dependency_engines() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let base_cfg = || {
        NpmConfig::from_sources(
            None,
            None,
            Some("engine-strict = true\n"),
            &empty_env(),
            platform.clone(),
        )
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0")
    };

    // Baseline workspace-monorepo with `engine-strict = true` passes when no engines fail.
    let lock_raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let lock = Lockfile::parse(&lock_raw).unwrap();
    let manifests = ProjectManifests::load_from_dir(&dir).unwrap();
    assert!(Eligibility::evaluate("ci", &[], &base_cfg(), &lock, &manifests).is_eligible());

    // CLI `--engine-strict` and `--no-engine-strict` override `.npmrc`.
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&dir, tmp.path());
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/shared-tool",
        "engines",
        serde_json::json!({ "node": ">=30.0.0" }),
    );
    let mod_lock_raw = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let mod_lock = Lockfile::parse(&mod_lock_raw).unwrap();
    let mod_manifests = ProjectManifests::load_from_dir(tmp.path()).unwrap();

    // Fails under `engine-strict = true` from `.npmrc`.
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &base_cfg(), &mod_lock, &mod_manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));
    // `--no-engine-strict` stays eligible when engines match, and falls back when a package's
    // engines fail so npm emits its `EBADENGINE` warning.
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
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &["--no-engine-strict"],
            &base_cfg(),
            &mod_lock,
            &mod_manifests,
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));
    // `--engine-strict` turns it on when `.npmrc` doesn't set it.
    let non_strict_cfg = NpmConfig::new(platform.clone())
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0");
    assert!(
        Eligibility::evaluate("ci", &[], &non_strict_cfg, &mod_lock, &mod_manifests).is_eligible()
    );
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &["--engine-strict"],
            &non_strict_cfg,
            &mod_lock,
            &mod_manifests,
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));
    // `--omit=dev` skips the omitted devDependency `shared-tool` on npm 11+ (where Arborist
    // gates `#checkEngineAndPlatform` on `!node.shouldOmit(omitSet)`), but rejects it on npm 10
    // (which checks engines on omitted non-optional dependencies too).
    assert!(
        Eligibility::evaluate(
            "ci",
            &["--omit=dev"],
            &base_cfg().with_skips_omitted_engine_checks(true),
            &mod_lock,
            &mod_manifests,
        )
        .is_eligible()
    );
    assert!(matches!(
        Eligibility::evaluate(
            "ci",
            &["--omit=dev"],
            &base_cfg().with_skips_omitted_engine_checks(false),
            &mod_lock,
            &mod_manifests,
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));
    // Without a readable bundled Arborist `build-ideal-tree.js` (e.g. npm 11.0.0 or Arborist
    // hoisted into a sibling `node_modules`), the probe stays conservative and still checks
    // omitted required dependencies.
    let (_d_11_0, rt_11_0) = npm_runtime_with_version("11.0.0");
    assert!(!rt_11_0.skips_omitted_engine_checks());
    assert!(matches!(
        Eligibility::evaluate("ci", &["--omit=dev"], &base_cfg(), &mod_lock, &mod_manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));

    // Pre-command `--engine-strict` and `--no-engine-strict` parse via `split_npm_argv`.
    assert!(
        npm_reflink_core::eligibility::split_npm_argv(&[
            "--engine-strict".to_owned(),
            "ci".to_owned()
        ])
        .is_ok()
    );
    assert!(
        npm_reflink_core::eligibility::split_npm_argv(&[
            "--no-engine-strict".to_owned(),
            "ci".to_owned()
        ])
        .is_ok()
    );

    // Prerelease npm version honors `includePrerelease: true`: `12.0.0-alpha.0` satisfies
    // `>=11.18.0` and `>=12`, but fails `>=12.0.0`.
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/shared-tool",
        "engines",
        serde_json::json!({ "npm": ">=12.0.0" }),
    );
    let npm_eng_raw = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let npm_eng_lock = Lockfile::parse(&npm_eng_raw).unwrap();
    let cfg_pre = NpmConfig::from_sources(
        None,
        None,
        Some("engine-strict = true\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_node_version("v24.18.0")
    .with_npm_version("12.0.0-alpha.0");
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_pre, &npm_eng_lock, &mod_manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/shared-tool",
        "engines",
        serde_json::json!({ "npm": ">=12" }),
    );
    let npm_eng_raw2 = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let npm_eng_lock2 = Lockfile::parse(&npm_eng_raw2).unwrap();
    assert!(
        Eligibility::evaluate("ci", &[], &cfg_pre, &npm_eng_lock2, &mod_manifests).is_eligible()
    );
    // Partial tilde `~12.0` with prerelease `12.0.0-alpha.0` differs between `semver@7.6.x` and
    // `semver@7.7+`, so eligibility falls back conservatively to the active npm.
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/shared-tool",
        "engines",
        serde_json::json!({ "npm": "~12.0" }),
    );
    let npm_eng_tilde_raw = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
    let npm_eng_tilde_lock = Lockfile::parse(&npm_eng_tilde_raw).unwrap();
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_pre, &npm_eng_tilde_lock, &mod_manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "node_modules/shared-tool"
    ));

    // Legacy array-form `engines` and falsy map values are ignored like `checkEngine`;
    // truthy non-strings and unsupported semver syntax fail closed.
    for (engines_val, expect_eligible) in [
        (serde_json::json!(["node >= 999.0.0"]), true),
        (serde_json::json!({ "node": null, "npm": "" }), true),
        (serde_json::json!({ "node": false, "npm": 0 }), true),
        (serde_json::json!({ "node": 18 }), false),
        (serde_json::json!({ "node": "01.2.3" }), false),
    ] {
        set_lock_entry_field(
            &tmp.path().join("package-lock.json"),
            "node_modules/shared-tool",
            "engines",
            engines_val.clone(),
        );
        let raw = fs::read_to_string(tmp.path().join("package-lock.json")).unwrap();
        let parsed = Lockfile::parse(&raw).unwrap();
        let res = Eligibility::evaluate("ci", &[], &base_cfg(), &parsed, &mod_manifests);
        assert_eq!(
            res.is_eligible(),
            expect_eligible,
            "engines={engines_val} gave {res:?}"
        );
    }

    // Root and workspace `package.json` `engines` are enforced under `engine-strict = true`.
    let ws_tmp = TempDir::new().unwrap();
    copy_dir_recursive(&dir, ws_tmp.path());
    let mut root_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(ws_tmp.path().join("package.json")).unwrap())
            .unwrap();
    root_pkg["engines"] = serde_json::json!({ "node": ">=30.0.0" });
    fs::write(
        ws_tmp.path().join("package.json"),
        serde_json::to_string_pretty(&root_pkg).unwrap(),
    )
    .unwrap();
    let ws_lock_raw = fs::read_to_string(ws_tmp.path().join("package-lock.json")).unwrap();
    let ws_lock = Lockfile::parse(&ws_lock_raw).unwrap();
    let ws_manifests = ProjectManifests::load_from_dir(ws_tmp.path()).unwrap();
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &base_cfg(), &ws_lock, &ws_manifests),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path.is_empty()
    ));

    // Fix root `engines` and break workspace `packages/pkg-a` `engines`.
    root_pkg["engines"] = serde_json::json!({ "node": ">=20.0.0" });
    fs::write(
        ws_tmp.path().join("package.json"),
        serde_json::to_string_pretty(&root_pkg).unwrap(),
    )
    .unwrap();
    let mut pkg_a: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(ws_tmp.path().join("packages/pkg-a/package.json")).unwrap(),
    )
    .unwrap();
    pkg_a["engines"] = serde_json::json!({ "npm": ">=99.0.0" });
    fs::write(
        ws_tmp.path().join("packages/pkg-a/package.json"),
        serde_json::to_string_pretty(&pkg_a).unwrap(),
    )
    .unwrap();
    let ws_manifests2 = ProjectManifests::load_from_dir(ws_tmp.path()).unwrap();
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &base_cfg(), &ws_lock, &ws_manifests2),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "packages/pkg-a"
    ));

    // Unknown Node version fails closed when `engines.node` must be checked.
    let unknown_node_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("engine-strict = true\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_npm_version("11.20.0");
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &unknown_node_cfg, &ws_lock, &ws_manifests2),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path.is_empty()
    ));

    // Real WordPress/gutenberg fixture: satisfies `engine-strict = true`, all 2,171 `engines`
    // entries, and root `devEngines` on Node 26.14 + npm 11.21.3 / 12.2.3, and reports
    // `IncompatibleDevEngine` on Node 22.0.0.
    let gutenberg_dir = fixtures_dir().join("gutenberg");
    let has_engine_blocker = |reasons: &[IneligibleReason]| {
        reasons.iter().any(|r| {
            matches!(
                r,
                IneligibleReason::IncompatibleEngine { .. }
                    | IneligibleReason::IncompatibleDevEngine { .. }
            ) || matches!(
                r,
                IneligibleReason::UnsupportedConfigOption { key, .. } if key == "engine-strict"
            )
        })
    };
    for ver in ["11.21.3", "12.2.3"] {
        let (_d, mut rt) = npm_runtime_with_version(ver);
        rt.node_version = Some("v26.14.0".to_owned());
        let (reasons, _) = evaluate_dir_all_reasons(
            &gutenberg_dir,
            None,
            &["ci".to_owned()],
            platform.clone(),
            &empty_env(),
            None,
            Some(&rt),
        );
        assert!(
            !has_engine_blocker(&reasons),
            "expected no engine/devEngines blockers on gutenberg with Node 26.14 + npm {ver}, got {reasons:?}"
        );
    }
    let (_d_old, mut rt_old) = npm_runtime_with_version("11.21.3");
    rt_old.node_version = Some("v22.0.0".to_owned());
    let (old_reasons, _) = evaluate_dir_all_reasons(
        &gutenberg_dir,
        None,
        &["ci".to_owned()],
        platform,
        &empty_env(),
        None,
        Some(&rt_old),
    );
    assert!(
        old_reasons.iter().any(|r| matches!(
            r,
            IneligibleReason::IncompatibleDevEngine { engine, .. } if engine == "runtime"
        )),
        "expected devEngines.runtime failure on gutenberg with Node 22, got {old_reasons:?}"
    );
}

#[test]
fn dev_engines_parity_on_all_fast_path_installs() {
    let dir = fixtures_dir().join("workspace-monorepo");
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let lock_raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let lock = Lockfile::parse(&lock_raw).unwrap();

    let eval_with_root_patch = |patch: serde_json::Value, cfg: &NpmConfig| -> Eligibility {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&dir, tmp.path());
        let mut root_pkg: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(tmp.path().join("package.json")).unwrap())
                .unwrap();
        for (k, v) in patch.as_object().unwrap() {
            root_pkg[k] = v.clone();
        }
        fs::write(
            tmp.path().join("package.json"),
            serde_json::to_string_pretty(&root_pkg).unwrap(),
        )
        .unwrap();
        let manifests = ProjectManifests::load_from_dir(tmp.path()).unwrap();
        Eligibility::evaluate("ci", &[], cfg, &lock, &manifests)
    };

    let cfg = NpmConfig::new(platform.clone())
        .with_node_version("v24.18.0")
        .with_npm_version("11.20.0")
        .with_dev_engines(true);

    // Passing `devEngines` (including array alternatives and `onFail: "ignore"`) stays eligible
    // even with `engine-strict = false`, and skips root `engines` under `engine-strict = true`.
    let strict_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("engine-strict = true\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_node_version("v24.18.0")
    .with_npm_version("11.20.0")
    .with_dev_engines(true);
    assert!(
        eval_with_root_patch(
            serde_json::json!({
                "engines": { "node": ">=99.0.0" },
                "devEngines": {
                    "runtime": [
                        { "name": "bun", "version": ">=1.0.0" },
                        { "name": "node", "version": ">=24.18.0" }
                    ],
                    "packageManager": { "name": "npm", "version": ">=11.18.0", "onFail": "error" },
                    "os": { "name": "darwin" },
                    "cpu": { "name": "arm64" }
                }
            }),
            &strict_cfg,
        )
        .is_eligible()
    );

    // On npm < 10.9 (without `devEngines` support), `devEngines` is ignored and root `engines`
    // IS still enforced under `engine-strict = true`.
    let old_npm_strict_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("engine-strict = true\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_node_version("v24.18.0")
    .with_npm_version("10.8.2")
    .with_dev_engines(false);
    assert!(matches!(
        eval_with_root_patch(
            serde_json::json!({
                "engines": { "node": ">=99.0.0" },
                "devEngines": { "runtime": { "name": "node", "version": ">=20.0.0" } }
            }),
            &old_npm_strict_cfg,
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path.is_empty()
    ));

    // Failing `onFail: "ignore"` passes; `"error"`, `"download"`, `"warn"`, and default fail.
    assert!(
        eval_with_root_patch(
            serde_json::json!({
                "devEngines": { "runtime": { "name": "node", "version": ">=99.0.0", "onFail": "ignore" } }
            }),
            &cfg,
        )
        .is_eligible()
    );
    for on_fail in [None, Some("error"), Some("download"), Some("warn")] {
        let mut rule = serde_json::json!({ "name": "node", "version": ">=99.0.0" });
        if let Some(mode) = on_fail {
            rule["onFail"] = serde_json::json!(mode);
        }
        assert!(
            matches!(
                eval_with_root_patch(serde_json::json!({ "devEngines": { "runtime": rule } }), &cfg),
                Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { ref engine, .. })
                    if engine == "runtime"
            ),
            "expected devEngines failure for onFail={on_fail:?}"
        );
    }

    // `devEngines` uses `includePrerelease: false`: `24.18.1-alpha.1` does NOT satisfy `>=24.18.0`.
    let pre_node_cfg = NpmConfig::new(platform)
        .with_node_version("v24.18.1-alpha.1")
        .with_npm_version("11.20.0")
        .with_dev_engines(true);
    assert!(matches!(
        eval_with_root_patch(
            serde_json::json!({
                "devEngines": { "runtime": { "name": "node", "version": ">=24.18.0" } }
            }),
            &pre_node_cfg,
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { ref engine, .. })
            if engine == "runtime"
    ));

    // Invalid shapes (`null`, unknown engine, unknown prop, missing name, `os.version`) fall back.
    for bad in [
        serde_json::json!(null),
        serde_json::json!({ "unknown": { "name": "x" } }),
        serde_json::json!({ "runtime": { "name": "node", "bogus": true } }),
        serde_json::json!({ "runtime": { "version": ">=20" } }),
        serde_json::json!({ "runtime": { "name": "node", "onFail": "nope" } }),
        serde_json::json!({ "os": { "name": "darwin", "version": ">=20.0.0" } }),
        serde_json::json!({ "libc": { "name": "glibc" } }),
    ] {
        let res = eval_with_root_patch(serde_json::json!({ "devEngines": bad }), &cfg);
        assert!(
            matches!(
                res,
                Eligibility::Ineligible(IneligibleReason::IncompatibleDevEngine { .. })
            ),
            "expected IncompatibleDevEngine for devEngines={bad}, got {res:?}"
        );
    }
}

#[test]
fn optional_dependency_engine_mismatch_prunes_optional_set() {
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let root_manifest = npm_reflink_core::lockfile::Manifest::parse(
        r#"{
            "name": "opt-eng-app",
            "version": "1.0.0",
            "dependencies": { "shared": "^1.0.0" },
            "optionalDependencies": { "opt-parent": "^1.0.0" }
        }"#,
    )
    .unwrap();
    let lock_json = serde_json::json!({
        "name": "opt-eng-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "opt-eng-app",
                "version": "1.0.0",
                "dependencies": { "shared": "^1.0.0" },
                "optionalDependencies": { "opt-parent": "^1.0.0" }
            },
            "node_modules/shared": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/shared/-/shared-1.0.0.tgz",
                "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
            },
            "node_modules/opt-parent": {
                "version": "1.0.0",
                "optional": true,
                "engines": { "node": ">=30.0.0" },
                "resolved": "https://registry.npmjs.org/opt-parent/-/opt-parent-1.0.0.tgz",
                "integrity": "sha512-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA==",
                "dependencies": {
                    "opt-only-child": "^1.0.0",
                    "shared": "^1.0.0"
                }
            },
            "node_modules/opt-only-child": {
                "version": "1.0.0",
                "optional": true,
                "resolved": "https://registry.npmjs.org/opt-only-child/-/opt-only-child-1.0.0.tgz",
                "integrity": "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA=="
            }
        }
    })
    .to_string();
    let lock = Lockfile::parse(&lock_json).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: root_manifest,
        workspaces: BTreeMap::new(),
    };

    // On Node 22 (non-strict), `opt-parent` and its exclusive `opt-only-child` are pruned;
    // `shared` stays.
    let cfg_22 = NpmConfig::new(platform.clone()).with_node_version("v22.0.0");
    let Eligibility::Eligible(plan_22) =
        Eligibility::evaluate("ci", &[], &cfg_22, &lock, &manifests)
    else {
        panic!("expected eligible on Node 22");
    };
    let paths_22: BTreeSet<&str> = plan_22.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(paths_22.contains("node_modules/shared"));
    assert!(!paths_22.contains("node_modules/opt-parent"));
    assert!(!paths_22.contains("node_modules/opt-only-child"));

    // On Node 30, all three packages are included.
    let cfg_30 = NpmConfig::new(platform).with_node_version("v30.0.0");
    let Eligibility::Eligible(plan_30) =
        Eligibility::evaluate("ci", &[], &cfg_30, &lock, &manifests)
    else {
        panic!("expected eligible on Node 30");
    };
    let paths_30: BTreeSet<&str> = plan_30.nodes.iter().map(|n| n.path.as_str()).collect();
    assert!(paths_30.contains("node_modules/shared"));
    assert!(paths_30.contains("node_modules/opt-parent"));
    assert!(paths_30.contains("node_modules/opt-only-child"));
}

// ============================================================================
// Extraneous lockfile entries
// ============================================================================

const ZERO_SRI: &str = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

#[cfg(test)]
fn registry_entry(name: &str, version: &str) -> serde_json::Value {
    serde_json::json!({
        "version": version,
        "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
        "integrity": ZERO_SRI,
    })
}

#[cfg(test)]
fn extraneous_entry(name: &str, version: &str) -> serde_json::Value {
    let mut entry = registry_entry(name, version);
    entry["extraneous"] = serde_json::Value::Bool(true);
    entry
}

#[cfg(test)]
/// A workspace project with one extraneous entry under a dependency and one under the workspace,
/// as `JSON.stringify(lock, null, 2)` writes it.
fn write_extraneous_project(dir: &std::path::Path, extra_npmrc: &str) -> String {
    fs::create_dir_all(dir.join("packages/a")).unwrap();
    fs::write(
        dir.join("package.json"),
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("packages/a/package.json"),
        r#"{"name":"a","version":"1.0.0","dependencies":{"kind-of":"6.0.3"}}"#,
    )
    .unwrap();
    fs::write(dir.join(".npmrc"), extra_npmrc).unwrap();
    let lock = serde_json::json!({
        "lockfileVersion": 3,
        "name": "root",
        "packages": {
            "": {
                "dependencies": { "is-number": "7.0.0" },
                "name": "root",
                "version": "1.0.0",
                "workspaces": ["packages/a"]
            },
            "node_modules/a": { "link": true, "resolved": "packages/a" },
            "node_modules/is-number": registry_entry("is-number", "7.0.0"),
            "node_modules/is-number/node_modules/is-odd": extraneous_entry("is-odd", "3.0.1"),
            "node_modules/kind-of": registry_entry("kind-of", "6.0.3"),
            "packages/a": { "dependencies": { "kind-of": "6.0.3" }, "version": "1.0.0" },
            "packages/a/node_modules/@t/dom/node_modules/ansi-styles":
                extraneous_entry("ansi-styles", "5.2.0"),
            "packages/a/node_modules/is-even": extraneous_entry("is-even", "1.0.0")
        },
        "requires": true,
        "version": "1.0.0"
    });
    let text = format!("{}\n", serde_json::to_string_pretty(&lock).unwrap());
    fs::write(dir.join("package-lock.json"), &text).unwrap();
    text
}

#[cfg(test)]
fn evaluate_extraneous_project(
    dir: &std::path::Path,
    npm_version: &str,
    argv: &[&str],
) -> Eligibility {
    let (_install, runtime) = npm_runtime_with_version(npm_version);
    let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    evaluate_dir(
        dir,
        &argv,
        Platform::new("linux", "x64", Some("glibc")),
        &empty_env(),
        None,
        Some(&runtime),
    )
}

const EXTRANEOUS_LOCS: [&str; 2] = [
    "node_modules/is-number/node_modules/is-odd",
    "packages/a/node_modules/is-even",
];

/// An extraneous entry whose parent folder has no entry: no npm installs or prunes it.
const ORPHAN_LOC: &str = "packages/a/node_modules/@t/dom/node_modules/ansi-styles";

#[cfg(test)]
fn assert_orphan_left_out(decision: &Eligibility) {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    assert!(plan.nodes.iter().all(|n| n.path != ORPHAN_LOC));
    assert_eq!(plan.orphaned_extraneous, vec![ORPHAN_LOC.to_owned()]);
}

#[cfg(test)]
fn planned_paths(decision: &Eligibility) -> BTreeSet<String> {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    plan.nodes.iter().map(|n| n.path.clone()).collect()
}

#[test]
fn npm_ci_installs_extraneous_entries_before_npm_11_11_1_and_prunes_them_since() {
    let dir = TempDir::new().unwrap();
    write_extraneous_project(dir.path(), "");

    for version in ["10.9.11", "11.0.0", "11.11.0"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["ci"]);
        let paths = planned_paths(&decision);
        for loc in EXTRANEOUS_LOCS {
            assert!(paths.contains(loc), "npm {version} ci should install {loc}");
        }
        assert_orphan_left_out(&decision);
        let Eligibility::Eligible(plan) = decision else {
            unreachable!()
        };
        assert_eq!(plan.lockfile_save, None);
    }
    for version in ["11.11.1", "11.21.3", "12.2.3"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["ci"]);
        let paths = planned_paths(&decision);
        for loc in EXTRANEOUS_LOCS {
            assert!(!paths.contains(loc), "npm {version} ci should prune {loc}");
        }
        assert_orphan_left_out(&decision);
        assert!(paths.contains("node_modules/is-number"));
        assert!(paths.contains("node_modules/kind-of"));
        let Eligibility::Eligible(plan) = decision else {
            unreachable!()
        };
        assert_eq!(
            plan.lockfile_save, None,
            "`npm ci` never saves the lockfile"
        );
    }

    // Without npm's version, what `npm ci` does is unknown.
    let decision = evaluate_dir(
        dir.path(),
        &["ci".to_owned()],
        Platform::new("linux", "x64", Some("glibc")),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { ref path, .. })
                if path == EXTRANEOUS_LOCS[0]
        ),
        "{decision:?}"
    );
}

#[test]
fn npm_install_prunes_extraneous_entries_and_saves_the_lockfile_without_them() {
    let dir = TempDir::new().unwrap();
    let text = write_extraneous_project(dir.path(), "");
    let mut expected: serde_json::Value = serde_json::from_str(&text).unwrap();
    for loc in EXTRANEOUS_LOCS {
        expected["packages"].as_object_mut().unwrap().remove(loc);
    }
    let expected = format!("{}\n", serde_json::to_string_pretty(&expected).unwrap());

    for version in ["10.9.11", "11.21.3", "12.2.3"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["install"]);
        let paths = planned_paths(&decision);
        for loc in EXTRANEOUS_LOCS {
            assert!(
                !paths.contains(loc),
                "npm {version} install should prune {loc}"
            );
        }
        assert_orphan_left_out(&decision);
        let Eligibility::Eligible(plan) = decision else {
            unreachable!()
        };
        let save = plan.lockfile_save.expect("npm install saves the lockfile");
        assert_eq!(save.file, "package-lock.json");
        assert_eq!(save.contents, expected);

        // `--no-save` and `save=false` leave the lockfile alone.
        let decision = evaluate_extraneous_project(dir.path(), version, &["install", "--no-save"]);
        let Eligibility::Eligible(plan) = decision else {
            panic!("expected eligible with --no-save, got {decision:?}");
        };
        assert_eq!(plan.lockfile_save, None);
    }

    let no_save = TempDir::new().unwrap();
    write_extraneous_project(no_save.path(), "save=false\n");
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(no_save.path(), "12.2.3", &["install"])
    else {
        panic!("expected eligible with save=false");
    };
    assert_eq!(plan.lockfile_save, None);
}

#[test]
fn extraneous_entries_npm_handles_differently_fall_back() {
    let dir = TempDir::new().unwrap();
    write_extraneous_project(dir.path(), "");
    let lock_path = dir.path().join("package-lock.json");

    // An older `npm ci` with `install-strategy=linked` lists them in the Hidden Lockfile without
    // installing them.
    let linked = TempDir::new().unwrap();
    write_extraneous_project(linked.path(), "install-strategy=linked\n");
    let (_install, runtime) = npm_runtime_with_version("10.9.11");
    let (reasons, _) = evaluate_dir_all_reasons(
        linked.path(),
        None,
        &["ci".to_owned()],
        Platform::new("linux", "x64", Some("glibc")),
        &empty_env(),
        None,
        Some(&runtime),
    );
    assert!(
        reasons
            .iter()
            .any(|r| matches!(r, IneligibleReason::ExtraneousPackage { .. })),
        "{reasons:?}"
    );

    // A stale flag: `is-number` depends on `is-odd`, so npm keeps it and clears the flag.
    set_lock_entry_field(
        &lock_path,
        "node_modules/is-number",
        "dependencies",
        serde_json::json!({ "is-odd": "3.0.1" }),
    );
    let decision = evaluate_extraneous_project(dir.path(), "12.2.3", &["ci"]);
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { ref path, .. })
                if path == EXTRANEOUS_LOCS[0]
        ),
        "{decision:?}"
    );
    // npm 10's `ci` installs the entry as the lockfile records it.
    planned_paths(&evaluate_extraneous_project(dir.path(), "10.9.11", &["ci"]));
}

#[test]
fn ci_extraneous_probe_reads_npm_ci_js_before_the_version() {
    let (install, runtime) = npm_runtime_with_version("11.21.3");
    assert_eq!(runtime.ci_prunes_extraneous(), Some(true));
    let ci = runtime.npm_dir.join("lib/commands/ci.js");
    fs::create_dir_all(ci.parent().unwrap()).unwrap();
    fs::write(
        &ci,
        "const virtualInventory = new Map(arb.virtualTree.inventory)\n",
    )
    .unwrap();
    assert_eq!(runtime.ci_prunes_extraneous(), Some(false));
    fs::write(&ci, "const virtualArb = new Arborist(opts)\n").unwrap();
    assert_eq!(runtime.ci_prunes_extraneous(), Some(true));
    drop(install);

    let (_old, old) = npm_runtime_with_version("11.11.0");
    assert_eq!(old.ci_prunes_extraneous(), Some(false));
    assert_eq!(no_npm_runtime().ci_prunes_extraneous(), None);
}

#[test]
fn gutenberg_extraneous_entries_are_left_out_on_npm_11_21_and_12() {
    // All three sit under `packages/core-data/node_modules/@testing-library/dom`, which has no
    // entry: npm never installs them and `npm install` keeps them in the lockfile.
    let gutenberg_dir = fixtures_dir().join("gutenberg");
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(gutenberg_dir.join("package-lock.json")).unwrap())
            .unwrap();
    let flagged: Vec<&String> = lock["packages"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, e)| e["extraneous"] == serde_json::Value::Bool(true))
        .map(|(loc, _)| loc)
        .collect();
    assert_eq!(flagged.len(), 3, "{flagged:?}");

    for (version, prunes) in [("10.9.11", false), ("11.21.3", true), ("12.2.3", true)] {
        let (_d, mut rt) = npm_runtime_with_version(version);
        rt.node_version = Some("v26.14.0".to_owned());
        let (reasons, _) = evaluate_dir_all_reasons(
            &gutenberg_dir,
            None,
            &["ci".to_owned()],
            Platform::new("linux", "x64", Some("glibc")),
            &empty_env(),
            None,
            Some(&rt),
        );
        let extraneous = reasons
            .iter()
            .any(|r| matches!(r, IneligibleReason::ExtraneousPackage { .. }));
        // npm 10 keeps them, and Gutenberg installs with `install-strategy=linked`.
        assert_eq!(extraneous, !prunes, "npm {version}: {reasons:?}");
    }
}

#[test]
fn npm_install_falls_back_when_npm_would_rewrite_more_of_the_lockfile_than_it_models() {
    let is_save_fallback = |decision: &Eligibility, needle: &str| {
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::ExtraneousPackage { detail, .. })
                if detail.contains(needle)
        )
    };

    // `lockfile-version=2` converts the v3 lockfile; `3` keeps it.
    let v2 = TempDir::new().unwrap();
    write_extraneous_project(v2.path(), "lockfile-version=2\n");
    let decision = evaluate_extraneous_project(v2.path(), "12.2.3", &["install"]);
    assert!(
        is_save_fallback(&decision, "lockfile-version=2"),
        "{decision:?}"
    );
    // `npm ci` and `--no-save` never save the lockfile.
    planned_paths(&evaluate_extraneous_project(v2.path(), "12.2.3", &["ci"]));
    planned_paths(&evaluate_extraneous_project(
        v2.path(),
        "12.2.3",
        &["install", "--no-save"],
    ));
    let v3 = TempDir::new().unwrap();
    write_extraneous_project(v3.path(), "lockfile-version=3\n");
    planned_paths(&evaluate_extraneous_project(
        v3.path(),
        "12.2.3",
        &["install"],
    ));

    // A `license` added to the root `package.json` that the lockfile's root entry lacks.
    let license = TempDir::new().unwrap();
    write_extraneous_project(license.path(), "");
    fs::write(
        license.path().join("package.json"),
        r#"{"name":"root","version":"1.0.0","license":"MIT","workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#,
    )
    .unwrap();
    // npm saves the root entry from `package.json` along with the pruning.
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(license.path(), "12.2.3", &["install"])
    else {
        panic!("expected eligible with a root `license` npm saves");
    };
    let saved = plan.lockfile_save.unwrap().contents;
    assert!(
        saved.contains("\"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n"),
        "{saved}"
    );
    assert!(!saved.contains("is-even"), "{saved}");

    // A workspace `package.json` npm would copy into its entry.
    let ws = TempDir::new().unwrap();
    write_extraneous_project(ws.path(), "");
    fs::write(
        ws.path().join("packages/a/package.json"),
        r#"{"name":"a","version":"1.0.0","scripts":{"postinstall":"node x.js"},"dependencies":{"kind-of":"6.0.3"}}"#,
    )
    .unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(ws.path(), "12.2.3", &["install"])
    else {
        panic!("expected eligible with a workspace install script npm saves");
    };
    let saved = plan.lockfile_save.unwrap().contents;
    assert!(saved.contains(r#""hasInstallScript": true"#), "{saved}");

    // A `directories.bin` without `bin`, which npm 12 expands from the files on disk into the
    // root entry it saves.
    let bin_dir = TempDir::new().unwrap();
    write_extraneous_project(bin_dir.path(), "");
    fs::write(
        bin_dir.path().join("package.json"),
        r#"{"name":"root","version":"1.0.0","directories":{"bin":"bin"},"workspaces":["packages/a"],"dependencies":{"is-number":"7.0.0"}}"#,
    )
    .unwrap();
    fs::create_dir_all(bin_dir.path().join("bin")).unwrap();
    fs::write(bin_dir.path().join("bin/tool"), "").unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(bin_dir.path(), "12.2.3", &["install"])
    else {
        panic!("expected eligible with a root `directories.bin` npm expands");
    };
    let saved = plan.lockfile_save.unwrap().contents;
    assert!(
        saved.contains("\"bin\": {\n        \"tool\": \"bin/tool\"\n      }"),
        "{saved}"
    );

    // `bundleDependencies: true` expands into the dependency names in `package.json` key order,
    // which the check can't see.
    let bundle_all = TempDir::new().unwrap();
    write_extraneous_project(bundle_all.path(), "");
    fs::write(
        bundle_all.path().join("package.json"),
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/a"],"bundleDependencies":true,"dependencies":{"is-number":"7.0.0","kind-of":"6.0.3"}}"#,
    )
    .unwrap();
    let lock_path = bundle_all.path().join("package-lock.json");
    set_lock_entry_field(
        &lock_path,
        "",
        "dependencies",
        serde_json::json!({ "is-number": "7.0.0", "kind-of": "6.0.3" }),
    );
    set_lock_entry_field(
        &lock_path,
        "",
        "bundleDependencies",
        serde_json::json!(["is-number", "kind-of"]),
    );
    let (_install, runtime) = npm_runtime_with_version("12.2.3");
    let (reasons, _) = evaluate_dir_all_reasons(
        bundle_all.path(),
        None,
        &["install".to_owned()],
        Platform::new("linux", "x64", Some("glibc")),
        &empty_env(),
        None,
        Some(&runtime),
    );
    assert!(
        reasons.iter().any(|r| matches!(
            r,
            IneligibleReason::ExtraneousPackage { detail, .. } if detail.contains("at the root")
        )),
        "{reasons:?}"
    );

    // Normalizations npm applies before comparing: a `funding` string becomes `{ url }`, and a
    // dependency also listed in `optionalDependencies` leaves `dependencies`.
    let normalized = TempDir::new().unwrap();
    write_extraneous_project(normalized.path(), "");
    fs::write(
        normalized.path().join("packages/a/package.json"),
        r#"{"name":"a","version":"1.0.0","funding":"https://example.com","dependencies":{"kind-of":"6.0.3","x":"1.0.0"},"optionalDependencies":{"x":"1.0.0"}}"#,
    )
    .unwrap();
    set_lock_entry_field(
        &normalized.path().join("package-lock.json"),
        "packages/a",
        "funding",
        serde_json::json!({ "url": "https://example.com" }),
    );
    set_lock_entry_field(
        &normalized.path().join("package-lock.json"),
        "packages/a",
        "optionalDependencies",
        serde_json::json!({ "x": "1.0.0" }),
    );
    // A missing optional edge is one npm resolves again, so `x` is locked.
    let mut x = registry_entry("x", "1.0.0");
    x["optional"] = serde_json::json!(true);
    for (key, value) in x.as_object().unwrap() {
        set_lock_entry_field(
            &normalized.path().join("package-lock.json"),
            "node_modules/x",
            key,
            value.clone(),
        );
    }
    // npm writes the normalized entry the lockfile already has.
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(normalized.path(), "12.2.3", &["install"])
    else {
        panic!("expected eligible with a normalized workspace entry");
    };
    assert!(plan.lockfile_save.is_some());

    // A lockfile npm can't write: npm fails the install and reports it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ro = TempDir::new().unwrap();
        write_extraneous_project(ro.path(), "");
        let lock = ro.path().join("package-lock.json");
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o444)).unwrap();
        if fs::OpenOptions::new().write(true).open(&lock).is_err() {
            let decision = evaluate_extraneous_project(ro.path(), "12.2.3", &["install"]);
            assert!(
                is_save_fallback(&decision, "can't be written"),
                "{decision:?}"
            );
        }
    }
}

/// After an in-place update, npm 11+ saves the normalized `bin` of each package it linked (added or
/// replaced) and every kept package's `bin` as the lockfile has it. `in_place_lockfile_save` adds
/// exactly the materialized packages' `materialize_bin_edits` to the no-op save: none gives the
/// no-op save, all of them the fresh one, in the lockfile's format or `package.json`'s.
#[test]
fn in_place_lockfile_save_normalizes_only_the_linked_packages_bins() {
    let (_install, runtime) = npm_runtime_with_version("11.21.3");
    let arborist_dir = runtime
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arborist_dir).unwrap();
    fs::write(arborist_dir.join("reify.js"), "#saveLinkedHiddenLockfile").unwrap();
    fs::write(
        arborist_dir.join("isolated-reifier.js"),
        "isUndeclaredWorkspaceLink peerDependenciesMeta",
    )
    .unwrap();
    fs::write(arborist_dir.join("rebuild.js"), "NODE_PATH").unwrap();
    let sri = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let entry = |name: &str, bin: &str| {
        format!(
            r#"    "node_modules/{name}": {{
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz",
      "integrity": "{sri}",
      "bin": {bin}
    }}"#
        )
    };
    let lock = format!(
        r#"{{
  "name": "bin-app",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {{
    "": {{
      "name": "bin-app",
      "version": "1.0.0",
      "dependencies": {{
        "dotted": "1.0.0",
        "plain": "1.0.0",
        "stringy": "1.0.0",
        "unsorted": "1.0.0"
      }}
    }},
{},
{},
{},
{}
  }}
}}
"#,
        entry("dotted", "{\n        \"dotted\": \"./cli.js\"\n      }"),
        entry("plain", "{\n        \"plain\": \"cli.js\"\n      }"),
        entry("stringy", r#""./bin/cli.js""#),
        entry(
            "unsorted",
            "{\n        \"z\": \"./z.js\",\n        \"a\": \"a.js\"\n      }"
        ),
    );
    let manifest = |indent: &str| {
        format!(
            "{{\n{indent}\"name\": \"bin-app\",\n{indent}\"version\": \"1.0.0\",\n{indent}\"dependencies\": {{\n{indent}{indent}\"dotted\": \"1.0.0\",\n{indent}{indent}\"plain\": \"1.0.0\",\n{indent}{indent}\"stringy\": \"1.0.0\",\n{indent}{indent}\"unsorted\": \"1.0.0\"\n{indent}}}\n}}\n"
        )
    };
    let plan_for_lock = |lock: &str, indent: &str, args: &[&str]| {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("package.json"), manifest(indent)).unwrap();
        fs::write(dir.path().join("package-lock.json"), lock).unwrap();
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        match evaluate_dir(
            dir.path(),
            &owned,
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(&runtime),
        ) {
            Eligibility::Eligible(plan) => plan,
            other => panic!("expected an eligible plan: {other:?}"),
        }
    };
    let plan_for = |indent: &str, args: &[&str]| plan_for_lock(&lock, indent, args);
    let set = |locs: &[&'static str]| locs.iter().copied().collect::<BTreeSet<&str>>();
    const ALL: [&str; 3] = [
        "node_modules/dotted",
        "node_modules/stringy",
        "node_modules/unsorted",
    ];

    // The lockfile's format. npm sorts a raw `bin`'s keys whatever it links (the no-op save), and
    // each materialized package alone gets its normalized `bin`. Normalized ones need no edit.
    let plan = plan_for("  ", &["install"]);
    let noop = plan.noop_lockfile_save.clone().expect("raw keys sorted");
    assert!(
        noop.contents
            .contains("\"a\": \"a.js\",\n        \"z\": \"./z.js\""),
        "{}",
        noop.contents
    );
    assert_eq!(
        plan.materialize_bin_edits
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ALL
    );
    let kept = plan
        .in_place_lockfile_save(&lock, &set(&["node_modules/plain"]), &JsonFormat::default())
        .unwrap();
    assert_eq!(
        kept.as_ref(),
        Some(&*noop),
        "a kept package changes nothing more"
    );
    let one = plan
        .in_place_lockfile_save(
            &lock,
            &set(&["node_modules/dotted"]),
            &JsonFormat::default(),
        )
        .unwrap()
        .expect("a save");
    assert!(
        one.contents.contains(r#""dotted": "cli.js""#),
        "{}",
        one.contents
    );
    assert!(
        one.contents.contains(r#""bin": "./bin/cli.js""#),
        "{}",
        one.contents
    );
    assert!(
        one.contents.contains(r#""z": "./z.js""#),
        "{}",
        one.contents
    );
    assert_eq!(
        one.contents
            .replace(r#""dotted": "cli.js""#, r#""dotted": "./cli.js""#),
        noop.contents,
        "only the linked package's `bin` changes"
    );
    let all = plan
        .in_place_lockfile_save(&lock, &set(&ALL), &JsonFormat::default())
        .unwrap()
        .expect("a save");
    assert_eq!(
        all,
        *plan.lockfile_save.clone().unwrap(),
        "every package linked: the fresh save"
    );

    // `package.json` indents with tabs: npm re-saves in its format whatever it links.
    let tabs = plan_for("\t", &["install"]);
    let noop = tabs.noop_lockfile_save.clone().expect("a format save");
    assert!(noop.contents.contains("\t\t\"node_modules/dotted\""));
    assert_eq!(
        tabs.in_place_lockfile_save(&lock, &set(&[]), &JsonFormat::default())
            .unwrap()
            .as_ref(),
        Some(&*noop)
    );
    let all = tabs
        .in_place_lockfile_save(&lock, &set(&ALL), &JsonFormat::default())
        .unwrap()
        .expect("a save");
    assert_eq!(all, *tabs.lockfile_save.clone().unwrap());

    // `install-strategy=linked` links copies of the nodes, so its saves need no such edit (and
    // it leaves a string `bin` to npm).
    let object_bins = lock.replace(
        r#""bin": "./bin/cli.js""#,
        "\"bin\": {\n        \"stringy\": \"./bin/cli.js\"\n      }",
    );
    assert!(
        plan_for_lock(
            &object_bins,
            "  ",
            &["install", "--install-strategy=linked"]
        )
        .materialize_bin_edits
        .is_empty()
    );
}

#[test]
fn unnormalized_bin_plans_fresh_vs_noop_saves_and_falls_back_on_unmodeled_shapes() {
    let (_install, runtime) = npm_runtime_with_version("11.21.3");
    let arborist_dir = runtime
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arborist_dir).unwrap();
    fs::write(arborist_dir.join("reify.js"), "#saveLinkedHiddenLockfile").unwrap();
    fs::write(
        arborist_dir.join("isolated-reifier.js"),
        "isUndeclaredWorkspaceLink peerDependenciesMeta",
    )
    .unwrap();
    fs::write(arborist_dir.join("rebuild.js"), "NODE_PATH").unwrap();
    let make_dir = |bin_json: &str, extra_pkg_json: &str, root_extra: &str| {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("package.json"),
            format!(
                r#"{{"name":"bin-app","version":"1.0.0"{root_extra},"dependencies":{{"vitest":"1.0.0"}}}}"#
            ),
        )
        .unwrap();
        let lock = format!(
            r#"{{
  "name": "bin-app",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {{
    "": {{
      "name": "bin-app",
      "version": "1.0.0",
      "dependencies": {{
        "vitest": "1.0.0"
      }}
    }},
    "node_modules/vitest": {{
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/vitest/-/vitest-1.0.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "bin": {bin_json}{extra_pkg_json}
    }}
  }}
}}
"#
        );
        fs::write(dir.path().join("package-lock.json"), lock).unwrap();
        dir
    };
    let eval = |dir: &std::path::Path, args: &[&str]| {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        evaluate_dir(
            dir,
            &owned,
            Platform::new("darwin", "arm64", None::<String>),
            &empty_env(),
            None,
            Some(&runtime),
        )
    };

    // 1. `./vitest.mjs` on fresh `npm install` saves normalized `package-lock.json`, leaves
    //    `noop_lockfile_save` as `None`, and flags `has_unnormalized_bins`.
    let d1 = make_dir(r#"{"vitest": "./vitest.mjs"}"#, "", "");
    let Eligibility::Eligible(plan) = eval(d1.path(), &["install"]) else {
        panic!("expected eligible for `./vitest.mjs`");
    };
    assert!(plan.has_unnormalized_bins);
    assert!(plan.noop_lockfile_save.is_none());
    let save = plan
        .lockfile_save
        .expect("fresh install saves normalized bin");
    assert_eq!(save.file, "package-lock.json");
    assert!(
        save.contents.contains(r#""vitest": "vitest.mjs""#),
        "{}",
        save.contents
    );
    assert!(!save.contents.contains("./vitest.mjs"), "{}", save.contents);

    // 2. `--no-save` and `npm ci` produce no lockfile save.
    let Eligibility::Eligible(plan_ns) = eval(d1.path(), &["install", "--no-save"]) else {
        panic!("expected eligible for --no-save");
    };
    assert!(plan_ns.lockfile_save.is_none());
    assert!(plan_ns.noop_lockfile_save.is_none());
    assert!(plan_ns.has_unnormalized_bins);

    let Eligibility::Eligible(plan_ci) = eval(d1.path(), &["ci"]) else {
        panic!("expected eligible for ci");
    };
    assert!(plan_ci.lockfile_save.is_none());
    assert!(plan_ci.noop_lockfile_save.is_none());

    // 3. `install-strategy=linked` leaves `package-lock.json` untouched for `./vitest.mjs`, but
    //    falls back for string `bin` (npm's isolated-reifier omits `name` on IsolatedLink).
    let Eligibility::Eligible(plan_linked) =
        eval(d1.path(), &["install", "--install-strategy=linked"])
    else {
        panic!("expected eligible for linked map bin");
    };
    assert!(plan_linked.lockfile_save.is_none());
    assert!(plan_linked.noop_lockfile_save.is_none());
    assert!(plan_linked.has_unnormalized_bins);

    let d_str = make_dir(r#""./vitest.mjs""#, "", "");
    let Eligibility::Eligible(plan_str_hoisted) = eval(d_str.path(), &["install"]) else {
        panic!("expected eligible for hoisted string bin");
    };
    let saved_str = plan_str_hoisted.lockfile_save.unwrap();
    assert!(
        saved_str.contents.contains(r#""vitest": "vitest.mjs""#),
        "{}",
        saved_str.contents
    );
    assert!(matches!(
        eval(d_str.path(), &["install", "--install-strategy=linked"]),
        Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
    ));

    // 4. Empty `{}` is stripped on BOTH fresh and no-op `npm install` (even under `linked`).
    let d_empty = make_dir(r#"{}"#, "", "");
    let Eligibility::Eligible(plan_empty) =
        eval(d_empty.path(), &["install", "--install-strategy=linked"])
    else {
        panic!("expected eligible for empty bin");
    };
    assert!(!plan_empty.has_unnormalized_bins);
    assert!(plan_empty.lockfile_save.is_some());
    assert!(plan_empty.noop_lockfile_save.is_some());
    assert!(
        !plan_empty
            .lockfile_save
            .unwrap()
            .contents
            .contains(r#""bin""#)
    );

    // 5. Unmodeled shapes (duplicate normalized key, non-string value, null, bool) fall back.
    for bad in [
        r#"{"a/x": "./1.js", "b/x": "./2.js"}"#,
        r#"{"vitest": null}"#,
        r#"{"vitest": 123}"#,
        r#"null"#,
        r#"false"#,
    ] {
        let d_bad = make_dir(bad, "", "");
        assert!(
            matches!(
                eval(d_bad.path(), &["ci"]),
                Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
            ),
            "expected UnnormalizedBin fallback for {bad}"
        );
    }

    // 6. The save also writes the root entry from `package.json`; converting the lockfile to
    //    another `lockfile-version` falls back.
    let d_drift = make_dir(r#"{"vitest": "./vitest.mjs"}"#, "", r#","license":"MIT""#);
    let Eligibility::Eligible(plan_drift) = eval(d_drift.path(), &["install"]) else {
        panic!("expected eligible with a root `license` npm saves");
    };
    let saved_drift = plan_drift.lockfile_save.unwrap().contents;
    assert!(
        saved_drift.contains("\"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n"),
        "{saved_drift}"
    );
    assert!(
        saved_drift.contains(r#""vitest": "vitest.mjs""#),
        "{saved_drift}"
    );
    fs::write(d1.path().join(".npmrc"), "lockfile-version=2\n").unwrap();
    assert!(matches!(
        eval(d1.path(), &["install"]),
        Eligibility::Ineligible(IneligibleReason::UnnormalizedBin { .. })
    ));
}

/// The deprecation warnings a plan lists come from the lockfile parse that built the plan, and
/// match a lookup of each extracted node's source entry in the raw lockfile JSON, on hoisted and
/// `install-strategy=linked` plans alike.
#[test]
fn plan_deprecations_match_the_raw_lockfile_on_hoisted_and_linked_plans() {
    use npm_reflink_core::{
        eligibility::Plan,
        fast_path::{Deprecation, plan_deprecations},
    };

    // The lookup `plan_deprecations` made before the plan carried the messages.
    fn from_raw(plan: &Plan, raw: &str) -> Vec<Deprecation> {
        let lock: serde_json::Value = serde_json::from_str(raw).unwrap();
        let packages = lock["packages"].as_object().unwrap();
        plan.nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                ) && !node.in_bundle
            })
            .filter_map(|node| {
                let message = packages
                    .get(plan.source_lockfile_path(&node.path))?
                    .get("deprecated")?
                    .as_str()
                    .filter(|m| !m.is_empty())?;
                let id = match &node.version {
                    Some(version) => format!("{}@{version}", node.name),
                    None => "undefined".to_owned(),
                };
                Some(Deprecation {
                    id,
                    message: message.to_owned(),
                })
            })
            .collect()
    }

    let mut linked_checked = false;
    for fixture in ["typescript", "workspace-monorepo"] {
        let (raw, manifests) = load_fixture_lock_and_manifests(fixture);
        let mut lock_json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let packages = lock_json["packages"].as_object_mut().unwrap();
        for (idx, (loc, entry)) in packages.iter_mut().enumerate() {
            if loc.is_empty() {
                continue;
            }
            // Strings, empty strings, and values that aren't strings, which npm doesn't print.
            let value = match idx % 4 {
                0 | 1 => serde_json::json!(format!("\"{loc}\" is deprecated\n")),
                2 => serde_json::json!(""),
                _ => serde_json::json!(true),
            };
            entry
                .as_object_mut()
                .unwrap()
                .insert("deprecated".to_owned(), value);
        }
        let raw = serde_json::to_string_pretty(&lock_json).unwrap();
        let lock = Lockfile::parse(&raw).unwrap();
        let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>))
            .with_node_version("v22.0.0")
            .with_modern_linked_layout(true);
        for argv in [&[][..], &["--install-strategy=linked"][..]] {
            let decision = Eligibility::evaluate("ci", argv, &cfg, &lock, &manifests);
            let Eligibility::Eligible(plan) = decision else {
                assert!(!argv.is_empty(), "{fixture}: {decision:?}");
                continue;
            };
            let expected = from_raw(&plan, &raw);
            assert!(!expected.is_empty(), "{fixture} {argv:?}");
            assert_eq!(plan_deprecations(&plan), expected, "{fixture} {argv:?}");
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
    assert!(
        linked_checked,
        "no linked plan with store nodes was checked"
    );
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

    // Matching format: no lockfile save planned on `npm install`.
    fs::write(dir.path().join("package.json"), pkg_2sp).unwrap();
    fs::write(dir.path().join("package-lock.json"), lock_2sp).unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible when formats match");
    };
    assert!(plan.lockfile_save.is_none());
    assert!(plan.noop_lockfile_save.is_none());

    // Mismatched indent (`package.json` 2sp, `package-lock.json` tab): both fresh & noop save 2sp.
    fs::write(dir.path().join("package-lock.json"), &lock_tab).unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible when reformatting tab -> 2sp");
    };
    assert_eq!(
        plan.lockfile_save.as_deref().map(|s| s.contents.as_str()),
        Some(lock_2sp)
    );
    assert_eq!(plan.noop_lockfile_save, plan.lockfile_save);

    // `npm ci` and `npm install --no-save` leave `package-lock.json` alone.
    for argv in [&["ci"][..], &["install", "--no-save"][..]] {
        let Eligibility::Eligible(plan) = evaluate_extraneous_project(dir.path(), "11.21.3", argv)
        else {
            panic!("expected eligible for {argv:?}");
        };
        assert!(plan.lockfile_save.is_none(), "{argv:?}");
        assert!(plan.noop_lockfile_save.is_none(), "{argv:?}");
    }

    // Mismatched indent (`package.json` tab, `package-lock.json` 2sp) and CRLF vs LF.
    fs::write(dir.path().join("package.json"), &pkg_tab).unwrap();
    fs::write(dir.path().join("package-lock.json"), lock_2sp).unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible when reformatting 2sp -> tab");
    };
    assert_eq!(
        plan.lockfile_save.as_deref().map(|s| s.contents.as_str()),
        Some(lock_tab.as_str())
    );

    fs::write(dir.path().join("package.json"), &pkg_crlf).unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible when reformatting LF -> CRLF");
    };
    assert_eq!(
        plan.lockfile_save.as_deref().map(|s| s.contents.as_str()),
        Some(lock_crlf.as_str())
    );

    // Unsafe re-save cases fall back with `LockfileFormatMismatch`.
    // 1. `lockfile-version=2` conversion.
    fs::write(dir.path().join(".npmrc"), "lockfile-version=2\n").unwrap();
    let decision = evaluate_extraneous_project(dir.path(), "11.21.3", &["install"]);
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail })
                if detail.contains("lockfile-version=2")
        ),
        "{decision:?}"
    );
    fs::remove_file(dir.path().join(".npmrc")).unwrap();

    // 2. Root `package.json` metadata drift: npm writes it into the re-saved lockfile.
    fs::write(
        dir.path().join("package.json"),
        "{\r\n  \"name\": \"fmt-app\",\r\n  \"version\": \"1.0.0\",\r\n  \"license\": \"MIT\",\r\n  \"dependencies\": {\r\n    \"is-number\": \"7.0.0\"\r\n  }\r\n}\r\n",
    )
    .unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible with a root `license` npm saves");
    };
    assert_eq!(
        plan.noop_lockfile_save.as_deref().map(|s| s.contents.as_str()),
        Some(
            lock_crlf
                .replace(
                    "\"version\": \"1.0.0\",\r\n      \"dependencies\"",
                    "\"version\": \"1.0.0\",\r\n      \"license\": \"MIT\",\r\n      \"dependencies\"",
                )
                .as_str()
        )
    );
    fs::write(dir.path().join("package.json"), &pkg_crlf).unwrap();

    // 3. Read-only `package-lock.json` falls back so npm reports the write error.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let lock_path = dir.path().join("package-lock.json");
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o444)).unwrap();
        let decision = evaluate_extraneous_project(dir.path(), "11.21.3", &["install"]);
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        // When running as root, chmod 0o444 is still writable.
        if !matches!(decision, Eligibility::Eligible(_)) {
            assert!(
                matches!(
                    decision,
                    Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail })
                        if detail.contains("can't be written")
                ),
                "{decision:?}"
            );
        }
    }

    // 4. Unnamed (`dependencies`-only) project whose lockfile top-level `name` comes from the
    //    project directory stays eligible when only indentation changes, while a mismatched
    //    top-level `name` still falls back.
    let unnamed_root = TempDir::new().unwrap();
    let unnamed = unnamed_root.path().join("unnamed-proj");
    fs::create_dir_all(&unnamed).unwrap();
    let unnamed_pkg_tab = "{\n\t\"dependencies\": {\n\t\t\"is-number\": \"7.0.0\"\n\t}\n}\n";
    let unnamed_lock_2sp = "{\n  \"name\": \"unnamed-proj\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"dependencies\": {\n        \"is-number\": \"7.0.0\"\n      }\n    },\n    \"node_modules/is-number\": {\n      \"version\": \"7.0.0\",\n      \"resolved\": \"https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz\",\n      \"integrity\": \"sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==\"\n    }\n  }\n}\n";
    fs::write(unnamed.join("package.json"), unnamed_pkg_tab).unwrap();
    fs::write(unnamed.join("package-lock.json"), unnamed_lock_2sp).unwrap();
    let Eligibility::Eligible(plan) =
        evaluate_extraneous_project(&unnamed, "11.21.3", &["install"])
    else {
        panic!("expected unnamed project to stay eligible on format-only save");
    };
    assert_eq!(
        plan.lockfile_save.as_deref().map(|s| s.contents.as_str()),
        Some(unnamed_lock_2sp.replace("  ", "\t").as_str())
    );
    // Scoped parent folder (`@scope/proj`) derives `@scope/proj`.
    let scoped = unnamed_root.path().join("@myscope/proj");
    fs::create_dir_all(&scoped).unwrap();
    let scoped_lock_2sp = unnamed_lock_2sp.replace("unnamed-proj", "@myscope/proj");
    fs::write(scoped.join("package.json"), unnamed_pkg_tab).unwrap();
    fs::write(scoped.join("package-lock.json"), &scoped_lock_2sp).unwrap();
    assert!(matches!(
        evaluate_extraneous_project(&scoped, "11.21.3", &["install"]),
        Eligibility::Eligible(_)
    ));
    // Genuine top-level `name` drift still falls back.
    fs::write(
        unnamed.join("package-lock.json"),
        unnamed_lock_2sp.replace("unnamed-proj", "stale-name"),
    )
    .unwrap();
    let decision = evaluate_extraneous_project(&unnamed, "11.21.3", &["install"]);
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail })
                if detail.contains("at the root")
        ),
        "{decision:?}"
    );

    // 5. A v2 lockfile missing its top-level legacy `dependencies` tree falls back so npm rebuilds
    //    it on save.
    let v2_missing = TempDir::new().unwrap();
    fs::write(v2_missing.path().join("package.json"), &pkg_tab).unwrap();
    fs::write(
        v2_missing.path().join("package-lock.json"),
        lock_2sp.replace("\"lockfileVersion\": 3", "\"lockfileVersion\": 2"),
    )
    .unwrap();
    let decision = evaluate_extraneous_project(v2_missing.path(), "11.21.3", &["install"]);
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { ref detail })
                if detail.contains("legacy `dependencies`")
        ),
        "{decision:?}"
    );
}

/// `npm install` with a lockfile that is missing or out of sync with `package.json`, and flags and
/// config the Fast-Path supports, is `resolvable`: once Arborist resolves, the Fast-Path may
/// install the lockfile it would save. `npm ci`, an unsupported flag, named packages and any other
/// blocker are not. With that resolved lockfile in hand, the project evaluates as eligible.
#[test]
fn resolvable_install_and_resolved_lockfile() {
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let eval = |dir: &std::path::Path, argv: &[&str], resolved: Option<&str>| {
        let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
        let dirs = IntegrityDirs {
            resolved_lockfile: resolved.map(std::sync::Arc::from),
            resolved_key_orders: None,
            ..IntegrityDirs::default()
        };
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &argv,
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &dirs,
        )
    };

    let out_of_sync = fixtures_dir().join("out-of-sync");
    let evaluated = eval(&out_of_sync, &["install"], None);
    assert!(matches!(
        evaluated.decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
    ));
    assert!(
        evaluated.resolvable,
        "an out-of-date lockfile on npm install"
    );
    assert!(!eval(&out_of_sync, &["ci"], None).resolvable, "npm ci");
    assert!(
        !eval(&out_of_sync, &["install", "--force"], None).resolvable,
        "an unsupported flag"
    );
    assert!(
        !eval(&out_of_sync, &["install", "lodash@4"], None).resolvable,
        "named packages"
    );

    let tmp = TempDir::new().unwrap();
    helpers::copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
    let lock_path = tmp.path().join("package-lock.json");
    let lock_raw = fs::read_to_string(&lock_path).unwrap();
    fs::remove_file(&lock_path).unwrap();
    let missing = eval(tmp.path(), &["install"], None);
    assert!(matches!(
        missing.decision,
        Eligibility::Ineligible(IneligibleReason::MissingLockfile { .. })
    ));
    assert!(missing.resolvable, "a missing lockfile on npm install");
    assert!(!eval(tmp.path(), &["install", "--force"], None).resolvable);
    assert!(!eval(tmp.path(), &["ci"], None).resolvable);

    let resolved = eval(tmp.path(), &["install"], Some(&lock_raw));
    assert!(
        matches!(resolved.decision, Eligibility::Eligible(_)),
        "the resolved lockfile stands in for the missing one: {:?}",
        resolved.decision
    );
    assert!(!resolved.resolvable);
    assert!(
        !lock_path.exists(),
        "evaluating never writes the resolved lockfile"
    );

    // A resolved lockfile that is itself out of sync stays ineligible, and is not resolvable again.
    let stale = fs::read_to_string(out_of_sync.join("package-lock.json")).unwrap();
    let again = eval(&out_of_sync, &["install"], Some(&stale));
    assert!(matches!(again.decision, Eligibility::Ineligible(_)));
    assert!(!again.resolvable);
}

/// Over an existing `node_modules`, an out-of-date lockfile stays resolvable whatever its `bin`
/// entries and extraneous entries look like: the in-place update supports both. Only a Hidden
/// Lockfile that lists an extraneous entry whose parent folder has no entry makes npm read the
/// tree from disk (`assertNoNewer` finds the folder missing), which the update leaves to npm, so
/// npm installs from the start instead of after a declined post-resolve run.
#[test]
fn in_place_blockers_keep_an_existing_tree_with_npm() {
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let evaluate = |dir: &std::path::Path| {
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &["install".to_owned()],
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs::default(),
        )
    };
    let sri = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    const ORPHAN: &str = "node_modules/lost/node_modules/orphan";
    let cases = [
        (
            "node_modules/tool",
            json!({ "version": "1.0.0", "resolved": "https://registry.npmjs.org/tool/-/tool-1.0.0.tgz", "integrity": sri, "bin": { "tool": "./cli.js" } }),
        ),
        (
            ORPHAN,
            json!({ "version": "1.0.0", "resolved": "https://registry.npmjs.org/orphan/-/orphan-1.0.0.tgz", "integrity": sri, "extraneous": true }),
        ),
    ];
    for (path, entry) in cases {
        let tmp = TempDir::new().unwrap();
        helpers::copy_dir_recursive(&fixtures_dir().join("out-of-sync"), tmp.path());
        let lock_path = tmp.path().join("package-lock.json");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
        lock["packages"][path] = entry.clone();
        fs::write(&lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();

        let fresh = evaluate(tmp.path());
        assert!(fresh.resolvable, "{path}: no node_modules yet");
        assert_eq!(fresh.unresolvable_because, None);

        fs::create_dir(tmp.path().join("node_modules")).unwrap();
        let existing = evaluate(tmp.path());
        assert!(existing.resolvable, "{path}: over an existing tree");
        assert_eq!(existing.unresolvable_because, None);

        // A Hidden Lockfile that lists the orphan (as a `hoisted` install writes it) blocks; one
        // that doesn't (a `linked` install's) leaves the tree resolvable.
        let hidden = tmp.path().join("node_modules/.package-lock.json");
        let listed = json!({ "name": "x", "lockfileVersion": 3, "requires": true, "packages": { path: entry } });
        fs::write(&hidden, serde_json::to_string_pretty(&listed).unwrap()).unwrap();
        let listing = evaluate(tmp.path());
        if path == ORPHAN {
            assert!(!listing.resolvable, "a Hidden Lockfile listing the orphan");
            assert_eq!(
                listing.unresolvable_because,
                Some("the Hidden Lockfile lists extraneous entries npm never installs")
            );
        } else {
            assert!(listing.resolvable, "{path}: a Hidden Lockfile listing it");
        }
        let unlisted =
            json!({ "name": "x", "lockfileVersion": 3, "requires": true, "packages": {} });
        fs::write(&hidden, serde_json::to_string_pretty(&unlisted).unwrap()).unwrap();
        assert!(
            evaluate(tmp.path()).resolvable,
            "{path}: a Hidden Lockfile without it"
        );
    }
}

#[test]
fn non_workspace_file_links_and_targets_outside_node_modules() {
    let platform = Platform::new("darwin", "arm64", None::<String>);
    let eval_args = |dir: &std::path::Path, extra: &[&str]| {
        let mut args = vec!["ci".to_owned(), "--ignore-scripts".to_owned()];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &args,
            platform.clone(),
            &empty_env(),
            None,
            Some(&no_npm_runtime()),
            &IntegrityDirs::default(),
        )
    };
    let eval = |dir: &std::path::Path| eval_args(dir, &[]);

    // Valid non-workspace `file:../../vendor/code` link from a workspace, plus disjoint nested
    // same-name overrides and an unreferenced stray entry test.
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("packages/api")).unwrap();
    fs::create_dir_all(tmp.path().join("vendor/code/bin")).unwrap();
    fs::write(
        tmp.path().join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "root",
            "private": true,
            "workspaces": ["packages/*"]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("packages/api/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/api",
            "version": "1.0.0",
            "devDependencies": { "@demo/code": "file:../../vendor/code" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("vendor/code/bin/cli.js"),
        "#!/usr/bin/env node\n",
    )
    .unwrap();

    let lock = json!({
        "name": "root",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "root", "workspaces": ["packages/*"] },
            "node_modules/@demo/api": { "resolved": "packages/api", "link": true },
            "node_modules/@demo/code": { "resolved": "vendor/code", "link": true },
            "packages/api": {
                "name": "@demo/api",
                "version": "1.0.0",
                "devDependencies": { "@demo/code": "file:../../vendor/code" }
            },
            "vendor/code": {
                "name": "@demo/code",
                "version": "0.1.0",
                "dev": true,
                "bin": { "demo-code": "bin/cli.js" }
            }
        }
    });
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let res = eval(tmp.path());
    match &res.decision {
        Eligibility::Eligible(plan) => {
            let link_node = plan
                .nodes
                .iter()
                .find(|n| n.path == "node_modules/@demo/code")
                .expect("planned non-workspace link");
            assert!(matches!(
                &link_node.kind,
                PlannedNodeKind::Link { link_target } if link_target == "vendor/code"
            ));
            assert!(link_node.dev);
            assert_eq!(
                link_node.bins.get("demo-code").map(String::as_str),
                Some("bin/cli.js")
            );
            assert!(
                !plan.nodes.iter().any(|n| n.path == "vendor/code"),
                "target directory stays in place and is not planned as a node"
            );
        }
        other => panic!("expected Eligible, got {other:?}"),
    }

    // `@demo/api` reaches the target only through a dev edge, so npm flags it `dev` and
    // `--omit=dev` omits both link and target.
    match &eval_args(tmp.path(), &["--omit=dev"]).decision {
        Eligibility::Eligible(plan) => {
            assert!(
                !plan
                    .nodes
                    .iter()
                    .any(|n| n.path == "node_modules/@demo/code")
            );
            assert!(plan.omitted.contains("node_modules/@demo/code"));
            assert!(plan.omitted.contains("vendor/code"));
        }
        other => panic!("expected Eligible under --omit=dev, got {other:?}"),
    }

    // Arborist reloads omitted link targets too, so `npm ci --omit=dev` reports a dependency the
    // lockfile lacks. The omitted link must not skip the manifest check.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "dependencies": { "extra": "1.0.0" },
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval_args(tmp.path(), &["--omit=dev"]).decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "vendor/code"
    ));

    // A shared link target must satisfy registry range edges without `includePrerelease`, like
    // `dep-valid.js`: `^0.1.0` accepts `0.1.0` but rejects `0.1.1-beta.1`.
    for (version, expect_ok) in [("0.1.0", true), ("0.1.1-beta.1", false)] {
        fs::write(
            tmp.path().join("vendor/code/package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "@demo/code",
                "version": version,
                "bin": { "demo-code": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            tmp.path().join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "root",
                "private": true,
                "workspaces": ["packages/*"],
                "dependencies": { "@demo/code": "^0.1.0" }
            }))
            .unwrap(),
        )
        .unwrap();
        let mut shared = lock.clone();
        shared["packages"][""]["dependencies"] = json!({ "@demo/code": "^0.1.0" });
        shared["packages"]["vendor/code"]["version"] = json!(version);
        shared["packages"]["vendor/code"]["dev"] = json!(false);
        fs::write(
            tmp.path().join("package-lock.json"),
            serde_json::to_string_pretty(&shared).unwrap(),
        )
        .unwrap();
        let decision = eval(tmp.path()).decision;
        if expect_ok {
            assert!(
                matches!(decision, Eligibility::Eligible(_)),
                "{version}: expected Eligible, got {decision:?}"
            );
        } else {
            assert!(
                matches!(
                    decision,
                    Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
                        | Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { .. })
                ),
                "{version}: expected a fallback, got {decision:?}"
            );
        }
    }
    fs::write(
        tmp.path().join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "root",
            "private": true,
            "workspaces": ["packages/*"]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // npm writes `Shrinkwrap.metaFromNode` of the reloaded target into both lockfiles, so a
    // metadata-only edit leaves the locked entry stale and must fall back, on the omitted path
    // too. Equal metadata in npm's normalized form stays eligible: a string `funding` matches
    // `{ url }`, an object `license` its `type`, and empty `engines` its absence.
    let write_target = |extra: serde_json::Value| {
        let mut manifest = json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "bin": { "demo-code": "bin/cli.js" }
        });
        for (k, v) in extra.as_object().unwrap() {
            manifest[k] = v.clone();
        }
        fs::write(
            tmp.path().join("vendor/code/package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
    };
    for (extra, field) in [
        (json!({ "license": "MIT" }), "license"),
        (json!({ "funding": "https://example.com/fund" }), "funding"),
        (json!({ "engines": { "node": ">=18" } }), "engines"),
        (json!({ "deprecated": "use something else" }), "deprecated"),
        (
            json!({ "devDependencies": { "tool": "^1.0.0" } }),
            "devDependencies",
        ),
        (
            json!({ "scripts": { "postinstall": "node setup.js" } }),
            "hasInstallScript",
        ),
    ] {
        write_target(extra);
        for args in [&[][..], &["--omit=dev"][..]] {
            let decision = eval_args(tmp.path(), args).decision;
            assert!(
                matches!(
                    &decision,
                    Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, detail })
                        if path == "vendor/code" && detail.contains(field)
                ),
                "{field} {args:?}: expected ManifestOutOfSync, got {decision:?}"
            );
        }
    }
    write_target(json!({
        "license": { "type": "MIT", "url": "https://example.com/license" },
        "funding": "https://example.com/fund",
        "engines": {}
    }));
    let mut with_meta = lock.clone();
    with_meta["packages"]["vendor/code"]["license"] = json!("MIT");
    with_meta["packages"]["vendor/code"]["funding"] = json!({ "url": "https://example.com/fund" });
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&with_meta).unwrap(),
    )
    .unwrap();
    for args in [&[][..], &["--omit=dev"][..]] {
        let decision = eval_args(tmp.path(), args).decision;
        assert!(
            matches!(decision, Eligibility::Eligible(_)),
            "normalized metadata {args:?}: expected Eligible, got {decision:?}"
        );
    }
    // The lockfile entry drifting from the unchanged disk manifest falls back too.
    with_meta["packages"]["vendor/code"]["license"] = json!("ISC");
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&with_meta).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "vendor/code"
    ));
    write_target(json!({}));
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // `npm-package-arg` rejects `link:` (`EUNSUPPORTEDPROTOCOL`) and a `npm:` alias of a
    // directory ("aliases only work for registry deps"), so neither edge may validate the link.
    for spec in [
        "link:../../vendor/code",
        "npm:@demo/code@file:../../vendor/code",
    ] {
        let mut bad_lock = lock.clone();
        bad_lock["packages"]["packages/api"]["devDependencies"]["@demo/code"] = json!(spec);
        fs::write(
            tmp.path().join("packages/api/package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "@demo/api",
                "version": "1.0.0",
                "devDependencies": { "@demo/code": spec }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            tmp.path().join("package-lock.json"),
            serde_json::to_string_pretty(&bad_lock).unwrap(),
        )
        .unwrap();
        let decision = eval(tmp.path()).decision;
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
            ),
            "{spec}: expected NonWorkspaceLink, got {decision:?}"
        );
    }
    // `FILE:` is a directory spec in any case.
    let mut upper_lock = lock.clone();
    upper_lock["packages"]["packages/api"]["devDependencies"]["@demo/code"] =
        json!("FILE:../../vendor/code");
    fs::write(
        tmp.path().join("packages/api/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/api",
            "version": "1.0.0",
            "devDependencies": { "@demo/code": "FILE:../../vendor/code" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&upper_lock).unwrap(),
    )
    .unwrap();
    let decision = eval(tmp.path()).decision;
    assert!(
        matches!(decision, Eligibility::Eligible(_)),
        "FILE: expected Eligible, got {decision:?}"
    );
    fs::write(
        tmp.path().join("packages/api/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/api",
            "version": "1.0.0",
            "devDependencies": { "@demo/code": "file:../../vendor/code" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // 1. Target `name`, `version`, and dependency mismatches fall back before mutating disk.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({ "name": "@demo/wrong", "version": "0.1.0" }))
            .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "vendor/code"
    ));

    // Target version mismatch falls back.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.2.0",
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "vendor/code"
    ));

    // Target adding a required dependency on disk falls back.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "dependencies": { "missing-pkg": "^1.0.0" },
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { ref path, .. })
            if path == "vendor/code"
    ));

    // Target with incompatible `os` constraint triggers `IncompatiblePlatform`.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "os": ["win32"],
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::IncompatiblePlatform { ref path, .. })
            if path == "vendor/code"
    ));

    // Target with incompatible `engines` triggers `IncompatibleEngine` when `engine-strict` is on.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "engines": { "node": ">=999.0.0" },
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval_args(tmp.path(), &["--engine-strict"]).decision,
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { ref path, .. })
            if path == "vendor/code"
    ));

    // Restore valid name.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();

    // Workspace requesting a different directory target (`file:../../vendor/other`) falls back even
    // when `vendor/code` has the matching package name.
    let mut wrong_dir_lock = lock.clone();
    wrong_dir_lock["packages"]["packages/api"]["devDependencies"]["@demo/code"] =
        json!("file:../../vendor/other");
    fs::write(
        tmp.path().join("packages/api/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/api",
            "version": "1.0.0",
            "devDependencies": { "@demo/code": "file:../../vendor/other" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&wrong_dir_lock).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    fs::write(
        tmp.path().join("packages/api/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/api",
            "version": "1.0.0",
            "devDependencies": { "@demo/code": "file:../../vendor/code" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // 2. Target with its own `node_modules` listed in lockfile falls back.
    fs::write(
        tmp.path().join("vendor/code/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@demo/code",
            "version": "0.1.0",
            "dependencies": { "sub": "1.0.0" },
            "bin": { "demo-code": "bin/cli.js" }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut with_nm = lock.clone();
    with_nm["packages"]["vendor/code"]["dependencies"] = json!({ "sub": "1.0.0" });
    with_nm["packages"]["vendor/code/node_modules/sub"] = json!({
        "version": "1.0.0",
        "dev": true,
        "resolved": "https://registry.npmjs.org/sub/-/sub-1.0.0.tgz",
        "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
    });
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&with_nm).unwrap(),
    )
    .unwrap();
    let decision = eval(tmp.path()).decision;
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ),
        "{decision:?}"
    );
    write_target(json!({}));

    // 3. An unreferenced entry outside `node_modules` falls back: nothing reaches it, so npm
    //    prunes it, and it is no link target either.
    let mut stray = lock.clone();
    stray["packages"]["vendor/unlinked"] = json!({ "name": "stray", "version": "1.0.0" });
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&stray).unwrap(),
    )
    .unwrap();
    let decision = eval(tmp.path()).decision;
    assert!(
        matches!(
            &decision,
            Eligibility::Ineligible(
                IneligibleReason::InvalidLocation { path, .. }
                    | IneligibleReason::ExtraneousPackage { path, .. }
            ) if path == "vendor/unlinked"
        ),
        "{decision:?}"
    );

    // 4. Target normalized path escaping root falls back.
    let mut escaping = lock.clone();
    escaping["packages"]["node_modules/@demo/code"]["resolved"] = json!("../outside/code");
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&escaping).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::InvalidLocation { .. })
    ));
    fs::write(
        tmp.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // 5. Missing target directory falls back.
    fs::remove_dir_all(tmp.path().join("vendor/code")).unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));

    // 6. Target that is a file (tarball) rather than a directory falls back.
    fs::write(tmp.path().join("vendor/code"), b"not-a-dir").unwrap();
    assert!(matches!(
        eval(tmp.path()).decision,
        Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
    ));
    fs::remove_file(tmp.path().join("vendor/code")).unwrap();

    // 7. Symlinked target directory pointing outside project root falls back.
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        fs::write(
            outside.path().join("package.json"),
            r#"{"name":"@demo/code","version":"0.1.0"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("vendor/code")).unwrap();
        assert!(matches!(
            eval(tmp.path()).decision,
            Eligibility::Ineligible(IneligibleReason::NonWorkspaceLink { .. })
        ));
    }
}

#[test]
fn remote_https_tarballs_with_sha512_respect_allow_remote_and_guards() {
    let sri = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let url = "https://cdn.example.com/pkg/pkg-1.0.0.tgz";
    let platform = Platform::new("darwin", "arm64", None::<String>);

    let root_manifest = json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": { "pkg": url }
    })
    .to_string();
    let root_manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(&root_manifest).unwrap(),
        workspaces: BTreeMap::new(),
    };
    let root_lock_raw = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "pkg": url } },
            "node_modules/pkg": {
                "version": "1.0.0",
                "resolved": url,
                "integrity": sri
            }
        }
    })
    .to_string();
    let root_lock = Lockfile::parse(&root_lock_raw).unwrap();

    // npm 12 default (`allow-remote=none`) falls back, while `allow-remote=root` and
    // `allow-remote=all` accept the root dependency.
    for (rc, npm_ver, expect_ok) in [
        ("", "12.2.3", false),
        ("allow-remote = none\n", "12.2.3", false),
        ("allow-remote = root\n", "12.2.3", true),
        ("allow-remote = all\n", "12.2.3", true),
        ("", "11.21.3", true),
        ("", "10.9.11", true),
    ] {
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &empty_env(), platform.clone())
            .with_npm_version(npm_ver);
        let res = Eligibility::evaluate("ci", &[], &cfg, &root_lock, &root_manifests);
        if expect_ok {
            match res {
                Eligibility::Eligible(plan) => {
                    let spec = plan
                        .prefetch
                        .get("node_modules/pkg")
                        .expect("prefetch spec");
                    assert!(!spec.allow_remote_all);
                    assert!(spec.is_root);
                }
                other => panic!("expected Eligible for rc={rc:?} npm={npm_ver}, got {other:?}"),
            }
        } else {
            assert!(
                matches!(
                    res,
                    Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption {
                        ref key,
                        ..
                    }) if key == "allow-remote"
                ),
                "expected allow-remote fallback for rc={rc:?} npm={npm_ver}, got {res:?}"
            );
        }
    }

    // Transitive `https://` edge is rejected under `allow-remote=root` even when root also depends
    // on it, and accepted under `allow-remote=all`.
    let transitive_manifest = json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": { "pkg": url, "mid": "1.0.0" }
    })
    .to_string();
    let transitive_manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: npm_reflink_core::lockfile::Manifest::parse(&transitive_manifest).unwrap(),
        workspaces: BTreeMap::new(),
    };
    let transitive_lock_raw = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "pkg": url, "mid": "1.0.0" } },
            "node_modules/mid": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/mid/-/mid-1.0.0.tgz",
                "integrity": sri,
                "dependencies": { "pkg": url }
            },
            "node_modules/pkg": {
                "version": "1.0.0",
                "resolved": url,
                "integrity": sri
            }
        }
    })
    .to_string();
    let transitive_lock = Lockfile::parse(&transitive_lock_raw).unwrap();
    let cfg_root = NpmConfig::from_sources(
        None,
        None,
        Some("allow-remote = root\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_npm_version("12.2.3");
    assert!(matches!(
        Eligibility::evaluate("ci", &[], &cfg_root, &transitive_lock, &transitive_manifests),
        Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { ref key, .. })
            if key == "allow-remote"
    ));
    let cfg_all = NpmConfig::from_sources(
        None,
        None,
        Some("allow-remote = all\n"),
        &empty_env(),
        platform.clone(),
    )
    .with_npm_version("12.2.3");
    assert!(
        Eligibility::evaluate("ci", &[], &cfg_all, &transitive_lock, &transitive_manifests)
            .is_eligible()
    );

    // Keep falling back for `http://`, missing integrity, `sha1-` only, `#` fragment, and `.git`.
    for (bad_url, bad_int) in [
        ("http://cdn.example.com/pkg/pkg-1.0.0.tgz", Some(sri)),
        (url, None),
        (url, Some("sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=")),
        (
            "https://cdn.example.com/pkg/pkg-1.0.0.tgz#deadbeef",
            Some(sri),
        ),
        ("https://cdn.example.com/pkg/pkg.git", Some(sri)),
    ] {
        let m_str = json!({
            "name": "app",
            "version": "1.0.0",
            "dependencies": { "pkg": bad_url }
        })
        .to_string();
        let m = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: npm_reflink_core::lockfile::Manifest::parse(&m_str).unwrap(),
            workspaces: BTreeMap::new(),
        };
        let mut pkg_entry = json!({ "version": "1.0.0", "resolved": bad_url });
        if let Some(int) = bad_int {
            pkg_entry["integrity"] = json!(int);
        }
        let l_raw = json!({
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "dependencies": { "pkg": bad_url } },
                "node_modules/pkg": pkg_entry
            }
        })
        .to_string();
        let l = Lockfile::parse(&l_raw).unwrap();
        assert!(
            !Eligibility::evaluate("ci", &[], &cfg_all, &l, &m).is_eligible(),
            "expected fallback for url={bad_url}, integrity={bad_int:?}"
        );
    }

    // Query string differences on remote `https://` tarballs must fall back, while identical queries match.
    let make_query_case = |req_url: &str, resolved_url: &str| {
        let m_str = json!({
            "name": "app",
            "version": "1.0.0",
            "dependencies": { "pkg": req_url }
        })
        .to_string();
        let m = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: npm_reflink_core::lockfile::Manifest::parse(&m_str).unwrap(),
            workspaces: BTreeMap::new(),
        };
        let l_raw = json!({
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "dependencies": { "pkg": req_url } },
                "node_modules/pkg": {
                    "version": "1.0.0",
                    "resolved": resolved_url,
                    "integrity": sri
                }
            }
        })
        .to_string();
        let l = Lockfile::parse(&l_raw).unwrap();
        Eligibility::evaluate("ci", &[], &cfg_all, &l, &m)
    };
    assert!(matches!(
        make_query_case(
            "https://cdn.example.com/pkg/download?v=2",
            "https://cdn.example.com/pkg/download?v=1",
        ),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    assert!(
        make_query_case(
            "https://cdn.example.com/pkg/download?v=2",
            "https://cdn.example.com/pkg/download?v=2",
        )
        .is_eligible()
    );

    // `dep-valid.js` compares the whole fetch spec, so a different userinfo falls back too.
    assert!(matches!(
        make_query_case(
            "https://alice@cdn.example.com/pkg/pkg-1.0.0.tgz",
            "https://bob@cdn.example.com/pkg/pkg-1.0.0.tgz",
        ),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
    assert!(matches!(
        make_query_case(
            "https://cdn.example.com/pkg/pkg-1.0.0.tgz",
            "https://alice@cdn.example.com/pkg/pkg-1.0.0.tgz",
        ),
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));

    // `npm-package-arg` rejects a `npm:` alias of a remote tarball ("aliases only work for
    // registry deps"), so it falls back for npm to report the error.
    let alias = make_query_case(&format!("npm:pkg@{url}"), url);
    assert!(
        matches!(
            alias,
            Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
        ),
        "expected NonRegistryResolved for a remote alias, got {alias:?}"
    );
}

/// Without `engine-strict`, the plan lists the `EBADENGINE` warnings npm's `buildIdealTree` logs,
/// in its order. Expected from `npm ci` on npm 10.9, 11.21 and 12.2 with the same project: the
/// root, then non-link entries in lockfile order (a workspace or non-workspace link target outside
/// `node_modules` read from its `package.json`), then every link with its target's lockfile entry.
/// `required` keeps source key order; no version prints `package: undefined`; optional entries
/// never warn; omitted ones warn only where Arborist doesn't skip them (npm 10, npm 11.0).
#[test]
fn engine_warnings_follow_arborist_inventory_without_engine_strict() {
    let sri = format!("sha512-{}==", "A".repeat(86));
    let reg = |name: &str| format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz");
    let eng = r#""engines":{"node":">=99"}"#;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    for sub in ["packages/w", "packages/nv", "vendor/l"] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(
        root.join("package.json"),
        format!(
            r#"{{"name":"p","version":"1.0.0",{eng},"workspaces":["packages/*"],"dependencies":{{"x":"npm:y@1.0.0","b":"1.0.0","l":"file:vendor/l"}},"devDependencies":{{"d":"1.0.0"}},"optionalDependencies":{{"o":"1.0.0"}}}}"#
        ),
    )
    .unwrap();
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
            r#""version":"1.0.0","resolved":"{}","integrity":"{sri}"{extra}"#,
            reg(name)
        )
    };
    let lock = format!(
        r#"{{"name":"p","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{{
"":{{"name":"p","version":"1.0.0","workspaces":["packages/*"],{eng},"dependencies":{{"x":"npm:y@1.0.0","b":"1.0.0","l":"file:vendor/l"}},"devDependencies":{{"d":"1.0.0"}},"optionalDependencies":{{"o":"1.0.0"}}}},
"node_modules/x":{{"name":"y",{x}}},
"node_modules/b":{{{b}}},
"node_modules/d":{{{d}}},
"node_modules/o":{{{o}}},
"node_modules/w":{{"resolved":"packages/w","link":true}},
"node_modules/nv":{{"resolved":"packages/nv","link":true}},
"node_modules/l":{{"resolved":"vendor/l","link":true}},
"packages/w":{{"version":"2.0.0",{eng}}},
"packages/nv":{{{eng}}},
"vendor/l":{{"version":"3.0.0","engines":{{"node":">=98"}}}}
}}}}"#,
        x = pkg("y", r#","engines":{"npm":">=1","node":">=99"}"#),
        b = pkg("b", r#","engines":["node >=99"]"#),
        d = pkg("d", &format!(r#","dev":true,{eng}"#)),
        o = pkg("o", &format!(r#","optional":true,{eng}"#)),
    );
    fs::write(root.join("package-lock.json"), lock).unwrap();

    let warnings = |runtime: &NpmRuntime, argv: &[&str]| -> Vec<(Option<String>, String)> {
        let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
        let decision = evaluate_dir(
            root,
            &argv,
            Platform::new("linux", "x64", Some("glibc")),
            &empty_env(),
            None,
            Some(runtime),
        );
        let Eligibility::Eligible(plan) = decision else {
            panic!("expected eligible, got {decision:?}");
        };
        for w in &plan.engine_warnings {
            assert_eq!(w.node.as_deref(), Some("v22.0.0"));
        }
        plan.engine_warnings
            .iter()
            .map(|w| (w.id.clone(), w.required_json.clone()))
            .collect()
    };
    let n99 = r#"{"node":">=99"}"#.to_owned();
    let expected = |with_dev: bool| {
        let mut out = vec![
            (Some("p@1.0.0".to_owned()), n99.clone()),
            (
                Some("y@1.0.0".to_owned()),
                r#"{"npm":">=1","node":">=99"}"#.to_owned(),
            ),
        ];
        if with_dev {
            out.push((Some("d@1.0.0".to_owned()), n99.clone()));
        }
        // The link target's lockfile entry must match its `package.json`, or the install falls
        // back, so both of its warnings carry the same `engines`.
        for _ in 0..2 {
            out.push((Some("w@2.0.0".to_owned()), n99.clone()));
            out.push((None, n99.clone()));
            out.push((Some("l@3.0.0".to_owned()), r#"{"node":">=98"}"#.to_owned()));
        }
        out
    };

    let (_old, old_npm) = npm_runtime_with_version("10.9.4");
    assert_eq!(warnings(&old_npm, &["ci"]), expected(true));
    assert_eq!(warnings(&old_npm, &["ci", "--omit=dev"]), expected(true));
    let (_new, new_npm) = npm_runtime_with_version("11.21.3");
    let arborist = new_npm
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arborist).unwrap();
    fs::write(
        arborist.join("build-ideal-tree.js"),
        "  async #checkEngineAndPlatform () {\n    if (!node.optional && !node.shouldOmit(omitSet)) {}\n  }\n",
    )
    .unwrap();
    assert_eq!(warnings(&new_npm, &["ci"]), expected(true));
    assert_eq!(warnings(&new_npm, &["ci", "--omit=dev"]), expected(false));
    let npm_of = |npm: &NpmRuntime| {
        let argv = ["ci".to_owned()];
        match evaluate_dir(
            root,
            &argv,
            Platform::new("linux", "x64", Some("glibc")),
            &empty_env(),
            None,
            Some(npm),
        ) {
            Eligibility::Eligible(plan) => plan.engine_warnings[0].npm.clone(),
            other => panic!("expected eligible, got {other:?}"),
        }
    };
    assert_eq!(npm_of(&new_npm).as_deref(), Some("11.21.3"));

    // `engine-strict` fails the install in npm instead, so the Fast-Path falls back.
    assert!(matches!(
        evaluate_dir(
            root,
            &["ci".to_owned(), "--engine-strict".to_owned()],
            Platform::new("linux", "x64", Some("glibc")),
            &empty_env(),
            None,
            Some(&new_npm),
        ),
        Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { .. })
    ));
}

/// Workspace `packages/a` lists `kind-of` in both `dependencies` and `devDependencies`, so Arborist
/// keeps the `dev` edge and npm's `calcDepFlags` makes `kind-of` and `is-buffer` (which only
/// `kind-of` needs) `dev`, while the lockfile records both as prod. `packages/a` also has the
/// `devDependencies` entry `is-odd` with `is_odd_spec`, locked at `3.0.1` in its own
/// `node_modules`. `root_extra` is merged into the root `package.json`.
#[cfg(test)]
fn write_dev_flag_project(
    dir: &std::path::Path,
    is_odd_spec: &str,
    root_extra: serde_json::Value,
) -> String {
    fs::create_dir_all(dir.join("packages/a")).unwrap();
    let mut root = serde_json::json!({
        "name": "root",
        "version": "1.0.0",
        "workspaces": ["packages/a"],
        "dependencies": { "is-number": "7.0.0" }
    });
    for (key, value) in root_extra.as_object().unwrap() {
        root[key] = value.clone();
    }
    fs::write(dir.join("package.json"), root.to_string()).unwrap();
    let ws = serde_json::json!({
        "name": "a",
        "version": "1.0.0",
        "dependencies": { "kind-of": "6.0.3" },
        "devDependencies": { "is-odd": is_odd_spec, "kind-of": "6.0.3" }
    });
    fs::write(dir.join("packages/a/package.json"), ws.to_string()).unwrap();
    let mut kind_of = registry_entry("kind-of", "6.0.3");
    kind_of["dependencies"] = serde_json::json!({ "is-buffer": "^1.1.5" });
    let mut is_odd = registry_entry("is-odd", "3.0.1");
    is_odd["dev"] = serde_json::Value::Bool(true);
    let lock = serde_json::json!({
        "lockfileVersion": 3,
        "name": "root",
        "packages": {
            "": {
                "dependencies": { "is-number": "7.0.0" },
                "name": "root",
                "version": "1.0.0",
                "workspaces": ["packages/a"]
            },
            "node_modules/a": { "link": true, "resolved": "packages/a" },
            "node_modules/is-number": registry_entry("is-number", "7.0.0"),
            "packages/a": {
                "dependencies": { "kind-of": "6.0.3" },
                "devDependencies": { "is-odd": is_odd_spec, "kind-of": "6.0.3" },
                "version": "1.0.0"
            },
            "packages/a/node_modules/is-buffer": registry_entry("is-buffer", "1.1.6"),
            "packages/a/node_modules/is-odd": is_odd,
            "packages/a/node_modules/kind-of": kind_of
        },
        "requires": true,
        "version": "1.0.0"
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
    let text = write_dev_flag_project(dir.path(), "3.0.1", json!({}));
    let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();

    for version in ["11.11.1", "11.21.3", "12.2.3"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["ci"]);
        let Eligibility::Eligible(plan) = &decision else {
            panic!("npm {version} ci: {decision:?}");
        };
        for loc in DEV_BY_NPM {
            let node = plan.nodes.iter().find(|n| n.path == loc).unwrap();
            assert!(
                node.dev && !node.optional && !node.peer,
                "npm {version}: {node:?}"
            );
        }
        let hidden =
            npm_reflink_core::hidden_lockfile::format_hidden_lockfile(&text, plan, &manifests)
                .unwrap();
        let hidden: serde_json::Value = serde_json::from_str(&hidden).unwrap();
        for loc in DEV_BY_NPM {
            assert_eq!(
                hidden["packages"][loc]["dev"],
                json!(true),
                "npm {version} {loc}"
            );
        }
        assert_eq!(
            hidden["packages"]["node_modules/is-number"].get("dev"),
            None
        );

        // `--omit=dev` leaves out what npm computes as `dev`, not what the lockfile records.
        let omitted = evaluate_extraneous_project(dir.path(), version, &["ci", "--omit=dev"]);
        let paths = planned_paths(&omitted);
        for loc in DEV_BY_NPM {
            assert!(
                !paths.contains(loc),
                "npm {version} --omit=dev installs {loc}"
            );
        }
        assert!(paths.contains("node_modules/is-number"));
    }

    // Before npm 11.11.1, `npm ci` keeps the lockfile's flags.
    for version in ["10.9.11", "11.11.0"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["ci", "--omit=dev"]);
        let Eligibility::Eligible(plan) = &decision else {
            panic!("npm {version} ci: {decision:?}");
        };
        for loc in DEV_BY_NPM {
            let node = plan.nodes.iter().find(|n| n.path == loc).unwrap();
            assert!(
                !node.dev,
                "npm {version} keeps the lockfile flags: {node:?}"
            );
        }
    }

    // Without npm's version, which flags `npm ci` uses is unknown.
    let decision = evaluate_dir(
        dir.path(),
        &["ci".to_owned()],
        Platform::new("linux", "x64", Some("glibc")),
        &empty_env(),
        None,
        Some(&no_npm_runtime()),
    );
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::DependencyFlags { ref path, .. })
                if path == DEV_BY_NPM[0]
        ),
        "{decision:?}"
    );
}

#[test]
fn npm_install_with_recomputed_flags_goes_to_the_post_resolve_fast_path() {
    let dir = TempDir::new().unwrap();
    write_dev_flag_project(dir.path(), "3.0.1", json!({}));
    let (_install, runtime) = npm_runtime_with_version("12.2.3");
    let platform = Platform::new("linux", "x64", Some("glibc"));
    let evaluated = evaluate_dir_with_integrity_dirs(
        dir.path(),
        None,
        &["install".to_owned()],
        platform.clone(),
        &empty_env(),
        None,
        Some(&runtime),
        &IntegrityDirs::default(),
    );
    assert!(
        matches!(
            evaluated.decision,
            Eligibility::Ineligible(IneligibleReason::DependencyFlags { .. })
        ),
        "{:?}",
        evaluated.decision
    );
    assert!(
        evaluated.resolvable,
        "npm install saves the flags npm computes"
    );

    // The tree Arborist resolved carries npm's own flags, which the Fast-Path takes as they are.
    let resolved = fs::read_to_string(dir.path().join("package-lock.json")).unwrap();
    let dirs = IntegrityDirs {
        resolved_lockfile: Some(std::sync::Arc::from(resolved.as_str())),
        ..IntegrityDirs::default()
    };
    let evaluated = evaluate_dir_with_integrity_dirs(
        dir.path(),
        None,
        &["install".to_owned()],
        platform,
        &empty_env(),
        None,
        Some(&runtime),
        &dirs,
    );
    assert!(
        matches!(evaluated.decision, Eligibility::Eligible(_)),
        "{:?}",
        evaluated.decision
    );
}

#[test]
fn an_invalid_workspace_edge_sends_the_install_to_npm() {
    // npm resolves `is-odd@^2.0.0` again for the workspace: what it places, and which duplicates
    // its `pruneDedupable` then removes, depends on the registry.
    let dir = TempDir::new().unwrap();
    write_dev_flag_project(dir.path(), "^2.0.0", json!({}));
    for version in ["10.9.11", "11.21.3", "12.2.3"] {
        let decision = evaluate_extraneous_project(dir.path(), version, &["ci"]);
        assert!(
            matches!(
                &decision,
                Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, detail })
                    if path == "packages/a" && detail.contains("`is-odd` (`^2.0.0`)")
            ),
            "npm {version}: {decision:?}"
        );
        // npm resolves the edge, then the Fast-Path installs the tree it resolved.
        let (_install, runtime) = npm_runtime_with_version(version);
        for argv in [&["ci"][..], &["ci", "--omit=dev"][..], &["install"][..]] {
            let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
            let evaluated = evaluate_dir_with_integrity_dirs(
                dir.path(),
                None,
                &argv,
                Platform::new("linux", "x64", Some("glibc")),
                &empty_env(),
                None,
                Some(&runtime),
                &IntegrityDirs::default(),
            );
            assert!(evaluated.resolvable, "npm {version} {argv:?}");
        }
    }

    // A root override that applies to the edge and gives it a spec the locked version satisfies
    // keeps it valid: unqualified, range-qualified, or an alias of the same package.
    for overrides in [
        json!({ "is-odd": "3.0.1" }),
        json!({ "is-odd@^2": "3.0.1" }),
        json!({ "is-odd": "npm:is-odd@^3.0.0" }),
    ] {
        let dir = TempDir::new().unwrap();
        write_dev_flag_project(dir.path(), "^2.0.0", json!({ "overrides": overrides }));
        let decision = evaluate_extraneous_project(dir.path(), "12.2.3", &["ci"]);
        assert!(
            matches!(decision, Eligibility::Eligible(_)),
            "{overrides}: {decision:?}"
        );
        // `npm install` saves the dependency flags npm computes for this lockfile, which a later
        // check reports; no edge goes back to the resolver.
        let decision = evaluate_extraneous_project(dir.path(), "12.2.3", &["install"]);
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::DependencyFlags { .. })
            ),
            "{overrides} install: {decision:?}"
        );
    }

    // An override for the same name that doesn't apply to the edge leaves it invalid: a range
    // that doesn't intersect `^2.0.0` (npm's Arborist marks the edge `INVALID`), or a rule nested
    // under a parent the edge doesn't leave from.
    for overrides in [
        json!({ "is-odd@^3": "3.0.1" }),
        json!({ "kind-of": { "is-odd": "3.0.1" } }),
    ] {
        let dir = TempDir::new().unwrap();
        write_dev_flag_project(dir.path(), "^2.0.0", json!({ "overrides": overrides }));
        let mut resolved: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("package-lock.json")).unwrap(),
        )
        .unwrap();
        let mut is_odd = registry_entry("is-odd", "2.0.0");
        is_odd["dev"] = serde_json::Value::Bool(true);
        resolved["packages"]["packages/a/node_modules/is-odd"] = is_odd;
        let resolved = resolved.to_string();
        for version in ["10.9.11", "11.21.3", "12.2.3"] {
            let (_install, runtime) = npm_runtime_with_version(version);
            for argv in [&["ci"][..], &["install"][..]] {
                let decision = evaluate_extraneous_project(dir.path(), version, argv);
                assert!(
                    matches!(
                        &decision,
                        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, detail })
                            if path == "packages/a" && detail.contains("`is-odd` (`^2.0.0`)")
                    ),
                    "{overrides} npm {version} {argv:?}: {decision:?}"
                );
                let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
                let evaluate = |dirs: &IntegrityDirs| {
                    evaluate_dir_with_integrity_dirs(
                        dir.path(),
                        None,
                        &argv,
                        Platform::new("linux", "x64", Some("glibc")),
                        &empty_env(),
                        None,
                        Some(&runtime),
                        dirs,
                    )
                };
                assert!(
                    evaluate(&IntegrityDirs::default()).resolvable,
                    "{overrides} npm {version} {argv:?}"
                );
                // The tree Arborist resolves keeps the Fast-Path.
                let evaluated = evaluate(&IntegrityDirs {
                    resolved_lockfile: Some(std::sync::Arc::from(resolved.as_str())),
                    ..IntegrityDirs::default()
                });
                assert!(
                    matches!(evaluated.decision, Eligibility::Eligible(_)),
                    "{overrides} npm {version} {argv:?} resolved: {:?}",
                    evaluated.decision
                );
            }
        }
    }
}

/// A transitive peer the lockfile locks outside its range (as `--legacy-peer-deps` writes it) goes
/// to npm's resolver for `npm ci` and `npm install` on every npm: npm fails with `ERESOLVE`, or
/// warns and keeps the tree, which the post-resolve Fast-Path then installs. So does a peer spec
/// npm reads loosely (`^02.0.0` is `^2.0.0` to npm), which npm-reflink can't check, even when the
/// locked version satisfies it. Under `legacy-peer-deps` npm loads no peer edges and the Fast-Path
/// takes it at once.
#[test]
fn an_invalid_transitive_peer_goes_to_npm_resolver() {
    for (peer_spec, lib_version) in [("^2.0.0", "1.0.0"), ("^02.0.0", "2.0.0")] {
        let dir = TempDir::new().unwrap();
        let deps = json!({ "lib": lib_version, "mid": "1.0.0" });
        fs::write(
            dir.path().join("package.json"),
            json!({ "name": "root", "version": "1.0.0", "dependencies": deps }).to_string(),
        )
        .unwrap();
        let mut mid = registry_entry("mid", "1.0.0");
        mid["dependencies"] = json!({ "host": "1.0.0" });
        let mut host = registry_entry("host", "1.0.0");
        host["peerDependencies"] = json!({ "lib": peer_spec });
        let lock = json!({
            "lockfileVersion": 3,
            "name": "root",
            "packages": {
                "": { "name": "root", "version": "1.0.0", "dependencies": deps },
                "node_modules/host": host,
                "node_modules/lib": registry_entry("lib", lib_version),
                "node_modules/mid": mid
            },
            "requires": true,
            "version": "1.0.0"
        })
        .to_string();
        fs::write(dir.path().join("package-lock.json"), &lock).unwrap();
        let edge = format!("`lib` (`{peer_spec}`)");
        for version in ["10.9.11", "11.21.3", "12.2.3"] {
            let (_install, runtime) = npm_runtime_with_version(version);
            let evaluate = |argv: &[&str], resolved: Option<&str>| {
                let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
                evaluate_dir_with_integrity_dirs(
                    dir.path(),
                    None,
                    &argv,
                    Platform::new("linux", "x64", Some("glibc")),
                    &empty_env(),
                    None,
                    Some(&runtime),
                    &IntegrityDirs {
                        resolved_lockfile: resolved.map(std::sync::Arc::from),
                        ..IntegrityDirs::default()
                    },
                )
            };
            for command in ["ci", "install"] {
                let what = format!("npm {version} {command} {peer_spec}");
                let evaluated = evaluate(&[command], None);
                assert!(
                    matches!(
                        &evaluated.decision,
                        Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, detail })
                            if path == "node_modules/host" && detail.contains(&edge)
                    ),
                    "{what}: {:?}",
                    evaluated.decision
                );
                assert!(evaluated.resolvable, "{what}");
                // The tree npm keeps after it resolves the peer.
                let resolved = evaluate(&[command], Some(&lock));
                assert!(
                    matches!(resolved.decision, Eligibility::Eligible(_)),
                    "{what} resolved: {:?}",
                    resolved.decision
                );
                assert!(!resolved.resolvable);
                let legacy = evaluate(&[command, "--legacy-peer-deps"], None);
                assert!(
                    matches!(legacy.decision, Eligibility::Eligible(_)),
                    "{what} --legacy-peer-deps: {:?}",
                    legacy.decision
                );
            }
        }
    }
}

#[test]
fn an_invalid_optional_peer_of_the_root_is_a_problem_unless_npm_ci_skips_it() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"root","version":"1.0.0","dependencies":{"kind-of":"6.0.3"},"peerDependencies":{"is-number":"^6.0.0"},"peerDependenciesMeta":{"is-number":{"optional":true}}}"#,
    )
    .unwrap();
    // `kind-of` keeps the `is-number` the optional peer doesn't accept.
    let mut kind_of = registry_entry("kind-of", "6.0.3");
    kind_of["dependencies"] = json!({ "is-number": "^7.0.0" });
    let lock = json!({
        "lockfileVersion": 3,
        "name": "root",
        "packages": {
            "": {
                "name": "root",
                "version": "1.0.0",
                "dependencies": { "kind-of": "6.0.3" },
                "peerDependencies": { "is-number": "^6.0.0" },
                "peerDependenciesMeta": { "is-number": { "optional": true } }
            },
            "node_modules/is-number": registry_entry("is-number", "7.0.0"),
            "node_modules/kind-of": kind_of
        },
        "requires": true,
        "version": "1.0.0"
    });
    fs::write(dir.path().join("package-lock.json"), lock.to_string()).unwrap();
    let raw = fs::read_to_string(dir.path().join("package-lock.json")).unwrap();
    let lockfile = Lockfile::parse(&raw).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
    let platform = Platform::new("linux", "x64", Some("glibc"));
    let evaluate = |skips: bool, command: &str| {
        let config = NpmConfig::new(platform.clone())
            .with_npm_version("11.21.3")
            .with_ci_prunes_extraneous(true)
            .with_ci_skips_invalid_peer_optional(skips);
        Eligibility::evaluate_for_platform(command, &[], &config, &platform, &lockfile, &manifests)
    };
    assert!(matches!(evaluate(true, "ci"), Eligibility::Eligible(_)));
    for (skips, command) in [(false, "ci"), (true, "install")] {
        let decision = evaluate(skips, command);
        assert!(
            matches!(
                &decision,
                Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, .. })
                    if path.is_empty()
            ),
            "{command} skips={skips}: {decision:?}"
        );
    }
}

/// The lockfile `npm install --package-lock-only` (npm 12.2.3) writes for a root that depends on
/// `file:vendor/code`, whose only `devDependencies` entry is `extra: file:../extra`.
const DEV_LINK_LOCK: &str = r#"{
  "name": "root",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "root",
      "version": "1.0.0",
      "dependencies": {
        "@demo/code": "file:vendor/code"
      }
    },
    "node_modules/@demo/code": {
      "resolved": "vendor/code",
      "link": true
    },
    "node_modules/extra": {
      "resolved": "vendor/extra",
      "link": true
    },
    "vendor/code": {
      "name": "@demo/code",
      "version": "0.1.0",
      "devDependencies": {
        "extra": "file:../extra"
      }
    },
    "vendor/extra": {
      "version": "2.0.0",
      "dev": true,
      "bin": {
        "extra": "cli.js"
      }
    }
  }
}
"#;

/// The Hidden Lockfile npm 12.2.3 writes for [`DEV_LINK_LOCK`], without and with `--omit=dev`.
const DEV_LINK_HIDDEN: [&str; 2] = [
    r#"{
  "name": "root",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "node_modules/@demo/code": {
      "resolved": "vendor/code",
      "link": true
    },
    "node_modules/extra": {
      "resolved": "vendor/extra",
      "link": true
    },
    "vendor/code": {
      "name": "@demo/code",
      "version": "0.1.0",
      "devDependencies": {
        "extra": "file:../extra"
      }
    },
    "vendor/extra": {
      "version": "2.0.0",
      "dev": true,
      "bin": {
        "extra": "cli.js"
      }
    }
  }
}"#,
    r#"{
  "name": "root",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "node_modules/@demo/code": {
      "resolved": "vendor/code",
      "link": true
    },
    "vendor/code": {
      "name": "@demo/code",
      "version": "0.1.0",
      "devDependencies": {
        "extra": "file:../extra"
      }
    },
    "vendor/extra": {
      "version": "2.0.0",
      "dev": true,
      "bin": {
        "extra": "cli.js"
      }
    }
  }
}"#,
];

/// Arborist loads the `devDependencies` of every link target outside `node_modules` (`isTop`),
/// not only of the root and workspaces. `vendor/code` reaches the link `node_modules/extra` only
/// through one, so without that edge the link had no incoming spec and the install fell back.
#[test]
fn a_link_target_outside_node_modules_loads_its_dev_dependencies() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("vendor/code")).unwrap();
    fs::create_dir_all(root.join("vendor/extra")).unwrap();
    let root_manifest = json!({"name": "root", "version": "1.0.0", "dependencies": {"@demo/code": "file:vendor/code"}});
    fs::write(root.join("package.json"), root_manifest.to_string()).unwrap();
    fs::write(
        root.join("vendor/code/package.json"),
        r#"{"name":"@demo/code","version":"0.1.0","devDependencies":{"extra":"file:../extra"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("vendor/extra/package.json"),
        r#"{"name":"extra","version":"2.0.0","bin":{"extra":"cli.js"}}"#,
    )
    .unwrap();
    fs::write(root.join("vendor/extra/cli.js"), "#!/usr/bin/env node\n").unwrap();
    fs::write(root.join("package-lock.json"), DEV_LINK_LOCK).unwrap();
    let manifests = ProjectManifests::load_from_dir(root).unwrap();
    let link = |plan: &npm_reflink_core::eligibility::Plan, path: &str| {
        let node = plan.nodes.iter().find(|n| n.path == path);
        node.map(|n| match &n.kind {
            PlannedNodeKind::Link { link_target } => (link_target.clone(), n.dev),
            other => panic!("{path}: {other:?}"),
        })
    };
    let hidden = |plan: &npm_reflink_core::eligibility::Plan| -> String {
        npm_reflink_core::hidden_lockfile::format_hidden_lockfile(DEV_LINK_LOCK, plan, &manifests)
            .unwrap()
    };

    for version in ["10.9.4", "12.2.3"] {
        for cmd in ["ci", "install"] {
            let decision = evaluate_extraneous_project(root, version, &[cmd]);
            let Eligibility::Eligible(plan) = &decision else {
                panic!("npm {version} {cmd}: {decision:?}");
            };
            assert_eq!(
                link(plan, "node_modules/@demo/code"),
                Some(("vendor/code".to_owned(), false))
            );
            assert_eq!(
                link(plan, "node_modules/extra"),
                Some(("vendor/extra".to_owned(), true))
            );
            let extra = plan
                .nodes
                .iter()
                .find(|n| n.path == "node_modules/extra")
                .unwrap();
            assert_eq!(extra.bins.get("extra").map(String::as_str), Some("cli.js"));
            assert_eq!(
                hidden(plan).trim_end(),
                DEV_LINK_HIDDEN[0],
                "npm {version} {cmd}"
            );
        }

        let decision = evaluate_extraneous_project(root, version, &["ci", "--omit=dev"]);
        let Eligibility::Eligible(plan) = &decision else {
            panic!("npm {version} ci --omit=dev: {decision:?}");
        };
        assert!(link(plan, "node_modules/@demo/code").is_some());
        assert_eq!(link(plan, "node_modules/extra"), None);
        assert!(plan.omitted.contains("node_modules/extra"));
        assert_eq!(hidden(plan).trim_end(), DEV_LINK_HIDDEN[1], "npm {version}");
    }

    // The target gets no root privileges: under `allow-directory=root` its directory edge still
    // falls back, as for a target without `devDependencies`.
    fs::write(root.join(".npmrc"), "allow-directory=root\n").unwrap();
    let decision = evaluate_extraneous_project(root, "12.2.3", &["ci"]);
    assert!(
        matches!(
            &decision,
            Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { key, path, .. })
                if key == "allow-directory" && path.as_deref() == Some("node_modules/extra")
        ),
        "{decision:?}"
    );
    fs::remove_file(root.join(".npmrc")).unwrap();

    // A registry package in `node_modules` is no top node: a `devDependencies` entry nothing
    // resolves stays out of the graph instead of failing the install.
    let mut lock: serde_json::Value = serde_json::from_str(DEV_LINK_LOCK).unwrap();
    lock["packages"][""]["dependencies"]["reg"] = json!("1.0.0");
    let mut reg = registry_entry("reg", "1.0.0");
    reg["devDependencies"] = json!({"ghost": "1.0.0"});
    lock["packages"]["node_modules/reg"] = reg;
    fs::write(
        root.join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    let mut with_reg = root_manifest;
    with_reg["dependencies"]["reg"] = json!("1.0.0");
    fs::write(root.join("package.json"), with_reg.to_string()).unwrap();
    let decision = evaluate_extraneous_project(root, "12.2.3", &["ci"]);
    assert!(matches!(decision, Eligibility::Eligible(_)), "{decision:?}");
}

/// npm writes the root and workspace lockfile entries from each `package.json` on disk
/// (`loadVirtual` reloads them, `Shrinkwrap.metaFromNode` normalizes their fields). `npm ci` and
/// `npm install` record a changed workspace `license`, `funding` or `engines` in the Hidden
/// Lockfile, and `npm install` saves them and the root's in `package-lock.json`. Forms npm
/// normalizes to the lockfile's change neither file, and a normalization the Fast-Path doesn't
/// model falls back only once the metadata differs.
#[test]
fn root_and_workspace_metadata_come_from_package_json() {
    const LOCK: &str = r#"{
  "name": "meta-app",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "meta-app",
      "version": "1.0.0",
      "workspaces": [
        "packages/*"
      ]
    },
    "node_modules/workspace-a": {
      "resolved": "packages/a",
      "link": true
    },
    "packages/a": {
      "name": "workspace-a",
      "version": "1.0.0",
      "license": "MIT",
      "funding": {
        "url": "https://f.example"
      }
    }
  }
}
"#;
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
    let eligible = |argv: &[&str]| match evaluate_extraneous_project(dir.path(), "11.21.3", argv) {
        Eligibility::Eligible(plan) => plan,
        other => panic!("{argv:?}: expected eligible, got {other:?}"),
    };
    let hidden_entry = |plan: &npm_reflink_core::eligibility::Plan| {
        let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
        let text =
            npm_reflink_core::hidden_lockfile::format_hidden_lockfile(LOCK, plan, &manifests)
                .unwrap();
        let hidden: serde_json::Value = serde_json::from_str(&text).unwrap();
        hidden["packages"]["packages/a"].clone()
    };
    let lock_entry = json!({
        "name": "workspace-a",
        "version": "1.0.0",
        "license": "MIT",
        "funding": { "url": "https://f.example" }
    });

    // 1. A `license` object with a `type` and a `funding` string are the lockfile's forms.
    write(
        "",
        r#","license":{"type":"MIT","url":"https://l.example"},"funding":"https://f.example""#,
    );
    for argv in [&["ci"][..], &["install"]] {
        let plan = eligible(argv);
        assert_eq!(hidden_entry(&plan), lock_entry, "{argv:?}");
        assert_eq!(plan.lockfile_save, None, "{argv:?}");
        assert_eq!(plan.noop_lockfile_save, None, "{argv:?}");
    }

    // 2. A changed `license`, a removed `funding` and new `engines` go into both lockfiles, with
    //    a new root `license`, as npm writes them. Every other byte stays.
    write(
        r#","license":"MIT""#,
        r#","license":"ISC","engines":{"node":">=18"}"#,
    );
    let new_entry = json!({
        "name": "workspace-a",
        "version": "1.0.0",
        "license": "ISC",
        "engines": { "node": ">=18" }
    });
    let plan = eligible(&["ci"]);
    assert_eq!(hidden_entry(&plan), new_entry);
    assert_eq!(
        plan.lockfile_save, None,
        "`npm ci` never saves the lockfile"
    );
    let plan = eligible(&["install"]);
    assert_eq!(hidden_entry(&plan), new_entry);
    let saved = LOCK
        .replace(
            "      \"version\": \"1.0.0\",\n      \"workspaces\"",
            "      \"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n      \"workspaces\"",
        )
        .replace(
            "      \"license\": \"MIT\",\n      \"funding\": {\n        \"url\": \"https://f.example\"\n      }\n",
            "      \"license\": \"ISC\",\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n",
        );
    assert_ne!(saved, LOCK);
    for save in [&plan.noop_lockfile_save, &plan.lockfile_save] {
        let save = save
            .as_deref()
            .expect("`npm install` saves the new entries");
        assert_eq!(save.file, "package-lock.json");
        assert_eq!(save.contents, saved);
    }
    // `--no-save` keeps `package-lock.json` but not the Hidden Lockfile's stale entry.
    let plan = eligible(&["install", "--no-save"]);
    assert_eq!(hidden_entry(&plan), new_entry);
    assert_eq!(plan.lockfile_save, None);
    assert_eq!(plan.noop_lockfile_save, None);

    // 3. `directories.bin` without `bin` expands into a `bin` from the files on disk, which both
    //    lockfiles get: npm 10 to 11.6.0 (`read-package-json-fast`) list the files, and npm 11.6.1
    //    and later (`binDir`, `glob('**')`) list directories too. Neither lists dot entries.
    let bin = dir.path().join("packages/a/bin");
    fs::create_dir_all(bin.join("sub")).unwrap();
    fs::create_dir_all(bin.join(".cache")).unwrap();
    // Each key is the file name as listed. The `binDir` step rewrites `\` and `:` in the target
    // (`secureAndUnixifyPath`), which `read-package-json-fast` keeps.
    for file in [
        "tool.js",
        "sub/deep.js",
        "a:b",
        "sub/x:.",
        ".hidden",
        ".cache/x.js",
    ] {
        fs::write(bin.join(file), "").unwrap();
    }
    let dirs = r#","directories":{"bin":"./bin"},"funding":{"url":"https://f.example"}"#;
    write("", &format!(r#","license":"MIT"{dirs}"#));
    let mut walked = lock_entry.clone();
    walked["bin"] = json!({
        "a:b": "bin/a:b",
        "x:.": "bin/sub/x:.",
        "tool.js": "bin/tool.js",
        "deep.js": "bin/sub/deep.js"
    });
    for npm in ["10.9.4", "11.6.0"] {
        for argv in [&["ci"][..], &["install"]] {
            let Eligibility::Eligible(plan) = evaluate_extraneous_project(dir.path(), npm, argv)
            else {
                panic!("{npm} {argv:?}: expected eligible");
            };
            assert_eq!(hidden_entry(&plan), walked, "{npm} {argv:?}");
            assert_eq!(
                plan.lockfile_save.is_some(),
                argv == ["install"],
                "{npm} {argv:?}"
            );
        }
    }
    let mut bin_entry = lock_entry.clone();
    bin_entry["bin"] = json!({
        "a:b": "bin/a/b",
        "x:.": "bin/sub/x",
        "tool.js": "bin/tool.js",
        "sub": "bin/sub",
        "deep.js": "bin/sub/deep.js"
    });
    assert_eq!(hidden_entry(&eligible(&["ci"])), bin_entry);
    let plan = eligible(&["install"]);
    assert_eq!(hidden_entry(&plan), bin_entry);
    let saved = plan
        .lockfile_save
        .as_deref()
        .expect("`npm install` saves the expanded `bin`")
        .contents
        .clone();
    assert!(
        saved.contains(
            "      \"bin\": {\n        \"a:b\": \"bin/a/b\",\n        \"deep.js\": \"bin/sub/deep.js\",\n        \"sub\": \"bin/sub\",\n        \"tool.js\": \"bin/tool.js\",\n        \"x:.\": \"bin/sub/x\"\n      },\n"
        ),
        "{saved}"
    );
    write("", &format!(r#","license":"ISC"{dirs}"#));
    bin_entry["license"] = json!("ISC");
    assert_eq!(hidden_entry(&eligible(&["ci"])), bin_entry);

    // Two paths with one file name, where the last one glob lists wins, aren't modeled: the
    // lockfile entry stays while the metadata npm copies agrees, and a change falls back.
    let unmodeled = |npm: &str| {
        for argv in [&["ci"][..], &["install"]] {
            let decision = evaluate_extraneous_project(dir.path(), npm, argv);
            assert!(
                matches!(
                    decision,
                    Eligibility::Ineligible(IneligibleReason::TopEntryRewrite { ref path, .. })
                        if path == "packages/a"
                ),
                "{npm} {argv:?}: {decision:?}"
            );
        }
    };
    fs::write(bin.join("sub/tool.js"), "").unwrap();
    unmodeled("11.21.3");
    unmodeled("10.9.4");
}

/// npm leaves `name` out of a workspace entry when it is the scope-aware folder name
/// (`@npmcli/name-from-folder`): `@org/foo` at `packages/@org/foo`. An unchanged scoped
/// workspace keeps both lockfiles as they are, and one whose name differs from its folder keeps
/// its `name`.
#[test]
fn scoped_workspace_folder_names_its_entry() {
    let lock = |pkg_name: &str, name: Option<&str>| {
        let mut entry = json!({ "version": "1.0.0", "license": "MIT" });
        if let Some(name) = name {
            entry["name"] = json!(name);
        }
        let mut lock = json!({
            "name": "scoped-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "scoped-app", "version": "1.0.0", "workspaces": ["packages/@org/*"] },
                "packages/@org/foo": entry
            }
        });
        lock["packages"][format!("node_modules/{pkg_name}")] =
            json!({ "resolved": "packages/@org/foo", "link": true });
        format!("{}\n", serde_json::to_string_pretty(&lock).unwrap())
    };
    let dir = TempDir::new().unwrap();
    let ws = dir.path().join("packages/@org/foo");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"scoped-app","version":"1.0.0","workspaces":["packages/@org/*"]}"#,
    )
    .unwrap();
    for (pkg_name, lock_name) in [("@org/foo", None), ("@other/foo", Some("@other/foo"))] {
        let lock_raw = lock(pkg_name, lock_name);
        fs::write(dir.path().join("package-lock.json"), &lock_raw).unwrap();
        fs::write(
            ws.join("package.json"),
            format!(r#"{{"name":"{pkg_name}","version":"1.0.0","license":"MIT"}}"#),
        )
        .unwrap();
        let expected: serde_json::Value = serde_json::from_str(&lock_raw).unwrap();
        for argv in [&["ci"][..], &["install"]] {
            let Eligibility::Eligible(plan) =
                evaluate_extraneous_project(dir.path(), "11.21.3", argv)
            else {
                panic!("{pkg_name} {argv:?}: expected eligible");
            };
            let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
            let hidden: serde_json::Value = serde_json::from_str(
                &npm_reflink_core::hidden_lockfile::format_hidden_lockfile(
                    &lock_raw, &plan, &manifests,
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                hidden["packages"]["packages/@org/foo"], expected["packages"]["packages/@org/foo"],
                "{pkg_name} {argv:?}"
            );
            assert_eq!(plan.lockfile_save, None, "{pkg_name} {argv:?}");
            assert_eq!(plan.noop_lockfile_save, None, "{pkg_name} {argv:?}");
        }
    }
}

/// npm links a workspace's bins from its lockfile entry (the Link's `package`), and only when the
/// workspace's `package.json` declares a `bin` as the active npm loads it (`rebuild.js` checks
/// `node.target.package.bin`). The Hidden Lockfile entry still comes from `package.json`.
#[test]
fn workspace_bins_link_from_the_lockfile_entry() {
    // (folder, lockfile `bin`, `package.json` after the lock)
    let workspaces: [(&str, serde_json::Value, serde_json::Value); 6] = [
        (
            "a",
            json!({ "wa": "cli.js" }),
            json!({ "name": "workspace-a", "version": "1.0.0", "bin": "./cli.js" }),
        ),
        (
            "b",
            json!({ "wb": "cli.js" }),
            json!({ "name": "workspace-b", "version": "1.0.0" }),
        ),
        (
            "c",
            serde_json::Value::Null,
            json!({ "name": "workspace-c", "version": "1.0.0", "bin": { "wc": "cli.js" } }),
        ),
        (
            "@org/d",
            json!({ "d-old": "cli.js" }),
            json!({ "name": "@org/d", "version": "1.0.0", "bin": { "d-new": "other.js" } }),
        ),
        (
            "e",
            json!({ "we": "cli.js" }),
            json!({ "name": "workspace-e", "version": "1.0.0", "directories": { "bin": "bin" } }),
        ),
        // npm 10 removes the empty `bin` before it expands `directories.bin`; npm 11.6.1 and
        // later expand only when the raw `bin` is falsy.
        (
            "h",
            json!({ "wh": "cli.js" }),
            json!({ "name": "workspace-h", "version": "1.0.0", "bin": {}, "directories": { "bin": "bin" } }),
        ),
    ];
    let dir = TempDir::new().unwrap();
    let mut packages = serde_json::Map::new();
    let folders: Vec<String> = workspaces
        .iter()
        .map(|(folder, ..)| format!("packages/{folder}"))
        .collect();
    packages.insert(
        String::new(),
        json!({ "name": "bin-app", "version": "1.0.0", "workspaces": folders }),
    );
    for (folder, lock_bin, manifest) in &workspaces {
        let loc = format!("packages/{folder}");
        let name = manifest["name"].as_str().unwrap();
        let mut entry = json!({ "version": "1.0.0" });
        if name != *folder {
            entry["name"] = json!(name);
        }
        if !lock_bin.is_null() {
            entry["bin"] = lock_bin.clone();
        }
        packages.insert(loc.clone(), entry);
        packages.insert(
            format!("node_modules/{name}"),
            json!({ "resolved": loc, "link": true }),
        );
        let ws = dir.path().join(&loc);
        fs::create_dir_all(ws.join("bin")).unwrap();
        for file in ["cli.js", "other.js", "bin/tool.js"] {
            fs::write(ws.join(file), "#!/usr/bin/env node\n").unwrap();
        }
        fs::write(ws.join("package.json"), manifest.to_string()).unwrap();
    }
    let lock_raw = format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({
            "name": "bin-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages
        }))
        .unwrap()
    );
    fs::write(dir.path().join("package-lock.json"), &lock_raw).unwrap();
    fs::write(
        dir.path().join("package.json"),
        json!({ "name": "bin-app", "version": "1.0.0", "workspaces": folders }).to_string(),
    )
    .unwrap();

    for (npm, h_links, h_hidden) in [
        ("10.9.11", true, json!({ "tool.js": "bin/tool.js" })),
        ("11.21.3", false, serde_json::Value::Null),
    ] {
        let Eligibility::Eligible(plan) = evaluate_extraneous_project(dir.path(), npm, &["ci"])
        else {
            panic!("npm {npm}: expected eligible");
        };
        let links: BTreeMap<String, String> = npm_reflink_core::bin_links::plan_bin_links(&plan)
            .unwrap()
            .into_iter()
            .map(|bin| (bin.link_rel_path, bin.symlink_target))
            .collect();
        let mut expected = BTreeMap::from([
            ("node_modules/.bin/wa", "../workspace-a/cli.js"),
            ("node_modules/.bin/d-old", "../@org/d/cli.js"),
            ("node_modules/.bin/we", "../workspace-e/cli.js"),
        ]);
        if h_links {
            expected.insert("node_modules/.bin/wh", "../workspace-h/cli.js");
        }
        let expected: BTreeMap<String, String> = expected
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        assert_eq!(links, expected, "npm {npm}");

        // The Hidden Lockfile writes each entry from `package.json`.
        let manifests = ProjectManifests::load_from_dir(dir.path()).unwrap();
        let hidden: serde_json::Value = serde_json::from_str(
            &npm_reflink_core::hidden_lockfile::format_hidden_lockfile(
                &lock_raw, &plan, &manifests,
            )
            .unwrap(),
        )
        .unwrap();
        let bin = |loc: &str| hidden["packages"][loc]["bin"].clone();
        assert_eq!(
            bin("packages/a"),
            json!({ "workspace-a": "cli.js" }),
            "npm {npm}"
        );
        assert_eq!(bin("packages/b"), serde_json::Value::Null, "npm {npm}");
        assert_eq!(bin("packages/c"), json!({ "wc": "cli.js" }), "npm {npm}");
        assert_eq!(
            bin("packages/@org/d"),
            json!({ "d-new": "other.js" }),
            "npm {npm}"
        );
        assert_eq!(
            bin("packages/e"),
            json!({ "tool.js": "bin/tool.js" }),
            "npm {npm}"
        );
        assert_eq!(bin("packages/h"), h_hidden, "npm {npm}");
    }

    // npm 11.6.1 and later fail to load a `directories.bin` that isn't a string, so the
    // Fast-Path leaves it to npm. npm 10 skips it.
    let ws = dir.path().join("packages/h");
    fs::write(
        ws.join("package.json"),
        r#"{"name":"workspace-h","version":"1.0.0","directories":{"bin":5}}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_extraneous_project(dir.path(), "10.9.11", &["ci"]),
        Eligibility::Eligible(_)
    ));
    match evaluate_extraneous_project(dir.path(), "11.21.3", &["ci"]) {
        Eligibility::Ineligible(IneligibleReason::TopEntryRewrite { path, .. }) => {
            assert_eq!(path, "packages/h");
        }
        other => panic!("expected a fallback for `packages/h`, got {other:?}"),
    }
}
