use super::*;

#[cfg(test)]
struct FixturePkg {
    name: &'static str,
    version: &'static str,
    manifest: Value,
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
                ("scripts/owner.sh", b"#!/bin/sh\necho owner\n", 0o744),
            ],
        },
        FixturePkg {
            name: "fresh-bundled",
            version: "1.0.0",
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

#[cfg(test)]
fn store_entries(store: &Path) -> Vec<(String, PathBuf)> {
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    store_entry_dirs(store)
        .into_iter()
        .map(|entry| (name(entry.parent().unwrap()) + &name(&entry), entry))
        .collect()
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
pub(super) struct Harness {
    pub(super) tmp: npm_reflink_testing::TempDir,
    registry: LocalTarballRegistry,
    pub(super) hook: PathBuf,
    pub(super) store: PathBuf,
}

#[cfg(test)]
impl Harness {
    pub(super) fn new() -> Self {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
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

    pub(super) fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    pub(super) fn project(&self, name: &str, npmrc_extra: &str) -> PathBuf {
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

    pub(super) fn hooked(&self, project: &Path, args: &[&str]) -> Output {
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
        cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0").args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        let out = cmd.output().unwrap();
        assert_ok(&out, &format!("{} {:?}", "hooked npm", args));
        out
    }

    pub(super) fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let cache = project.with_extension("cache");
        let out = isolated_npm_cmd(project, self.tmp.path(), &cache)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&out, &format!("{} {:?}", "vanilla npm", args));
        out
    }

    pub(super) fn store_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| !is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    pub(super) fn built_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
}

#[cfg(test)]
pub(super) fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[cfg(test)]
pub(super) fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_project_parity(vanilla, actual, &[], &actual.display().to_string());
    assert_eq!(
        fs::read_to_string(actual.join("package.json")).unwrap(),
        fs::read_to_string(vanilla.join("package.json")).unwrap(),
        "package.json differs from vanilla npm in `{}`",
        actual.display()
    );
}

#[cfg(test)]
pub(super) fn assert_store_pristine(store: &Path) {
    fn walk(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(
                path.file_name().unwrap(),
                "built.txt",
                "lifecycle script output leaked into the store: `{}`",
                path.display()
            );
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                walk(&path);
            }
        }
    }
    #[cfg(unix)]
    {
        let writable = assert_store_entries_published(store);
        let clone_supported = cfg!(target_os = "macos")
            && npm_reflink_fs::probe(store, store).is_ok_and(|c| c.clone_supported);
        assert_eq!(
            writable > 0,
            clone_supported,
            "only a clonefile store publishes writable Store Entries"
        );
    }
    for (hex, path) in store_entries(store) {
        if !is_built_entry(&path, &hex) {
            walk(&path);
        }
    }
}

#[cfg(test)]
pub(super) const INSTALL_ARGS: &[&str] = &[
    "install",
    "fresh-pkg@1.0.0",
    "@fresh/scoped",
    "fresh-scripted",
    "fresh-arraybin",
    "fresh-bindir",
    "fresh-bundled",
];
