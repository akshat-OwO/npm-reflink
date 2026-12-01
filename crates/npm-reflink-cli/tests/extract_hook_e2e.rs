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
#[cfg(test)]
fn start_packument_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
        for pkg in fixture_packages() {
            let mut manifest = pkg.manifest.clone();
            manifest["name"] = json!(pkg.name);
            manifest["version"] = json!(pkg.version);
            manifest["license"] = json!("MIT");
            let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
            let mut files: Vec<(&str, &[u8], u32)> = vec![("package.json", &package_json, 0o644)];
            files.extend(pkg.files.iter().copied());
            let (tgz, integrity) = build_tgz(&files);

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
        cmd.args(args);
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
            hooked_npm_cmd(
                project,
                self.tmp.path(),
                &cache,
                &self.store,
                &self.hook,
                true,
            )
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

    fn store_entry_count(&self) -> usize {
        let entries = self.store.join("v2/entries");
        let Ok(shards) = fs::read_dir(entries) else {
            return 0;
        };
        shards
            .map(|shard| {
                fs::read_dir(shard.unwrap().path())
                    .unwrap()
                    .filter(|e| {
                        !e.as_ref()
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with('.')
                    })
                    .count()
            })
            .sum()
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

/// Asserts Store Entries stay read-only and pristine: no lifecycle script output was ingested.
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
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                assert_eq!(
                    meta.permissions().mode() & 0o222,
                    0,
                    "Store Entry path `{}` is writable",
                    path.display()
                );
            }
            if meta.is_dir() {
                walk(&path);
            }
        }
    }
    for shard in fs::read_dir(store.join("v2/entries")).unwrap() {
        for entry in fs::read_dir(shard.unwrap().path()).unwrap() {
            walk(&entry.unwrap().path());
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

    // A second project with an empty npm cache is served entirely from the Package Store.
    let out = h.hooked(&second, INSTALL_ARGS);
    let log = stderr(&out);
    assert_eq!(count(&log, "hook extract hit (store"), 7, "{log}");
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

    // `npm ci` from the lockfile is ineligible for the Fast-Path under `linked` and is served
    // by the Extract Hook.
    let ci_hooked = h.project("ci-hooked", linked);
    let ci_vanilla = h.project("ci-vanilla", linked);
    for dir in [&ci_hooked, &ci_vanilla] {
        for file in ["package.json", "package-lock.json"] {
            fs::copy(vanilla.join(file), dir.join(file)).unwrap();
        }
    }
    let log = stderr(&h.hooked(&ci_hooked, &["ci"]));
    assert!(
        log.contains("hook extract hook: hits=3 misses=0 bypassed=0"),
        "{log}"
    );
    h.vanilla(&ci_vanilla, &["ci"]);
    assert_project_matches(&ci_vanilla, &ci_hooked);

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

    for mode in ["crash", "hang"] {
        let wrapper = h.path(&format!("npm-reflink-{mode}"));
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = worker ]; then exec node '{}' {mode} '{}' \"$@\"; fi\nexec '{}' \"$@\"\n",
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
                .env("NPM_REFLINK_BIN", &wrapper)
                .env("FAKE_WORKER_LOG", &fake_log)
                .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "300");
            cmd.output().unwrap()
        };
        assert_success(mode, INSTALL_ARGS, &out);
        let log = stderr(&out);
        let fake_events = fs::read_to_string(&fake_log).unwrap();
        assert!(log.contains("extract worker unavailable"), "{mode}: {log}");
        match mode {
            "crash" => {
                assert!(fake_events.contains("served 1"), "{fake_events}");
                assert!(fake_events.contains("crash"), "{fake_events}");
                // The hook notices the crash through whichever comes first: the exit event, or
                // EPIPE when writing the next request to the dead worker.
                assert!(
                    log.contains("worker exited with SIGKILL") || log.contains("stdin EPIPE"),
                    "{log}"
                );
            }
            _ => {
                assert!(fake_events.contains("staged"), "{fake_events}");
                assert!(log.contains("timed out after 300ms"), "{log}");
            }
        }
        assert_project_matches(&vanilla, &project);

        let pid: i32 = fake_events
            .lines()
            .find_map(|l| l.strip_prefix("start pid="))
            .unwrap()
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
    let hooked = |dir: &Path, cache: &Path| {
        let out = hooked_npm_cmd(dir, tmp.path(), cache, &store, &hook, true)
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_success("hooked npm", &["ci"], &out);
        stderr(&out)
    };

    // One npm cache for every hooked install, as on a developer's machine.
    let cache = tmp.path().join("npm-cache");

    // 1. With registry B, npm rewrites A's URL and fetches B's tarball; the Extract Hook records
    //    its SHA-512 under B's URL, and npm caches the tarball under B's URL.
    let one = project("one", &b);
    let log = hooked(&one, &cache);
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

    // 3. Neither the memo nor npm's cache has anything for A's URL, so npm installs A's tarball,
    //    though B's SHA-512 and blob are on hand.
    let switched = project("switched", &a);
    let log = hooked(&switched, &cache);
    assert!(
        log.contains(
            "fast-path status=fallback reason=\"missing integrity for `node_modules/swap-pkg`: \
             no integrity memo, and no cached tarball for its `resolved` URL\""
        ),
        "{log}"
    );
    assert_project_matches(&vanilla, &switched);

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
