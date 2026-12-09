//! Extract Hook end-to-end tests: real npm with `hook.cjs`, a local packument registry, and an
//! isolated Package Store.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::*;
use serde_json::{Value, json};

#[cfg(test)]
struct FixturePkg {
    name: &'static str,
    version: &'static str,
    manifest: Value,
    /// Fields that differ in the registry's version metadata (for example, a `bin` map the
    /// registry expanded from `directories.bin` at publish time).
    registry_overrides: Value,
    files: Vec<(&'static str, &'static [u8], u32)>,
}

#[cfg(test)]
fn fixture_packages() -> Vec<FixturePkg> {
    vec![
        FixturePkg {
            name: "fresh-dep",
            version: "1.0.0",
            manifest: json!({"bin": {"fresh-dep": "bin/cli.js"}}),
            // Not executable in the tarball: npm's `bin-links` `chmod`s it after extraction.
            registry_overrides: json!({}),
            files: vec![
                ("index.js", b"module.exports = 'dep';\n", 0o644),
                (
                    "bin/cli.js",
                    b"#!/usr/bin/env node\nconsole.log('dep');\n",
                    0o644,
                ),
            ],
        },
        FixturePkg {
            name: "fresh-pkg",
            version: "1.0.0",
            manifest: json!({"dependencies": {"fresh-dep": "^1.0.0"}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'v1.0';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-pkg",
            version: "1.1.0",
            manifest: json!({"dependencies": {"fresh-dep": "^1.0.0"}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'v1.1';\n", 0o644)],
        },
        FixturePkg {
            name: "@fresh/scoped",
            version: "1.0.0",
            manifest: json!({}),
            registry_overrides: json!({}),
            files: vec![("lib/index.js", b"module.exports = 'scoped';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-scripted",
            version: "1.0.0",
            manifest: json!({"scripts": {"postinstall": "node -e \"require('fs').writeFileSync('built.txt', 'ok')\""}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'scripted';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-arraybin",
            version: "1.0.0",
            // npm normalizes array-form bins to `{ basename: target }` and `chmod`s the target.
            manifest: json!({"bin": ["./bin/array-cli.js"]}),
            registry_overrides: json!({}),
            files: vec![(
                "bin/array-cli.js",
                b"#!/usr/bin/env node\nconsole.log('array');\n",
                0o644,
            )],
        },
        FixturePkg {
            name: "fresh-bindir",
            version: "1.0.0",
            // A falsy `bin` still lets npm expand `directories.bin` and `chmod` its files.
            manifest: json!({"bin": null, "directories": {"bin": "./tools"}}),
            registry_overrides: json!({"bin": {"bindir-tool": "tools/bindir-tool"}}),
            files: vec![(
                "tools/bindir-tool",
                b"#!/usr/bin/env node\nconsole.log('bindir');\n",
                0o644,
            )],
        },
        FixturePkg {
            name: "fresh-modes",
            version: "1.0.0",
            manifest: json!({}),
            registry_overrides: json!({}),
            files: vec![
                ("lib/index.js", b"module.exports = 'modes';\n", 0o644),
                ("scripts/run.sh", b"#!/bin/sh\necho run\n", 0o755),
                // Not a bin, executable only by its owner: npm keeps each class's execute bit.
                ("scripts/owner.sh", b"#!/bin/sh\necho owner\n", 0o744),
            ],
        },
        FixturePkg {
            name: "fresh-bundled",
            version: "1.0.0",
            // Arborist rebuilds the bundled package too, `chmod`ing its bin in place.
            manifest: json!({
                "dependencies": {"inner-cli": "1.0.0"},
                "bundleDependencies": ["inner-cli"],
            }),
            registry_overrides: json!({}),
            files: vec![
                ("index.js", b"module.exports = 'bundled';\n", 0o644),
                (
                    "node_modules/inner-cli/package.json",
                    br#"{"name":"inner-cli","version":"1.0.0","bin":{"inner-cli":"cli.js"}}"#,
                    0o644,
                ),
                (
                    "node_modules/inner-cli/cli.js",
                    b"#!/usr/bin/env node\nconsole.log('inner');\n",
                    0o644,
                ),
            ],
        },
    ]
}

/// Serves packuments and tarballs for [`fixture_packages`], so npm resolves new packages itself.
/// The manifest, tarball, and integrity the fixture registry serves for `pkg`.
#[cfg(test)]
fn fixture_tarball(pkg: &FixturePkg) -> (Value, Vec<u8>, npm_reflink_core::store::Integrity) {
    let mut manifest = pkg.manifest.clone();
    manifest["name"] = json!(pkg.name);
    manifest["version"] = json!(pkg.version);
    manifest["license"] = json!("MIT");
    let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
    let mut files: Vec<(&str, &[u8], u32)> = vec![("package.json", &package_json, 0o644)];
    files.extend(pkg.files.iter().copied());
    let (tgz, integrity) = build_tgz(&files);
    (manifest, tgz, integrity)
}

/// Whether the Store Entry `entry`, named by the hex digest `hex`, is a Built Store Entry: its
/// `package.json` names a fixture registry package whose tarball has another digest.
#[cfg(test)]
fn is_built_entry(entry: &Path, hex: &str) -> bool {
    let Some(pkg) = fs::read(entry.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    else {
        return false;
    };
    fixture_packages().iter().any(|fixture| {
        pkg["name"] == fixture.name
            && pkg["version"] == fixture.version
            && fixture_tarball(fixture).2.hex() != hex
    })
}

/// The Store Entries of `store` as `(hex name, path)`.
#[cfg(test)]
fn store_entries(store: &Path) -> Vec<(String, PathBuf)> {
    let mut entries = Vec::new();
    for dir_rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards {
            let shard = shard.unwrap();
            let prefix = shard.file_name().to_string_lossy().into_owned();
            if prefix.starts_with('.') {
                continue;
            }
            for entry in fs::read_dir(shard.path()).unwrap() {
                let entry = entry.unwrap();
                let rest = entry.file_name().to_string_lossy().into_owned();
                if !rest.starts_with('.') {
                    entries.push((format!("{prefix}{rest}"), entry.path()));
                }
            }
        }
    }
    entries
}

#[cfg(test)]
fn start_packument_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
        for pkg in fixture_packages() {
            let (mut manifest, tgz, integrity) = fixture_tarball(&pkg);

            let basename = pkg.name.rsplit('/').next().unwrap();
            let tarball_path = format!("/{}/-/{basename}-{}.tgz", pkg.name, pkg.version);
            manifest["dist"] = json!({
                "tarball": format!("{base}{tarball_path}"),
                "integrity": integrity.to_sri(),
            });
            if manifest.get("scripts").is_some() {
                manifest["hasInstallScript"] = json!(true);
            }
            routes.insert(tarball_path, tgz);
            if let Value::Object(overrides) = &pkg.registry_overrides {
                for (key, value) in overrides {
                    manifest[key] = value.clone();
                }
            }

            let packument = packuments
                .entry(pkg.name)
                .or_insert_with(|| json!({"name": pkg.name, "dist-tags": {}, "versions": {}}));
            packument["versions"][pkg.version] = manifest;
            packument["dist-tags"]["latest"] = json!(pkg.version);
        }
        for (name, packument) in packuments {
            routes.insert(
                format!("/{}", name.replace('/', "%2f")),
                serde_json::to_vec(&packument).unwrap(),
            );
        }
        routes
    })
}

#[cfg(test)]
struct Harness {
    tmp: tempfile::TempDir,
    registry: LocalTarballRegistry,
    hook: PathBuf,
    store: PathBuf,
}

#[cfg(test)]
impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let registry = start_packument_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let store = tmp.path().join("store");
        Self {
            tmp,
            registry,
            hook,
            store,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    /// Creates an empty project pointing at the fixture registry.
    fn project(&self, name: &str, npmrc_extra: &str) -> PathBuf {
        let dir = self.path(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{npmrc_extra}", self.registry.url("")),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            "{\n  \"name\": \"extract-fixture\",\n  \"version\": \"1.0.0\"\n}\n",
        )
        .unwrap();
        dir
    }

    /// Runs hooked npm with debug logging and its own npm cache, so hits can only come from the
    /// Package Store.
    fn hooked(&self, project: &Path, args: &[&str]) -> Output {
        self.hooked_with(project, args, &[])
    }

    fn hooked_with(&self, project: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let cache = project.with_extension("cache");
        let mut cmd = hooked_npm_cmd(
            project,
            self.tmp.path(),
            &cache,
            &self.store,
            &self.hook,
            true,
        );
        // These tests cover the Extract Hook's own misses and Ingestion; Resolution Prefetch,
        // which would download the tarballs first, has `resolution_prefetch_e2e`.
        cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0").args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        let out = cmd.output().unwrap();
        assert_success("hooked npm", args, &out);
        out
    }

    fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let cache = project.with_extension("cache");
        let out = isolated_npm_cmd(project, self.tmp.path(), &cache)
            .args(args)
            .output()
            .unwrap();
        assert_success("vanilla npm", args, &out);
        out
    }

    /// Like [`Self::hooked`] and [`Self::vanilla`], but npm runs under the process umask
    /// `umask`, set only in the child.
    #[cfg(unix)]
    fn under_umask(&self, project: &Path, args: &[&str], umask: &str, hooked: bool) -> Output {
        let cache = project.with_extension("cache");
        let cmd = if hooked {
            let mut cmd = hooked_npm_cmd(
                project,
                self.tmp.path(),
                &cache,
                &self.store,
                &self.hook,
                true,
            );
            cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
            cmd
        } else {
            isolated_npm_cmd(project, self.tmp.path(), &cache)
        };
        let out = under_umask(&cmd, umask).args(args).output().unwrap();
        assert_success(
            if hooked { "hooked npm" } else { "vanilla npm" },
            args,
            &out,
        );
        out
    }

    /// Store Entries other than Built Store Entries, each counted once.
    fn store_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| !is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    /// Built Store Entries, each counted once.
    fn built_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
}

#[cfg(test)]
fn assert_success(label: &str, args: &[&str], out: &Output) {
    assert!(
        out.status.success(),
        "{label} {args:?} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(test)]
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[cfg(test)]
fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// Asserts `actual` matches the vanilla project: same `node_modules` tree (contents, modes,
/// symlinks) and byte-identical `package.json` and `package-lock.json`.
#[cfg(test)]
fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&actual.join("node_modules")),
        false,
    );
    for file in ["package.json", "package-lock.json"] {
        assert_eq!(
            fs::read_to_string(actual.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file} differs from vanilla npm in `{}`",
            actual.display()
        );
    }
}

/// Asserts Store Entries keep their published modes and stay pristine: no lifecycle script
/// output was ingested. Built Store Entries hold what scripts built, so only their modes count.
#[cfg(test)]
fn assert_store_pristine(store: &Path) {
    fn walk(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(
                path.file_name().unwrap(),
                "built.txt",
                "lifecycle script output leaked into the store: `{}`",
                path.display()
            );
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path);
            }
        }
    }
    #[cfg(unix)]
    {
        let writable = common::assert_store_entries_published(store);
        let clone_supported = cfg!(target_os = "macos")
            && npm_reflink_fs::probe(store, store).is_ok_and(|c| c.clone_supported);
        if clone_supported {
            assert!(
                writable > 0,
                "clonefile store should publish writable Store Entries"
            );
        } else {
            assert_eq!(
                writable, 0,
                "non-clonefile store must keep Store Entries read-only"
            );
        }
    }
    for dir_rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards {
            let shard_path = shard.unwrap().path();
            if shard_path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            let prefix = shard_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for entry in fs::read_dir(&shard_path).unwrap() {
                let path = entry.unwrap().path();
                let rest = path.file_name().unwrap().to_string_lossy().into_owned();
                if rest.starts_with('.') || is_built_entry(&path, &format!("{prefix}{rest}")) {
                    continue;
                }
                walk(&path);
            }
        }
    }
}

#[cfg(test)]
const INSTALL_ARGS: &[&str] = &[
    "install",
    "fresh-pkg@1.0.0",
    "@fresh/scoped",
    "fresh-scripted",
    "fresh-arraybin",
    "fresh-bindir",
    "fresh-bundled",
];

#[test]
fn extract_hook_ingests_new_packages_then_serves_them_and_matches_vanilla_install_and_update() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let first = h.project("first", "");
    let second = h.project("second", "");
    let vanilla = h.project("vanilla", "");

    // `npm install <new-pkg>` falls back from the Fast-Path; the Extract Hook ingests each
    // package from the tarball npm just cached.
    let out = h.hooked(&first, INSTALL_ARGS);
    let log = stderr(&out);
    assert!(log.contains("hook extract hook installed"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 7, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 7, "{log}");
    assert_eq!(h.store_entry_count(), 7);
    // The build cache works on npm's path too: it saves what `fresh-scripted`'s script built,
    // when npm runs it. npm 12 doesn't: the project's `allowScripts` doesn't list it.
    let builds = npm_major_version().is_some_and(|major| major < 12);
    assert_eq!(
        log.contains("hook build save saved node_modules/fresh-scripted\n"),
        builds,
        "{log}"
    );
    assert_eq!(h.built_entry_count(), usize::from(builds));

    // A second project with an empty npm cache is served entirely from the Package Store.
    let out = h.hooked(&second, INSTALL_ARGS);
    let log = stderr(&out);
    assert_eq!(count(&log, "hook extract hit (store"), 7, "{log}");
    // Its npm cache is another directory, and npm's config is part of a build's key.
    assert!(!log.contains("hook build hit"), "{log}");
    assert_eq!(count(&log, "hook extract miss"), 0, "{log}");
    assert!(
        log.contains("hook extract hook: hits=7 misses=0 bypassed=0"),
        "{log}"
    );
    // npm's bin linking and rebuild after a warm hit must not reach Store Entry inodes.
    assert_store_pristine(&h.store);

    h.vanilla(&vanilla, INSTALL_ARGS);
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    // `npm update` never reaches the Fast-Path but still goes through the Extract Hook.
    let log = stderr(&h.hooked(&first, &["update"]));
    assert!(!log.contains("fast-path"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 1, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 1, "{log}");
    let log = stderr(&h.hooked(&second, &["update"]));
    assert_eq!(count(&log, "hook extract hit (store"), 1, "{log}");
    h.vanilla(&vanilla, &["update"]);
    assert!(
        fs::read_to_string(vanilla.join("node_modules/fresh-pkg/index.js"))
            .unwrap()
            .contains("v1.1")
    );
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    assert_eq!(h.store_entry_count(), 8);
    assert_store_pristine(&h.store);
}

#[test]
fn extract_hook_serves_linked_install_strategy_and_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let linked = "install-strategy=linked\n";
    let first = h.project("first", linked);
    let second = h.project("second", linked);
    let vanilla = h.project("vanilla", linked);
    let args = &["install", "fresh-pkg@1.0.0", "@fresh/scoped"];

    // Linked `.store` nodes carry no integrity; the hook recovers it from the ideal tree.
    let log = stderr(&h.hooked(&first, args));
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 3, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 3, "{log}");
    let log = stderr(&h.hooked(&second, args));
    assert!(
        log.contains("hook extract hook: hits=3 misses=0 bypassed=0"),
        "{log}"
    );
    h.vanilla(&vanilla, args);
    assert!(
        vanilla.join("node_modules/.store").is_dir(),
        "fixture must use the linked layout"
    );
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    // `npm ci` from the lockfile takes the Fast-Path on modern npm 11/12+, and falls back to the
    // Extract Hook on npm 10 (or when `NPM_REFLINK_FAST_PATH=0`).
    let ci_hooked = h.project("ci-hooked", linked);
    let ci_vanilla = h.project("ci-vanilla", linked);
    for dir in [&ci_hooked, &ci_vanilla] {
        for file in ["package.json", "package-lock.json"] {
            fs::copy(vanilla.join(file), dir.join(file)).unwrap();
        }
    }
    let log = stderr(&h.hooked(&ci_hooked, &["ci"]));
    if common::active_npm_supports_modern_linked_layout() {
        assert!(log.contains("fast-path status=done"), "{log}");
    } else {
        assert!(
            log.contains("hook extract hook: hits=3 misses=0 bypassed=0"),
            "{log}"
        );
    }
    h.vanilla(&ci_vanilla, &["ci"]);
    assert_project_matches(&ci_vanilla, &ci_hooked);

    if common::active_npm_supports_modern_linked_layout() {
        let ci_extract = h.project("ci-extract-only", linked);
        for file in ["package.json", "package-lock.json"] {
            fs::copy(vanilla.join(file), ci_extract.join(file)).unwrap();
        }
        let log = stderr(&h.hooked_with(
            &ci_extract,
            &["ci"],
            &[("NPM_REFLINK_FAST_PATH", Path::new("0"))],
        ));
        assert!(
            log.contains("hook extract hook: hits=3 misses=0 bypassed=0"),
            "{log}"
        );
        assert_project_matches(&ci_vanilla, &ci_extract);
    }

    assert_store_pristine(&h.store);
}

/// Under the process umask 0002, with and without npm's `umask` config in the project `.npmrc`,
/// the Extract Hook's misses (ingested from `_cacache`) and hits (served from the Package Store)
/// both match vanilla npm, including a non-bin `0o744` file. An npm `umask` that clears execute
/// bits leaves extraction to npm and still ingests from `_cacache`.
#[cfg(unix)]
#[test]
fn extract_hook_matches_vanilla_under_umask_0002_and_npmrc_umask() {
    use std::os::unix::fs::PermissionsExt as _;

    if !assert_npm_available() {
        return;
    }
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let args = &["install", "fresh-modes", "fresh-pkg@1.0.0", "@fresh/scoped"];
    // (`.npmrc` line, npm's mode for lib/, lib/index.js, scripts/owner.sh, whether the worker
    // serves the packages)
    let cases = [
        ("", 0o775, 0o664, 0o764, true),
        ("umask=0022\n", 0o755, 0o644, 0o744, true),
        ("umask=0027\n", 0o750, 0o640, 0o740, false),
    ];
    for (npmrc, dir_mode, file_mode, owner_exec_mode, served) in cases {
        let h = Harness::new();
        let first = h.project("first", npmrc);
        let second = h.project("second", npmrc);
        let vanilla = h.project("vanilla", npmrc);

        let log = stderr(&h.under_umask(&first, args, "0002", true));
        let first_miss = if served {
            "hook extract miss (not-cached)"
        } else {
            "hook extract miss (umask-clears-execute)"
        };
        assert_eq!(count(&log, first_miss), 4, "{npmrc:?}: {log}");
        assert_eq!(count(&log, "hook ingest cacache"), 4, "{npmrc:?}: {log}");
        assert_eq!(h.store_entry_count(), 4, "{npmrc:?}");

        let log = stderr(&h.under_umask(&second, args, "0002", true));
        if served {
            assert!(
                log.contains("hook extract hook: hits=4 misses=0 bypassed=0"),
                "{npmrc:?}: {log}"
            );
        } else {
            assert_eq!(
                count(&log, "hook extract miss (umask-clears-execute)"),
                4,
                "{npmrc:?}: {log}"
            );
        }

        h.under_umask(&vanilla, args, "0002", false);
        // npm really applied both masks, so the comparison is not trivially about 022.
        let pkg = vanilla.join("node_modules/fresh-modes");
        assert_eq!(mode(pkg.clone()), 0o775, "{npmrc:?} package root");
        assert_eq!(mode(pkg.join("lib")), dir_mode, "{npmrc:?} package dir");
        assert_eq!(mode(pkg.join("lib/index.js")), file_mode, "{npmrc:?} file");
        assert_eq!(
            mode(pkg.join("scripts/owner.sh")),
            owner_exec_mode,
            "{npmrc:?} owner-only executable"
        );
        assert_project_matches(&vanilla, &first);
        assert_project_matches(&vanilla, &second);
        for project in [&first, &second] {
            let pkg = project.join("node_modules/fresh-modes");
            assert_eq!(mode(pkg), 0o775, "{npmrc:?} package root");
        }
        assert_store_pristine(&h.store);
    }
}

/// npm 12 manifest extensions change only the manifests Arborist resolves, so the Extract Hook
/// still serves every package npm extracts. `npm ci` then falls back from the Fast-Path on npm 12,
/// and both installs match vanilla npm on every version.
#[test]
fn extract_hook_matches_vanilla_with_manifest_extensions() {
    if !assert_npm_available() {
        return;
    }
    let reads_extensions = npm_major_version().is_some_and(|major| major >= 12);
    let h = Harness::new();
    let setup = |name: &str| {
        let dir = h.project(name, "");
        let mut manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
        manifest["packageExtensions"] =
            json!({ "fresh-pkg@1": { "dependencies": { "@fresh/scoped": "^1.0.0" } } });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(".npm-extension.cjs"),
            "module.exports = { transformManifest (pkg) {\n  \
             if (pkg.name !== 'fresh-dep') return pkg\n  \
             return { ...pkg, dependencies: { ...pkg.dependencies, 'fresh-arraybin': '^1.0.0' } }\n\
             } }\n",
        )
        .unwrap();
        dir
    };
    let args = &["install", "fresh-pkg@1.0.0"];
    let first = setup("first");
    let vanilla = setup("vanilla");

    let log = stderr(&h.hooked(&first, args));
    let extracted = if reads_extensions { 4 } else { 2 };
    assert_eq!(
        count(&log, "hook extract miss (not-cached)"),
        extracted,
        "{log}"
    );
    assert_eq!(count(&log, "hook ingest cacache"), extracted, "{log}");
    h.vanilla(&vanilla, args);
    assert_project_matches(&vanilla, &first);
    // npm 12 really applied both extensions, so the comparison covers extended edges.
    for dep in ["@fresh/scoped", "fresh-arraybin"] {
        assert_eq!(
            vanilla.join("node_modules").join(dep).is_dir(),
            reads_extensions,
            "{dep}"
        );
    }
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(vanilla.join("package-lock.json")).unwrap())
            .unwrap();
    assert_eq!(
        lock["packages"][""]["packageExtensionsHash"].is_string(),
        reads_extensions,
        "{lock:#}"
    );

    // `npm ci` from that lockfile: npm 12 falls back and the Extract Hook serves every package
    // from the Package Store; npm 10 and 11 ignore the extensions and take the Fast-Path.
    let copy_project = |name: &str| {
        let dir = h.project(name, "");
        for file in ["package.json", "package-lock.json", ".npm-extension.cjs"] {
            fs::copy(vanilla.join(file), dir.join(file)).unwrap();
        }
        dir
    };
    let ci_hooked = copy_project("ci-hooked");
    let ci_vanilla = copy_project("ci-vanilla");
    let log = stderr(&h.hooked(&ci_hooked, &["ci"]));
    if reads_extensions {
        assert!(
            log.contains(
                "fallback: status=fallback reason=npm manifest extensions are not eligible"
            ),
            "{log}"
        );
        assert!(
            log.contains("hook extract hook: hits=4 misses=0 bypassed=0"),
            "{log}"
        );
    } else {
        assert!(log.contains("fast-path status=done"), "{log}");
    }
    h.vanilla(&ci_vanilla, &["ci"]);
    assert_project_matches(&ci_vanilla, &ci_hooked);
    assert_store_pristine(&h.store);
}

/// The worker either crashes (SIGKILL after answering its first request) or hangs (stages a
/// partial package and never answers). Both installs must complete through npm's own extract,
/// leave no staging directories behind, and kill a hung worker.
#[cfg(unix)]
#[test]
fn extract_hook_falls_back_when_the_worker_crashes_or_hangs() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let warm = h.project("warm", "");
    h.hooked(&warm, INSTALL_ARGS);

    let fake = h.path("fake-worker.cjs");
    fs::write(&fake, FAKE_WORKER).unwrap();
    let vanilla = h.project("vanilla", "");
    h.vanilla(&vanilla, INSTALL_ARGS);

    const HANG_TIMEOUT_MS: &str = "3000";

    for mode in ["crash", "hang"] {
        let wrapper = h.path(&format!("npm-reflink-{mode}"));
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = worker ]; then unset NODE_OPTIONS; exec node '{}' {mode} '{}' \"$@\"; fi\nexec '{}' \"$@\"\n",
            fake.display(),
            bin_path().display(),
            bin_path().display()
        );
        fs::write(&wrapper, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake_log = h.path(&format!("{mode}.log"));
        let project = h.project(mode, "");
        let out = {
            let cache = project.with_extension("cache");
            let mut cmd = hooked_npm_cmd(&project, h.tmp.path(), &cache, &h.store, &h.hook, true);
            cmd.args(INSTALL_ARGS)
                .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
                .env("NPM_REFLINK_PACKUMENT_INDEX", "0")
                .env("NPM_REFLINK_BIN", &wrapper)
                .env("FAKE_WORKER_LOG", &fake_log);
            // Only `hang` tests the worker timeout; `crash` keeps the default timeout so CPU
            // contention while spawning Node and the real worker cannot kill it before it crashes.
            if mode == "hang" {
                cmd.env("NPM_REFLINK_WORKER_TIMEOUT_MS", HANG_TIMEOUT_MS);
            }
            cmd.output().unwrap()
        };
        assert_success(mode, INSTALL_ARGS, &out);
        let log = stderr(&out);
        let fake_events = fs::read_to_string(&fake_log).unwrap_or_else(|err| {
            panic!(
                "{mode}: failed to read fake worker log `{}`: {err}\nstdout:\n{}\nstderr:\n{log}",
                fake_log.display(),
                String::from_utf8_lossy(&out.stdout),
            );
        });
        assert!(log.contains("extract worker unavailable"), "{mode}: {log}");
        match mode {
            "crash" => {
                assert!(
                    fake_events.contains("served 1"),
                    "{mode}: missing `served 1` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    fake_events.contains("crash"),
                    "{mode}: missing `crash` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                // The hook notices the crash through whichever comes first: the exit event, or
                // EPIPE when writing the next request to the dead worker.
                assert!(
                    log.contains("worker exited with SIGKILL") || log.contains("stdin EPIPE"),
                    "{mode}: {log}"
                );
            }
            _ => {
                assert!(
                    fake_events.contains("staged"),
                    "{mode}: missing `staged` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    log.contains(&format!("timed out after {HANG_TIMEOUT_MS}ms")),
                    "{mode}: {log}"
                );
            }
        }
        assert_project_matches(&vanilla, &project);

        let pid: i32 = fake_events
            .lines()
            .find_map(|l| l.strip_prefix("start pid="))
            .unwrap_or_else(|| {
                panic!("{mode}: missing `start pid=` in fake log:\n{fake_events}\nstderr:\n{log}")
            })
            .parse()
            .unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "{mode}: fake worker {pid} still running after npm exited"
        );
    }
    assert_store_pristine(&h.store);
}

/// Fake `npm-reflink worker` for [`extract_hook_falls_back_when_the_worker_crashes_or_hangs`].
#[cfg(test)]
const FAKE_WORKER: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const [mode, real, ...args] = process.argv.slice(2);
const note = (msg) => fs.appendFileSync(process.env.FAKE_WORKER_LOG, `${msg}\n`);
note(`start pid=${process.pid}`);
let buf = '';
const lines = (chunk, onLine) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\n')) !== -1) {
    const line = buf.slice(0, i + 1);
    buf = buf.slice(i + 1);
    onLine(line);
  }
};
if (mode === 'hang') {
  // Stage a partial package exactly where the real worker would, then never answer.
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    const req = JSON.parse(line);
    if (req.op !== 'extract') return;
    const staging = path.join(path.dirname(req.dest), `.npm-reflink-x-${process.pid}-${req.id}-${path.basename(req.dest)}`);
    fs.mkdirSync(staging, { recursive: true });
    fs.writeFileSync(path.join(staging, 'partial'), '');
    note(`staged ${staging}`);
  }));
  setInterval(() => {}, 1000);
} else {
  // Let the real worker answer the first request, then die by SIGKILL on the next one.
  const child = spawn(real, args, { stdio: ['pipe', 'pipe', 'inherit'] });
  let forwarded = false;
  let served = false;
  let wantCrash = false;
  const crash = () => {
    note('crash');
    child.kill('SIGKILL');
    process.kill(process.pid, 'SIGKILL');
  };
  child.stdout.on('data', (chunk) => {
    process.stdout.write(chunk, () => {
      served = true;
      note('served 1');
      if (wantCrash) crash();
    });
  });
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    if (!forwarded) {
      forwarded = true;
      child.stdin.write(line);
    } else if (served) {
      crash();
    } else {
      wantCrash = true;
    }
  }));
}
"#;

/// `replace-registry-host` sends npm to another URL than the lockfile's `resolved`. The integrity
/// memo and npm's cache are keyed by the URL npm fetches, so switching registries never installs
/// the other registry's bytes for an entry without `integrity`.
#[test]
fn integrity_memo_follows_replace_registry_host_across_a_registry_switch() {
    if !assert_npm_available() {
        return;
    }
    const TARBALL: &str = "/swap-pkg/-/swap-pkg-1.0.0.tgz";
    let serve = |body: &'static [u8]| {
        LocalTarballRegistry::start_with(move |_| {
            let package_json: &[u8] = br#"{"name":"swap-pkg","version":"1.0.0","license":"MIT"}"#;
            let (tgz, _) = build_tgz(&[
                ("package.json", package_json, 0o644),
                ("index.js", body, 0o644),
            ]);
            BTreeMap::from([(TARBALL.to_owned(), tgz)])
        })
    };
    let a = serve(b"module.exports = 'a';\n");
    let b = serve(b"module.exports = 'b';\n");
    let tmp = tempfile::tempdir().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let store = tmp.path().join("store");
    // Every project's lockfile names registry A, without `integrity`.
    let project = |name: &str, registry: &LocalTarballRegistry| {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\nreplace-registry-host=127.0.0.1\n",
                registry.url("")
            ),
        )
        .unwrap();
        let deps = json!({"swap-pkg": "1.0.0"});
        fs::write(
            dir.join("package.json"),
            json!({"name": "swap", "version": "1.0.0", "dependencies": deps}).to_string(),
        )
        .unwrap();
        let lock = json!({
            "name": "swap",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {"name": "swap", "version": "1.0.0", "dependencies": deps},
                "node_modules/swap-pkg": {
                    "version": "1.0.0",
                    "resolved": a.url(TARBALL),
                    "license": "MIT"
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap() + "\n",
        )
        .unwrap();
        dir
    };
    let installed =
        |dir: &Path| fs::read_to_string(dir.join("node_modules/swap-pkg/index.js")).unwrap();
    let hooked_with = |dir: &Path, cache: &Path, env: &[(&str, &str)]| {
        let out = hooked_npm_cmd(dir, tmp.path(), cache, &store, &hook, true)
            .envs(env.iter().copied())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_success("hooked npm", &["ci"], &out);
        stderr(&out)
    };
    let hooked = |dir: &Path, cache: &Path| hooked_with(dir, cache, &[]);

    // One npm cache for every hooked install, as on a developer's machine.
    let cache = tmp.path().join("npm-cache");

    // 1. With registry B, npm rewrites A's URL and fetches B's tarball; the Extract Hook records
    //    its SHA-512 under B's URL, and npm caches the tarball under B's URL. Without the
    //    prefetch, so the install goes through the Extract Hook.
    let one = project("one", &b);
    let log = hooked_with(&one, &cache, &[("NPM_REFLINK_PREFETCH", "0")]);
    assert!(log.contains("fast-path status=fallback"), "{log}");
    assert!(log.contains("memos=1"), "{log}");
    assert_eq!(installed(&one), "module.exports = 'b';\n");
    // The worker finishes the queued write after npm exits; the record names B's URL.
    let want = format!("tarball:{}", b.url(TARBALL));
    let memo_keys = || -> Vec<String> {
        let mut keys = Vec::new();
        let Ok(shards) = fs::read_dir(store.join("v2/integrity")) else {
            return keys;
        };
        for shard in shards {
            for record in fs::read_dir(shard.unwrap().path()).unwrap() {
                let text = fs::read_to_string(record.unwrap().path()).unwrap_or_default();
                keys.extend(text.lines().next().map(str::to_owned));
            }
        }
        keys
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !memo_keys().contains(&want) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(memo_keys(), vec![want]);

    // 2. Back on registry A, vanilla npm installs A's tarball.
    let vanilla = project("vanilla", &a);
    let out = isolated_npm_cmd(&vanilla, tmp.path(), &tmp.path().join("vanilla.cache"))
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_success("vanilla npm", &["ci"], &out);
    assert_eq!(installed(&vanilla), "module.exports = 'a';\n");

    // 3. Neither the memo nor npm's cache has anything for A's URL, though B's SHA-512 and blob
    //    are on hand. Without the prefetch, npm installs A's tarball.
    let switched = project("switched", &a);
    let log = hooked_with(&switched, &cache, &[("NPM_REFLINK_PREFETCH", "0")]);
    assert!(
        log.contains(
            "fast-path status=fallback reason=\"missing integrity for `node_modules/swap-pkg`: \
             no integrity memo, and no cached tarball for its `resolved` URL\""
        ),
        "{log}"
    );
    assert_project_matches(&vanilla, &switched);

    // 3b. With the prefetch, a cold run (B's records only, in another store and cache) has the
    //     hook fetch A's URL into npm's cache, and the Fast-Path installs A's tarball.
    let fetched = project("fetched", &a);
    let b_only = project("b-only", &b);
    let other_store = tmp.path().join("other-store");
    let other_cache = tmp.path().join("other-npm-cache");
    let run_in_other = |dir: &Path, env: &[(&str, &str)]| {
        let out = hooked_npm_cmd(dir, tmp.path(), &other_cache, &other_store, &hook, true)
            .envs(env.iter().copied())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_success("hooked npm", &["ci"], &out);
        stderr(&out)
    };
    run_in_other(&b_only, &[("NPM_REFLINK_PREFETCH", "0")]);
    assert_eq!(installed(&b_only), "module.exports = 'b';\n");
    let log = run_in_other(&fetched, &[]);
    assert!(
        log.contains("integrity lookup: memo=0 packument=0 tarball=0 sha1=0 miss=1"),
        "{log}"
    );
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_project_matches(&vanilla, &fetched);

    // 4. Now npm has cached A's tarball under A's URL: the Fast-Path Install takes its SHA-512
    //    and writes the same tree as vanilla npm.
    let again = project("again", &a);
    let log = hooked(&again, &cache);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_project_matches(&vanilla, &again);
}

/// npm's cached tarball response is reused only when its `Vary` headers match the new request.
/// A registry that varies tarballs by `User-Agent` makes npm revalidate when the user agent
/// changes, so the Fast-Path Install and the integrity memo leave that response to npm. A `Vary`
/// on a header npm never sends at that layer (`Accept-Encoding`, as older Verdaccio releases send)
/// still takes the Fast-Path.
#[test]
fn a_cached_tarball_that_varies_by_request_headers_is_reused_only_like_npm() {
    if !assert_npm_available() {
        return;
    }
    const UA_TARBALL: &str = "/ua-pkg/-/ua-pkg-1.0.0.tgz";
    const AE_TARBALL: &str = "/ae-pkg/-/ae-pkg-1.0.0.tgz";
    let tgz = |name: &str, body: &[u8]| {
        let package_json = json!({"name": name, "version": "1.0.0", "license": "MIT"}).to_string();
        build_tgz(&[
            ("package.json", package_json.as_bytes(), 0o644),
            ("index.js", body, 0o644),
        ])
        .0
    };
    let ua_a = tgz("ua-pkg", b"module.exports = 'a';\n");
    let ua_b = tgz("ua-pkg", b"module.exports = 'b';\n");
    let ae = tgz("ae-pkg", b"module.exports = 'ae';\n");
    let sha512_a = {
        use sha2::{Digest as _, Sha512};
        npm_reflink_core::store::Integrity::from_sha512_bytes(Sha512::digest(&ua_a).into())
    };
    let registry = LocalTarballRegistry::serve(move |base_url| {
        // The packument names variant A's digest for the tarball URL.
        let packument = json!({
            "name": "ua-pkg",
            "dist-tags": {"latest": "1.0.0"},
            "versions": {"1.0.0": {
                "name": "ua-pkg",
                "version": "1.0.0",
                "dist": {
                    "tarball": format!("{base_url}{UA_TARBALL}"),
                    "integrity": sha512_a.to_sri()
                }
            }}
        })
        .to_string()
        .into_bytes();
        move |path: &str, head: &str| {
            let fresh = ("Cache-Control", "public, max-age=31557600".to_owned());
            match path {
                "/ua-pkg" => Some(RegistryReply {
                    headers: vec![("Cache-Control", "public, max-age=300".to_owned())],
                    body: packument.clone(),
                }),
                UA_TARBALL => {
                    let b = head
                        .lines()
                        .any(|l| l.eq_ignore_ascii_case("user-agent: variant-b"));
                    Some(RegistryReply {
                        headers: vec![
                            fresh,
                            ("Vary", "User-Agent".to_owned()),
                            ("ETag", if b { "\"b\"" } else { "\"a\"" }.to_owned()),
                        ],
                        body: if b { ua_b.clone() } else { ua_a.clone() },
                    })
                }
                AE_TARBALL => Some(RegistryReply {
                    headers: vec![fresh, ("Vary", "Accept-Encoding".to_owned())],
                    body: ae.clone(),
                }),
                _ => None,
            }
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let store = tmp.path().join("store");
    let project = |name: &str, pkg: &str, tarball: &str, user_agent: &str| {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\nuser-agent={user_agent}\n", registry.url("")),
        )
        .unwrap();
        let deps = json!({ pkg: "1.0.0" });
        fs::write(
            dir.join("package.json"),
            json!({"name": "vary", "version": "1.0.0", "dependencies": deps}).to_string(),
        )
        .unwrap();
        let lock = json!({
            "name": "vary",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {"name": "vary", "version": "1.0.0", "dependencies": deps},
                format!("node_modules/{pkg}"): {
                    "version": "1.0.0",
                    "resolved": registry.url(tarball),
                    "license": "MIT"
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap() + "\n",
        )
        .unwrap();
        dir
    };
    let vanilla = |dir: &Path, cache: &Path| {
        let out = isolated_npm_cmd(dir, tmp.path(), cache)
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_success("vanilla npm", &["ci"], &out);
    };
    let hooked = |dir: &Path, cache: &Path| {
        let out = hooked_npm_cmd(dir, tmp.path(), cache, &store, &hook, true)
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_success("hooked npm", &["ci"], &out);
        stderr(&out)
    };
    let installed = |dir: &Path, pkg: &str| {
        fs::read_to_string(dir.join(format!("node_modules/{pkg}/index.js"))).unwrap()
    };
    let wait_for_worker = || std::thread::sleep(std::time::Duration::from_millis(500));
    let deferred = "fast-path status=fallback reason=\"missing integrity for \
                    `node_modules/ua-pkg`: npm might not reuse its cached tarball: the response \
                    depends on request headers\"";

    // References: what vanilla npm installs under each user agent, each with its own cache.
    let want_a = project("want-a", "ua-pkg", UA_TARBALL, "variant-a");
    vanilla(&want_a, &tmp.path().join("want-a.cache"));
    assert_eq!(installed(&want_a, "ua-pkg"), "module.exports = 'a';\n");
    let want_b = project("want-b", "ua-pkg", UA_TARBALL, "variant-b");
    vanilla(&want_b, &tmp.path().join("want-b.cache"));
    assert_eq!(installed(&want_b, "ua-pkg"), "module.exports = 'b';\n");

    // 1. Vanilla npm caches variant A, fresh for a year, under user agent A, and `npm view`
    //    caches the packument, which names that URL with variant A's digest.
    let cache = tmp.path().join("npm-cache");
    let warm = project("warm", "ua-pkg", UA_TARBALL, "variant-a");
    vanilla(&warm, &cache);
    let out = isolated_npm_cmd(&warm, tmp.path(), &cache)
        .args(["view", "ua-pkg@1.0.0", "dist.integrity"])
        .output()
        .unwrap();
    assert_success("npm view", &["view"], &out);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        sha512_a.to_sri()
    );
    // A memo record for the URL from before the response varied (an older build, or before the
    // registry added `Vary`) names variant A too.
    let memo = npm_reflink_core::integrity_lookup::IntegrityMemo::new(&store);
    let memo_url = registry.url(UA_TARBALL);
    let memo_key = npm_reflink_core::integrity_lookup::MemoKey::Tarball(&memo_url);
    memo.put(
        &memo_key,
        npm_reflink_core::integrity_lookup::FoundIntegrity {
            sha512: sha512_a,
            sha1: None,
        },
    )
    .unwrap();

    // 2. Under user agent B, from the same starting cache, vanilla npm revalidates and gets
    //    variant B. The hooked install defers before the memo or the packument can decide.
    let same_start = tmp.path().join("npm-cache-copy");
    copy_dir_recursive(&cache, &same_start);
    let vanilla_b = project("vanilla-b", "ua-pkg", UA_TARBALL, "variant-b");
    vanilla(&vanilla_b, &same_start);
    assert_eq!(installed(&vanilla_b, "ua-pkg"), "module.exports = 'b';\n");
    let switched = project("switched", "ua-pkg", UA_TARBALL, "variant-b");
    let log = hooked(&switched, &cache);
    assert!(log.contains(deferred), "{log}");
    assert!(log.contains("memo=0 packument=0 tarball=0"), "{log}");
    // A fetch would not change what npm reuses, so the hook doesn't fetch it first.
    assert!(!log.contains("status=prefetch"), "{log}");
    assert_project_matches(&want_b, &switched);
    wait_for_worker();

    // 3. npm's cache now holds variant B. The Extract Hook did not memoize it under the URL
    //    alone, so user agent A is not given B either.
    let back = project("back", "ua-pkg", UA_TARBALL, "variant-a");
    let log = hooked(&back, &cache);
    assert!(log.contains(deferred), "{log}");
    assert_project_matches(&want_a, &back);
    wait_for_worker();
    assert_eq!(
        memo.get(&memo_key).map(|f| f.sha512),
        Some(sha512_a),
        "a response that varies by user agent was memoized"
    );

    // 4. `Vary: Accept-Encoding`: npm's request never carries the header, so the cached record
    //    applies to every install and the Fast-Path takes it.
    let ae_want = project("ae-want", "ae-pkg", AE_TARBALL, "variant-a");
    vanilla(&ae_want, &cache);
    let ae_fast = project("ae-fast", "ae-pkg", AE_TARBALL, "variant-b");
    let log = hooked(&ae_fast, &cache);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(log.contains("tarball=1"), "{log}");
    assert_project_matches(&ae_want, &ae_fast);
}

#[cfg(unix)]
#[test]
fn git_dependencies_are_prepared_once_then_served_from_the_store() {
    use std::os::unix::fs::PermissionsExt as _;

    if !assert_npm_available() {
        return;
    }
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let h = Harness::new();
    let repos = h.path("repos");
    fs::create_dir_all(&repos).unwrap();
    let marker = h.path("prepare-runs.log");
    let prep = bare_git_dependency(
        &repos,
        "git-prep",
        &[
            (
                "package.json",
                r#"{
  "name": "git-prep",
  "version": "1.0.0",
  "bin": { "git-prep": "dist/cli.js" },
  "files": ["dist", "src"],
  "scripts": {
    "prepare": "node build.js",
    "postinstall": "node -e \"require('fs').writeFileSync('built.txt', 'ok')\""
  }
}
"#,
            ),
            (
                "build.js",
                "const fs = require('fs');\n\
                 fs.appendFileSync(process.env.GIT_PREP_MARKER, 'prepare\\n');\n\
                 fs.mkdirSync('dist', { recursive: true });\n\
                 fs.writeFileSync('dist/index.js', \"module.exports = require('../src/v.js');\\n\");\n\
                 fs.writeFileSync('dist/cli.js', '#!/usr/bin/env node\\nconsole.log(1);\\n', { mode: 0o755 });\n",
            ),
            ("src/v.js", "module.exports = 'v1';\n"),
            (".gitignore", "dist\nnode_modules\n"),
        ],
    );
    let plain = bare_git_dependency(
        &repos,
        "git-plain",
        &[
            (
                "package.json",
                "{\"name\":\"git-plain\",\"version\":\"2.0.0\"}\n",
            ),
            ("index.js", "module.exports = 'plain';\n"),
        ],
    );
    // A `git` that fails every call: an install that still clones cannot succeed.
    let no_git = h.path("no-git");
    fs::create_dir_all(&no_git).unwrap();
    fs::write(
        no_git.join("git"),
        "#!/bin/sh\necho \"git disabled: $*\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(no_git.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let path_without_git = format!(
        "{}:{}",
        no_git.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let allow_git = if npm_major_version().unwrap_or(0) >= 12 {
        "allow-git=all\n"
    } else {
        ""
    };
    let package_json = format!(
        "{{\n  \"name\": \"git-fixture\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {{\n    \
         \"git-plain\": \"{plain}\",\n    \"git-prep\": \"{prep}\"\n  }}\n}}\n"
    );
    let projects: Vec<PathBuf> = [
        "vanilla",
        "first",
        "second",
        "node-env",
        "opt-out",
        "cfg-base",
        "cfg-plain",
        "cfg-escaped",
        "cfg-array",
        "cfg-same",
        "cfg-global",
        "cfg-undefined",
        "cfg-null",
        "cfg-agent",
        "cfg-before-null",
        "cfg-before-one",
        "cfg-before-two",
        "cfg-unknown",
    ]
    .iter()
    .map(|name| {
        let dir = h.project(name, allow_git);
        fs::write(dir.join("package.json"), &package_json).unwrap();
        dir
    })
    .collect();
    let [
        vanilla,
        first,
        second,
        node_env,
        opt_out,
        cfg_base,
        cfg_plain,
        cfg_escaped,
        cfg_array,
        cfg_same,
        cfg_global,
        cfg_undefined,
        cfg_null,
        cfg_agent,
        cfg_before_null,
        cfg_before_one,
        cfg_before_two,
        cfg_unknown,
    ] = projects.as_slice()
    else {
        unreachable!()
    };
    let git_env: [(&str, &Path); 3] = [
        ("GIT_PREP_MARKER", &marker),
        ("GIT_CONFIG_GLOBAL", Path::new("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Path::new("1")),
    ];
    let prepare_runs = || {
        fs::read_to_string(&marker)
            .unwrap_or_default()
            .lines()
            .count()
    };
    // Every hooked install gets the same npm cache path, emptied first. npm passes that path to
    // the `npm install` that prepares a Git dependency, so it is part of the key.
    let npm_cache = h.path("hooked-npm-cache");
    let hooked = |project: &Path, env: &[(&str, &Path)]| {
        let _ = fs::remove_dir_all(&npm_cache);
        let mut env = env.to_vec();
        env.push(("npm_config_cache", npm_cache.as_path()));
        // Without the prefetch, which would prepare a Git dependency on the Fast-Path, npm
        // prepares it through the Extract Hook.
        env.push(("NPM_REFLINK_PREFETCH", Path::new("0")));
        stderr(&h.hooked_with(project, &["ci"], &env))
    };

    // Vanilla npm writes the lockfile; every other project installs from it with `npm ci`.
    let out = isolated_npm_cmd(vanilla, h.tmp.path(), &vanilla.with_extension("cache"))
        .envs(git_env)
        .args(["install"])
        .output()
        .unwrap();
    assert_success("vanilla npm", &["install"], &out);
    let runs_per_prepare = prepare_runs();
    assert!(
        runs_per_prepare > 0,
        "npm never ran the Git dependency's prepare"
    );
    for project in [
        first,
        second,
        node_env,
        opt_out,
        cfg_base,
        cfg_plain,
        cfg_escaped,
        cfg_array,
        cfg_same,
        cfg_global,
        cfg_undefined,
        cfg_null,
        cfg_agent,
        cfg_before_null,
        cfg_before_one,
        cfg_before_two,
        cfg_unknown,
    ] {
        fs::copy(
            vanilla.join("package-lock.json"),
            project.join("package-lock.json"),
        )
        .unwrap();
    }
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    let out = isolated_npm_cmd(vanilla, h.tmp.path(), &vanilla.with_extension("cache"))
        .envs(git_env)
        .args(["ci"])
        .output()
        .unwrap();
    assert_success("vanilla npm", &["ci"], &out);

    // First install: npm clones and prepares; the worker records both results afterwards.
    let before = prepare_runs();
    let log = hooked(first, &git_env);
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 2, "{log}");
    assert_eq!(prepare_runs() - before, runs_per_prepare, "{log}");
    let records = || git_record_count(&h.store);
    wait_for_git_records(&h.store, 2);
    assert_eq!(records(), 2, "{log}");

    // A later install, with an empty npm cache and a failing `git`, runs neither git nor prepare:
    // the Fast-Path Install materializes both records. Without the build cache, so the store
    // check below finds no Built Store Entry.
    let before = prepare_runs();
    let log = hooked(
        second,
        &[
            git_env[0],
            git_env[1],
            git_env[2],
            ("PATH", Path::new(&path_without_git)),
            ("NPM_REFLINK_BUILD_CACHE", Path::new("0")),
        ],
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(log.contains("hook git keys: 2 in "), "{log}");
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert!(!log.contains("git disabled"), "{log}");
    assert_eq!(prepare_runs(), before, "{log}");
    // The dependency's own `postinstall` follows npm's rules, in the project and not in the
    // store: it runs before npm 12, whose default Script Policy blocks it.
    let built = |project: &Path| project.join("node_modules/git-prep/built.txt").is_file();
    assert_eq!(built(second), built(vanilla));
    assert_eq!(built(second), npm_major_version().unwrap_or(0) < 12);
    assert_store_pristine(&h.store);

    for project in [first, second] {
        assert_project_matches(vanilla, project);
        assert_eq!(
            fs::read(project.join("node_modules/.package-lock.json")).unwrap(),
            fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap()
        );
    }

    // Another `NODE_ENV` is another key: npm prepares again.
    let mut env = git_env.to_vec();
    env.push(("NODE_ENV", Path::new("production")));
    let log = hooked(node_env, &env);
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 2, "{log}");
    wait_for_git_records(&h.store, 4);

    // A user `.npmrc` whose scoped registries come from environment variables in three forms npm's
    // `ini` parser hands its config differently: a plain `${…}`, a JSON escape decoded before the
    // replacement, and a key that is a one-element JSON array. The key holds the config npm
    // resolved, so a change to any variable is a change of key.
    let npmrc = "@fixture:registry=${FIXTURE_REGISTRY}\n\
                 @other:registry=\"\\u0024{OTHER_REGISTRY}\"\n\
                 '[\"@\\u0024{FIXTURE_SCOPE}:registry\"]'=https://registry.example/\n";
    let user_npmrc = h.path("placeholder.npmrc");
    fs::write(&user_npmrc, npmrc).unwrap();
    let with_config = |userconfig: &Path, vars: [(&'static str, &'static str); 3]| {
        let mut env: Vec<(&str, PathBuf)> =
            git_env.iter().map(|(k, v)| (*k, v.to_path_buf())).collect();
        env.push(("npm_config_userconfig", userconfig.to_path_buf()));
        env.extend(vars.map(|(k, v)| (k, PathBuf::from(v))));
        env
    };
    let base = [
        ("FIXTURE_REGISTRY", "https://one.example/"),
        ("OTHER_REGISTRY", "https://one.example/"),
        ("FIXTURE_SCOPE", "scope-one"),
    ];
    let install = |project: &Path, env: &[(&str, PathBuf)]| {
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        hooked(project, &env)
    };
    let log = install(cfg_base, &with_config(&user_npmrc, base));
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 2, "{log}");
    wait_for_git_records(&h.store, 6);
    for (i, (project, changed)) in [
        (cfg_plain, ("FIXTURE_REGISTRY", "https://two.example/")),
        (cfg_escaped, ("OTHER_REGISTRY", "https://two.example/")),
        (cfg_array, ("FIXTURE_SCOPE", "scope-two")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut vars = base;
        for var in &mut vars {
            if var.0 == changed.0 {
                *var = changed;
            }
        }
        let log = install(project, &with_config(&user_npmrc, vars));
        assert_eq!(
            count(&log, "hook git miss (not-recorded)"),
            2,
            "{changed:?}: {log}"
        );
        wait_for_git_records(&h.store, 8 + 2 * i);
    }
    // Nothing npm resolves changes: the same settings with a comment added to the file, another
    // worktree (another `local-prefix`, the one config key the key leaves out), and an unrelated
    // variable. The install hits.
    fs::write(&user_npmrc, format!("; the same settings\n{npmrc}")).unwrap();
    let mut env = with_config(&user_npmrc, base);
    env.push(("UNRELATED_SETTING", PathBuf::from("changed")));
    let log = install(cfg_same, &env);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(records(), 12);

    // Each run below differs from the first only by one user `.npmrc` line. A user
    // `@masked:registry=undefined` is an own key that hides the global `@masked:registry`, so npm
    // falls back to the default registry for that scope; `null` is another value again. npm
    // exports a set `user-agent` to the `prepare` script. npm parses `before` into a `Date`:
    // `null` and two dates are three keys. Each is another key.
    //
    // The two dated projects set `before=null` in their own `.npmrc`, which hides the user
    // cutoff from this npm, so pacote passes no `--before` to the `npm install` in the clone.
    // That install doesn't read this project's `.npmrc` and applies the user's cutoff, so the
    // encoded date is all that tells the two runs apart.
    for project in [cfg_before_one, cfg_before_two] {
        let npmrc = project.join(".npmrc");
        let mut text = fs::read_to_string(&npmrc).unwrap();
        text.push_str("before=null\n");
        fs::write(&npmrc, text).unwrap();
    }
    let global_npmrc = h.path("masking-global.npmrc");
    fs::write(&global_npmrc, "@masked:registry=https://global.example/\n").unwrap();
    for (i, (project, line)) in [
        (cfg_global, ""),
        (cfg_undefined, "@masked:registry=undefined\n"),
        (cfg_null, "@masked:registry=null\n"),
        (cfg_agent, "user-agent=custom-agent/1\n"),
        (cfg_before_null, "before=null\n"),
        (cfg_before_one, "before=2020-01-01\n"),
        (cfg_before_two, "before=2021-06-01\n"),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(&user_npmrc, format!("{npmrc}{line}")).unwrap();
        let mut env = with_config(&user_npmrc, base);
        env.push(("npm_config_globalconfig", global_npmrc.clone()));
        let log = install(project, &env);
        assert_eq!(
            count(&log, "hook git miss (not-recorded)"),
            2,
            "{line:?}: {log}"
        );
        wait_for_git_records(&h.store, 14 + 2 * i);
    }
    for project in [
        cfg_base,
        cfg_plain,
        cfg_escaped,
        cfg_array,
        cfg_same,
        cfg_global,
        cfg_undefined,
        cfg_null,
        cfg_agent,
        cfg_before_null,
        cfg_before_one,
        cfg_before_two,
    ] {
        assert_project_matches(vanilla, project);
    }

    // A config value of a type npm's config never holds (here a `Map`) builds no key: npm
    // prepares as usual, and nothing is served or recorded.
    let stub = h.path("config-stub.cjs");
    fs::write(&stub, CONFIG_STUB).unwrap();
    let stub_options = format!(
        "{} --require {}",
        node_options_for_hook(&h.hook),
        stub.display()
    );
    let mut env = with_config(&user_npmrc, base);
    env.push(("NODE_OPTIONS", PathBuf::from(&stub_options)));
    env.push(("FAKE_CONFIG_VALUE", PathBuf::from("map")));
    let before_unknown = records();
    let log = install(cfg_unknown, &env);
    assert_eq!(
        count(&log, "hook git cache off: npm config unavailable"),
        2,
        "{log}"
    );
    assert!(
        log.contains("cannot encode a [object Map] config value"),
        "{log}"
    );
    assert!(!log.contains("hook git hit"), "{log}");
    assert_eq!(records(), before_unknown);
    assert_project_matches(vanilla, cfg_unknown);
    // Records hold only digests: no variable's name or value.
    for record in git_records(&h.store) {
        let text = fs::read_to_string(record).unwrap();
        for leak in [
            "example",
            "FIXTURE",
            "scope-",
            "REGISTRY",
            "masked",
            "custom-agent",
        ] {
            assert!(!text.contains(leak), "{leak}: {text}");
        }
    }

    // `NPM_REFLINK_GIT_CACHE=0` leaves Git dependencies to npm.
    let mut env = git_env.to_vec();
    env.push(("NPM_REFLINK_GIT_CACHE", Path::new("0")));
    let log = hooked(opt_out, &env);
    assert!(!log.contains("hook git "), "{log}");
    assert_project_matches(vanilla, opt_out);
}

/// The hook encodes each config value by type and value, and refuses the types npm's config
/// never holds, so a Git dependency's key can't miss a change or digest an object it can't see
/// into.
#[test]
fn hook_config_encoding_keeps_values_apart_and_refuses_unknown_types() {
    if !assert_npm_available() {
        return;
    }
    const SCRIPT: &str = r#"
const { encodeConfigValue, encodeConfigLayer } = require(process.argv[1]);
const enc = (v) => JSON.stringify(encodeConfigValue(v));
const values = {
  missing: JSON.stringify(encodeConfigLayer({})),
  undefinedKey: JSON.stringify(encodeConfigLayer({ k: undefined })),
  nullKey: JSON.stringify(encodeConfigLayer({ k: null })),
  undefinedString: JSON.stringify(encodeConfigLayer({ k: 'undefined' })),
  nullString: JSON.stringify(encodeConfigLayer({ k: 'null' })),
  dateEpoch: enc(new Date(0)),
  dateOne: enc(new Date('2020-01-01T00:00:00Z')),
  dateTwo: enc(new Date('2021-06-01T00:00:00Z')),
  dateInvalid: enc(new Date('not a date')),
  timeString: enc('0'),
  nan: enc(NaN),
  nanString: enc('NaN'),
  zero: enc(0),
  minusZero: enc(-0),
  emptyArray: enc([]),
  arrayOfUndefined: enc([undefined]),
  emptyObject: enc({}),
  nestedUndefined: enc({ a: undefined }),
  nestedDate: enc({ a: [new Date(0)] }),
};
const same = enc(Object.assign(Object.create(null), { b: 1, a: 2 })) === enc({ a: 2, b: 1 });
class Custom {}
const cycle = {};
cycle.self = cycle;
const refused = {};
for (const [name, value] of Object.entries({
  map: new Map([['k', 'v']]),
  set: new Set(['v']),
  buffer: Buffer.from('v'),
  regexp: /v/,
  instance: new Custom(),
  fn: () => 1,
  symbol: Symbol('v'),
  bigint: 1n,
  dateLike: Object.create(Date.prototype),
  nestedMap: { a: [new Map()] },
  cycle,
})) {
  try {
    encodeConfigValue(value);
    refused[name] = false;
  } catch {
    refused[name] = true;
  }
}
process.stdout.write(JSON.stringify({ values, same, refused }));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = std::process::Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();

    let mut seen = BTreeMap::new();
    for (name, encoded) in report["values"].as_object().unwrap() {
        if let Some(other) = seen.insert(encoded.as_str().unwrap().to_owned(), name.clone()) {
            panic!("{name} encodes like {other}: {encoded}");
        }
    }
    assert_eq!(report["values"]["dateOne"], r#"["date","1577836800000"]"#);
    assert_eq!(report["values"]["dateInvalid"], r#"["date","NaN"]"#);
    assert_eq!(report["same"], true, "key order changed the encoding");
    for (name, refused) in report["refused"].as_object().unwrap() {
        assert_eq!(refused, true, "{name} was encoded");
    }
}

/// Drives `createWorkerClient` against a fake worker in its own Node process, which exits once
/// nothing keeps its event loop alive. Prints one line per settled step.
#[cfg(test)]
const WORKER_CLIENT_SCRIPT: &str = r#"
const childProcess = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { createWorkerClient } = require(process.argv[1]);
const scenario = process.argv[2];
// Answers each request after its `delay` ms; `die` exits instead. A request with `wait: true`
// stays held until a `release` request arrives, then answers after `release`'s `delay` ms.
const FAKE = `
process.stdout.on('error', () => {});
let buf = '';
const held = [];
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\\n')) !== -1) {
    const req = JSON.parse(buf.slice(0, i));
    buf = buf.slice(i + 1);
    if (req.wait) {
      held.push(req);
      continue;
    }
    if (req.op === 'release') {
      const toSend = held.splice(0, held.length);
      setTimeout(() => {
        for (const h of toSend) {
          process.stdout.write(JSON.stringify({ id: h.id, ok: true, op: h.op }) + '\\n');
        }
        process.stdout.write(JSON.stringify({ id: req.id, ok: true, op: req.op }) + '\\n');
      }, req.delay);
      continue;
    }
    setTimeout(() => {
      if (req.op === 'die') process.exit(1);
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, op: req.op }) + '\\n');
    }, req.delay);
  }
});
`;
const spawn = (_bin, _args, opts) => childProcess.spawn(process.execPath, ['-e', FAKE], opts);
const client = createWorkerClient({ spawn, fs, path, bin: 'unused', cacheDir: null });
const log = (line) => process.stdout.write(`${line}\n`);
const ok = (res) => (res ? res.op : 'null');
const bg = { background: true };

(async () => {
  // An answered request leaves the worker idle and unref'd before each scenario.
  log(`warm ${ok(await client.request({ op: 'extract', delay: 0 }))}`);
  switch (scenario) {
    case 'foreground': {
      // `git-ingest` once counted as background by its name, even when awaited.
      log(`answered ${ok(await client.request({ op: 'git-ingest', delay: 150 }))}`);
      break;
    }
    case 'background': {
      client.request({ op: 'bridge', delay: 500 }, bg).then((res) => log(`answered ${ok(res)}`));
      log('started');
      break;
    }
    case 'hold-in-flight': {
      const started = [100, 200, 300].map((delay) => client.request({ op: 'bridge', delay }, bg));
      const all = await client.hold(() => Promise.all(started));
      log(`held ${all.map(ok).join(',')}`);
      break;
    }
    case 'hold-new': {
      const res = await client.hold(() => client.request({ op: 'bridge', delay: 150 }, bg));
      log(`held ${ok(res)}`);
      break;
    }
    case 'hold-released': {
      try {
        await client.hold(async () => {
          await client.request({ op: 'bridge', delay: 50 }, bg);
          throw new Error('work failed');
        });
      } catch (err) {
        log(`rejected ${err.message}`);
      }
      // The hold is over, so this request must not keep the process alive.
      client.request({ op: 'bridge', delay: 500 }, bg).then((res) => log(`answered ${ok(res)}`));
      break;
    }
    case 'hold-worker-dies': {
      const watchdog = setTimeout(() => {
        log('hung');
        process.exit(2);
      }, 10_000);
      const all = await client.hold(() =>
        Promise.all([
          client.request({ op: 'die', delay: 100 }, bg),
          client.request({ op: 'bridge', delay: 1000 }, bg),
        ]),
      );
      clearTimeout(watchdog);
      log(`held ${all.map(ok).join(',')}`);
      break;
    }
    case 'foreground-behind-background': {
      // Queue background work first (a slow request that must not keep the process alive after
      // the foreground request settles, plus a fast one that finishes in its own chunk), then a
      // held foreground request behind them. Only after the parent observes the fast background
      // reply does it send a background `release` so the worker answers the foreground request
      // later: this guarantees `onData` checks liveness between replies and exits once the
      // foreground request resolves without waiting for the slow background reply.
      client.request({ op: 'bridge', delay: 5000 }, bg).then((res) => log(`slow ${ok(res)}`));
      const fastBg = client.request({ op: 'bridge', delay: 20 }, bg);
      const fg = client.request({ op: 'extract', wait: true });
      await fastBg;
      client.request({ op: 'release', delay: 100 }, bg);
      log(`answered ${ok(await fg)}`);
      break;
    }
    case 'foreground-worker-dies': {
      const watchdog = setTimeout(() => {
        log('hung');
        process.exit(2);
      }, 10_000);
      const all = await Promise.all([
        client.request({ op: 'die', delay: 80 }),
        client.request({ op: 'git-ingest', delay: 1000 }),
      ]);
      clearTimeout(watchdog);
      log(`settled ${all.map(ok).join(',')}`);
      break;
    }
    default:
      throw new Error(`unknown scenario ${scenario}`);
  }
})();
"#;

/// The worker client keeps the hook's process alive while a caller awaits a request, and only
/// then: a foreground request always does, a background one only inside `hold()`, which also
/// covers requests already in flight and settles when the worker dies.
#[test]
fn worker_client_keeps_npm_alive_only_while_a_request_is_awaited() {
    if !assert_npm_available() {
        return;
    }
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let cases: &[(&str, &[&str])] = &[
        ("foreground", &["warm extract", "answered git-ingest"]),
        ("background", &["warm extract", "started"]),
        (
            "hold-in-flight",
            &["warm extract", "held bridge,bridge,bridge"],
        ),
        ("hold-new", &["warm extract", "held bridge"]),
        ("hold-released", &["warm extract", "rejected work failed"]),
        ("hold-worker-dies", &["warm extract", "held null,null"]),
        (
            "foreground-behind-background",
            &["warm extract", "answered extract"],
        ),
        (
            "foreground-worker-dies",
            &["warm extract", "settled null,null"],
        ),
    ];
    for (scenario, want) in cases {
        let out = std::process::Command::new("node")
            .args(["-e", WORKER_CLIENT_SCRIPT, hook, scenario])
            .env_remove("NODE_OPTIONS")
            .env_remove("NPM_REFLINK_DEBUG")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{scenario}: exited with {}\nstdout:\n{stdout}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout.lines().collect::<Vec<_>>(), *want, "{scenario}");
    }
}

/// On npm's path the hook plans the build cache from Arborist's tree. It must pick the same
/// candidates and compute the same dependency graph digest as `plan_build_candidates` does from
/// the lockfile, so both paths share built Store Entries: the base graph here digests to the value
/// `build_cache.rs`'s `subtree_digest_follows_the_resolved_graph` pins.
#[test]
fn hook_build_plan_matches_the_fast_path_digest() {
    if !assert_npm_available() {
        return;
    }
    const SCRIPT: &str = r#"
const { planExtractHookBuild } = require(process.argv[1]);
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const ROOT = path.join(require('node:os').tmpdir(), 'npm-reflink-no-such-project');
const sri = (n) => 'sha512-' + Buffer.alloc(64, n).toString('base64');
// A tree of Arborist-like nodes from `{ location: spec }`.
function tree(spec) {
  const root = { isRoot: true, isProjectRoot: true, path: ROOT, location: '', children: new Map(), package: {} };
  root.root = root;
  const nodes = new Map([['', root]]);
  for (const loc of Object.keys(spec).sort((a, b) => a.length - b.length)) {
    const s = spec[loc];
    const parent = nodes.get(loc.replace(/\/?node_modules\/(@[^/]+\/)?[^/]+$/, ''));
    const name = loc.slice(loc.lastIndexOf('node_modules/') + 'node_modules/'.length);
    const deps = (names) => Object.fromEntries((names || []).map((n) => [n, '*']));
    const node = {
      name, location: loc, path: path.join(ROOT, loc), parent, root, children: new Map(),
      integrity: s.integrity, resolved: s.resolved, inBundle: Boolean(s.inBundle),
      isLink: Boolean(s.isLink), inert: Boolean(s.inert), optional: false, dev: false,
      peer: false, devOptional: false,
      package: {
        name, dependencies: deps(s.deps), peerDependencies: deps(s.peers),
        scripts: s.scripts || {}, bundleDependencies: s.bundleDependencies, bin: s.bin,
      },
      get hasInstallScript() {
        const sc = this.package.scripts;
        return Boolean(sc.preinstall || sc.install || sc.postinstall);
      },
    };
    parent.children.set(name, node);
    nodes.set(loc, node);
  }
  return nodes;
}
const run = { install: 'node build.js' };
const ctx = (gate = () => true) => ({
  fs, path, crypto, config: () => ({ cli: {} }), scriptGate: () => gate, normalizeBin: null,
  toolchain: () => ({ npmVersion: '0.0.0' }),
});
// `kept`: locations an earlier install left in place, so this `rebuild` doesn't build them.
const plan = (nodes, { options = {}, trash = [], gate, kept = [] } = {}) => {
  const arb = { options };
  arb[Symbol.for('trashList')] = new Set(trash.map((loc) => path.join(ROOT, loc)));
  const building = [...nodes.values()].filter((n) => !kept.includes(n.location));
  return planExtractHookBuild(arb, building, ctx(gate)) || [];
};
const digest = (spec, loc = 'node_modules/p', opts) => {
  const found = plan(tree(spec), opts).find((c) => c.location === loc);
  return found ? found.key.subtree : null;
};
const base = {
  'node_modules/p': { integrity: sri(1), deps: ['d'], peers: ['missing-peer'], scripts: run },
  'node_modules/d': { integrity: sri(2), deps: ['e'] },
  'node_modules/e': { integrity: sri(3) },
};
const [candidate] = plan(tree(base));
const out = {
  base: digest(base),
  key: candidate && candidate.key,
  events: candidate && candidate.events,
  candidates: plan(tree(base)).map((c) => c.location),
  nested: digest({
    'node_modules/x': { integrity: sri(9) },
    'node_modules/x/node_modules/p': base['node_modules/p'],
    'node_modules/x/node_modules/d': base['node_modules/d'],
    'node_modules/e': base['node_modules/e'],
  }, 'node_modules/x/node_modules/p'),
  inertPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5), inert: true } }),
  installedPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5) } }),
  depRuns: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } }),
  depDenied: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { gate: (node) => node.location !== 'node_modules/d' },
  ),
  keptPlainDep: digest(base, 'node_modules/p', { kept: ['node_modules/d', 'node_modules/e'] }),
  keptBuiltDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'] },
  ),
  keptDeniedDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'], gate: (node) => node.location !== 'node_modules/d' },
  ),
  linkDep: digest({ ...base, 'node_modules/d': { isLink: true } }),
  gitDep: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], resolved: 'git+ssh://git@example.com/o/r.git#0123456789012345678901234567890123456789' } }),
  noIntegrity: digest({ ...base, 'node_modules/e': {} }),
  trashed: digest(base, 'node_modules/p', { trash: ['node_modules/p'] }),
  denied: digest(base, 'node_modules/p', { gate: () => false }),
  ignoreScripts: digest(base, 'node_modules/p', { options: { ignoreScripts: true } }),
  missingBin: digest({ ...base, 'node_modules/p': { ...base['node_modules/p'], bin: { p: 'cli.js' } } }),
  noScripts: plan(tree({ 'node_modules/e': { integrity: sri(3) } })).length,
  bundled: plan(tree({
    'node_modules/p': { integrity: sri(1), deps: ['b'], scripts: run },
    'node_modules/b': { integrity: sri(7), deps: ['c'], bundleDependencies: ['c'], scripts: run },
    'node_modules/b/node_modules/c': { inBundle: true, scripts: run },
  })).map((c) => c.location),
};
process.stdout.write(JSON.stringify(out));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = std::process::Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .env_remove("NPM_REFLINK_DEBUG")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let base = "bd45670e45bf859d877a1899c1bc509098daaeaf2d1382adddc0ce81bf834004";
    assert_eq!(r["base"], base, "{r}");
    assert_eq!(r["candidates"], json!(["node_modules/p"]));
    assert_eq!(r["events"], json!(["install"]));
    let sri1 = format!("sha512-{}", "AQEB".repeat(21) + "AQ==");
    assert_eq!(r["key"]["integrity"], sri1.as_str());
    assert_eq!(r["key"]["lockfileIntegrity"], sri1.as_str());
    assert_eq!(r["key"]["npmVersion"], "0.0.0");
    assert_eq!(r["key"]["config"], json!({ "cli": {} }));
    // The same graph placed elsewhere, or with a package npm doesn't install, digests the same.
    assert_eq!(r["nested"], base);
    assert_eq!(r["inertPeer"], base);
    assert_eq!(r["depDenied"], base, "a dependency whose scripts npm skips");
    assert_eq!(
        r["keptPlainDep"], base,
        "a kept dependency without install scripts"
    );
    // A changed graph digests differently.
    for name in ["installedPeer", "depRuns"] {
        assert!(r[name].is_string() && r[name] != base, "{name}: {r}");
    }
    // No candidate.
    // A kept dependency with install scripts: an earlier install may or may not have run them,
    // whatever the Script Policy says now.
    for name in [
        "keptBuiltDep",
        "keptDeniedDep",
        "linkDep",
        "gitDep",
        "noIntegrity",
        "trashed",
        "denied",
        "ignoreScripts",
        "missingBin",
    ] {
        assert!(r[name].is_null(), "{name}: {r}");
    }
    assert_eq!(r["noScripts"], 0);
    assert_eq!(
        r["bundled"],
        json!(["node_modules/p"]),
        "a bundler and its bundled children are never candidates"
    );
}

/// A preload that changes npm's loaded user config after the fact: `FAKE_CONFIG_VALUE=map` puts
/// a `Map` under `@stub:value`, a type npm's config never holds.
#[cfg(test)]
const CONFIG_STUB: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
let entry = '';
try {
  entry = fs.realpathSync(process.argv[1] || '');
} catch {}
if (entry.endsWith('/npm/bin/npm-cli.js') || entry.endsWith('/npm/lib/cli.js')) {
  const npmDir = path.dirname(path.dirname(entry));
  const Config = require(require.resolve('@npmcli/config', { paths: [npmDir] }));
  const load = Config.prototype.load;
  Config.prototype.load = async function stubLoad(...args) {
    const loaded = await load.apply(this, args);
    if (process.env.FAKE_CONFIG_VALUE === 'map') {
      this.data.get('user').raw['@stub:value'] = new Map([['k', 'v']]);
    }
    return loaded;
  };
}
"#;

/// A hosted Git dependency pinned to a commit comes from the host's tarball, or from a clone
/// when the tarball fails. The two hold different files here (`export-ignore`), so a record of
/// one source must never serve an install that would have used the other.
#[cfg(unix)]
#[test]
fn hosted_git_tarball_and_clone_fallback_never_stand_in_for_each_other() {
    use std::os::unix::fs::PermissionsExt as _;

    if !assert_npm_available() {
        return;
    }
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let h = Harness::new();
    let repos = h.path("repos");
    fs::create_dir_all(&repos).unwrap();
    let spec = bare_git_dependency(
        &repos,
        "hosted",
        &[
            (
                "package.json",
                "{\"name\":\"hosted\",\"version\":\"1.0.0\"}\n",
            ),
            ("index.js", "module.exports = 'hosted';\n"),
            ("extra.txt", "only in a clone\n"),
            (".gitattributes", "extra.txt export-ignore\n"),
        ],
    );
    let sha = spec.rsplit('#').next().unwrap().to_owned();
    let bare = repos.join("hosted.git");
    let archive = h.path("codeload.tgz");
    git(
        &bare,
        &[
            "archive",
            "--format=tar.gz",
            &format!("--prefix=hosted-{sha}/"),
            "-o",
            archive.to_str().unwrap(),
            &sha,
        ],
    );
    // GitHub URLs clone from the local bare repository instead.
    let git_config = h.path("gitconfig");
    fs::write(
        &git_config,
        format!(
            "[url \"file://{}\"]\n\tinsteadOf = https://github.com/fixture/hosted.git\n\
             \tinsteadOf = ssh://git@github.com/fixture/hosted.git\n\
             \tinsteadOf = git@github.com:fixture/hosted.git\n",
            bare.display()
        ),
    )
    .unwrap();
    let stub = h.path("codeload-stub.cjs");
    fs::write(&stub, CODELOAD_STUB).unwrap();
    let codeload_log = h.path("codeload.log");
    let codeload_requests = || {
        let n = fs::read_to_string(&codeload_log)
            .unwrap_or_default()
            .lines()
            .count();
        let _ = fs::remove_file(&codeload_log);
        n
    };
    let no_git = h.path("no-git");
    fs::create_dir_all(&no_git).unwrap();
    fs::write(
        no_git.join("git"),
        "#!/bin/sh\necho \"git disabled: $*\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(no_git.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let path_without_git = format!(
        "{}:{}",
        no_git.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let vanilla_options = node_options_for_hook(&stub);
    let hooked_options = format!("{} {vanilla_options}", node_options_for_hook(&h.hook));

    let allow_git = if npm_major_version().unwrap_or(0) >= 12 {
        "allow-git=all\n"
    } else {
        ""
    };
    let package_json = format!(
        "{{\n  \"name\": \"hosted-fixture\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {{\n    \
         \"hosted\": \"github:fixture/hosted#{sha}\"\n  }}\n}}\n"
    );
    let names = [
        "vanilla-tarball",
        "vanilla-clone",
        "clone-first",
        "tarball-after-clone",
        "tarball-hit",
        "clone-hit",
    ];
    let projects: Vec<PathBuf> = names
        .iter()
        .map(|name| {
            let dir = h.project(name, allow_git);
            fs::write(dir.join("package.json"), &package_json).unwrap();
            dir
        })
        .collect();
    let [
        vanilla_tarball,
        vanilla_clone,
        clone_first,
        tarball_after_clone,
        tarball_hit,
        clone_hit,
    ] = projects.as_slice()
    else {
        unreachable!()
    };

    // `failing_tarball` makes codeload answer 404, so pacote falls back to a clone; `git` is
    // `None` for a `git` that fails every call.
    let env = |failing_tarball: bool, git: bool| {
        let mut env: Vec<(&str, String)> = vec![
            ("GIT_CONFIG_GLOBAL", git_config.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("FAKE_CODELOAD_LOG", codeload_log.display().to_string()),
            ("FAKE_CODELOAD_TARBALL", archive.display().to_string()),
        ];
        if failing_tarball {
            env.push(("FAKE_CODELOAD_STATUS", "404".into()));
        }
        if !git {
            env.push(("PATH", path_without_git.clone()));
        }
        env
    };
    let vanilla = |project: &Path, args: &[&str], failing_tarball: bool| {
        let out = isolated_npm_cmd(project, h.tmp.path(), &project.with_extension("cache"))
            .envs(env(failing_tarball, true))
            .env("NODE_OPTIONS", &vanilla_options)
            .args(args)
            .output()
            .unwrap();
        assert_success("vanilla npm", args, &out);
    };
    let npm_cache = h.path("hooked-npm-cache");
    let hooked = |project: &Path, failing_tarball: bool, git: bool| {
        let env = env(failing_tarball, git);
        let mut pairs: Vec<(&str, &Path)> = env
            .iter()
            .map(|(name, value)| (*name, Path::new(value.as_str())))
            .collect();
        pairs.push(("NODE_OPTIONS", Path::new(&hooked_options)));
        // The same npm cache path every time, emptied first: the path is part of the key.
        let _ = fs::remove_dir_all(&npm_cache);
        pairs.push(("npm_config_cache", &npm_cache));
        // Without the prefetch, which would prepare a Git dependency on the Fast-Path, npm
        // prepares it through the Extract Hook.
        pairs.push(("NPM_REFLINK_PREFETCH", Path::new("0")));
        stderr(&h.hooked_with(project, &["ci"], &pairs))
    };
    let has_extra = |project: &Path| project.join("node_modules/hosted/extra.txt").is_file();

    // Vanilla npm: the tarball leaves out `extra.txt`, the clone fallback keeps it.
    vanilla(vanilla_tarball, &["install"], false);
    assert_eq!(
        codeload_requests(),
        2,
        "manifest and extract each fetch the tarball"
    );
    for project in &projects[1..] {
        fs::copy(
            vanilla_tarball.join("package-lock.json"),
            project.join("package-lock.json"),
        )
        .unwrap();
    }
    fs::remove_dir_all(vanilla_tarball.join("node_modules")).unwrap();
    vanilla(vanilla_tarball, &["ci"], false);
    vanilla(vanilla_clone, &["ci"], true);
    codeload_requests();
    assert!(!has_extra(vanilla_tarball));
    assert!(has_extra(vanilla_clone));

    // The tarball fails, npm clones, and the result is recorded as the clone's.
    let log = hooked(clone_first, true, true);
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 1, "{log}");
    assert_eq!(codeload_requests(), 1, "{log}");
    wait_for_git_records(&h.store, 1);
    assert_eq!(git_record_count(&h.store), 1, "{log}");
    assert!(has_extra(clone_first));
    assert_project_matches(vanilla_clone, clone_first);

    // The tarball works again: the clone's record must not serve this install. The probe and
    // npm's own download are the only requests, and nothing clones.
    let log = hooked(tarball_after_clone, false, false);
    assert!(
        !has_extra(tarball_after_clone),
        "served the clone's files: {log}"
    );
    assert_project_matches(vanilla_tarball, tarball_after_clone);
    assert_eq!(
        count(&log, "hook git miss (not-recorded for tarball)"),
        1,
        "{log}"
    );
    assert_eq!(codeload_requests(), 2, "{log}");
    assert!(!log.contains("git disabled"), "{log}");
    wait_for_git_records(&h.store, 2);
    assert_eq!(git_record_count(&h.store), 2, "{log}");

    // Each source now has a record, and each install gets the one pacote would have used, on
    // the Fast-Path Install after the same probe.
    let log = hooked(tarball_hit, false, false);
    assert!(log.contains("hook git probes: 1 in "), "{log}");
    assert!(log.contains("fast-path status=done "), "{log}");
    assert!(!has_extra(tarball_hit), "served the clone's files: {log}");
    assert_eq!(codeload_requests(), 1, "only the probe: {log}");
    assert_project_matches(vanilla_tarball, tarball_hit);

    let log = hooked(clone_hit, true, false);
    assert!(log.contains("hook git probes: 1 in "), "{log}");
    assert!(log.contains("fast-path status=done "), "{log}");
    assert!(has_extra(clone_hit), "served the tarball's files: {log}");
    assert!(!log.contains("git disabled"), "{log}");
    assert_eq!(codeload_requests(), 1, "only the probe: {log}");
    assert_project_matches(vanilla_clone, clone_hit);
    assert_store_pristine(&h.store);
}
