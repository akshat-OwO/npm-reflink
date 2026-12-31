use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use npm_reflink_testing::TempDir;
use serde_json::json;
use sha1::{Digest as _, Sha1};
use sha2::Sha512;

use super::*;
use crate::{
    cacache::{content_path, index_bucket_path},
    json_format::JsonFormat,
    packument_index::PackumentIndexStore,
    store::Integrity,
};

mod bundles;
mod names;
mod overridden_peers;
mod peers;

type Installed<'a> = &'a [(&'a str, &'a str)];

const NOW_MS: u64 = 1_800_000_000_000;
const FULL_DOCUMENT: &str = "application/json";
const MAX_AGE: &str = "public, max-age=300";

struct TestRegistry;

impl RegistryRules for TestRegistry {
    fn owns_tarball(&self, _name: &str, url: &str) -> bool {
        url.starts_with("https://registry.test/")
    }

    fn engines_ok(&mut self, engines: &Value) -> Option<bool> {
        Some(engines.get("node") != Some(&json!(">=99")))
    }
}

struct Response<'a> {
    age_ms: u64,
    cache_control: &'a str,
    accept: &'a str,
    is_indexed: bool,
}

const FRESH: Response<'static> = Response {
    age_ms: 1_000,
    cache_control: MAX_AGE,
    accept: FULL_DOCUMENT,
    is_indexed: true,
};

struct NpmCache {
    root: TempDir,
    peers: PeerRules,
    downloads_without_dependents: bool,
}

impl NpmCache {
    fn holding(packages: &Value) -> Self {
        let cache = Self {
            root: TempDir::new().unwrap(),
            peers: PeerRules {
                are_edges: true,
                are_strict: false,
            },
            downloads_without_dependents: true,
        };
        for (name, versions) in packages.as_object().unwrap() {
            cache.store(name, versions, &FRESH);
        }
        cache
    }

    fn cacache_dir(&self) -> PathBuf {
        self.root.path().join("_cacache")
    }

    fn store(&self, name: &str, versions: &Value, response: &Response<'_>) {
        let versions: Map<String, Value> = versions
            .as_object()
            .unwrap()
            .iter()
            .map(|(version, fields)| (version.clone(), manifest(name, version, fields)))
            .collect();
        let latest = versions.keys().rfind(|version| !version.contains('-'));
        let packument = json!({
            "name": name,
            "dist-tags": { "latest": latest },
            "versions": versions,
        });
        self.store_body(name, &serde_json::to_vec(&packument).unwrap(), response);
    }

    fn store_body(&self, name: &str, body: &[u8], response: &Response<'_>) {
        let integrity = Integrity::from_sha512_bytes(Sha512::digest(body).into());
        write(&content_path(&self.cacache_dir(), &integrity), body);
        if response.is_indexed {
            PackumentIndexStore::new(&self.root.path().join("store"))
                .build_from_cacache(&self.cacache_dir(), &integrity, false)
                .unwrap();
        }

        let url = format!("https://registry.test/{name}");
        let key = format!("make-fetch-happen:request-cache:{url}");
        let line = json!({
            "key": key,
            "integrity": integrity.to_sri(),
            "metadata": {
                "time": NOW_MS - response.age_ms,
                "url": url,
                "reqHeaders": { "accept": response.accept },
                "resHeaders": { "cache-control": response.cache_control },
                "options": { "compress": true },
            },
        })
        .to_string();
        let hash: String = Sha1::digest(line.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let bucket = index_bucket_path(&self.cacache_dir(), &key);
        write(&bucket, format!("\n{hash}\t{line}").as_bytes());
    }

    fn resolve(&self, root: &Value, lockfile: Option<&str>) -> Result<String, LeftToArborist> {
        self.resolve_fully(root, lockfile)
            .map(|resolved| resolved.lockfile)
    }

    fn resolve_fully(
        &self,
        root: &Value,
        lockfile: Option<&str>,
    ) -> Result<Resolved, LeftToArborist> {
        resolve_lockfile(
            Project {
                name: "project",
                ci: false,
                path: Path::new("/project"),
                root_entry: root.as_object().unwrap().clone(),
                root_names: serde_json::from_str(&root.to_string()).unwrap(),
                peers: self.peers,
                lockfile,
                format: &JsonFormat::default(),
                downloads_without_dependents: self.downloads_without_dependents,
            },
            &Caches {
                store_root: &self.root.path().join("store"),
                cacache_dir: &self.cacache_dir(),
                now_ms: NOW_MS,
                packument_url: &|name| Some(format!("https://registry.test/{name}")),
            },
            &mut TestRegistry,
        )
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn manifest(name: &str, version: &str, fields: &Value) -> Value {
    let digest = Sha512::digest(format!("{name}@{version}").as_bytes());
    let mut manifest = json!({
        "name": name,
        "version": version,
        "dist": {
            "tarball": format!("https://registry.test/{name}/-/{name}-{version}.tgz"),
            "integrity": Integrity::from_sha512_bytes(digest.into()).to_sri(),
        },
    });
    for (key, value) in fields.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    manifest
}

fn listed(lockfile: &str) -> BTreeMap<String, String> {
    let lockfile: Value = serde_json::from_str(lockfile).unwrap();
    let packages = lockfile["packages"].as_object().unwrap();
    packages
        .iter()
        .filter(|(location, _)| !location.is_empty())
        .map(|(location, entry)| {
            let marks: String = ["dev", "optional", "devOptional"]
                .iter()
                .filter(|mark| entry.get(**mark).is_some())
                .map(|mark| format!(" {mark}"))
                .collect();
            let version = entry["version"].as_str().unwrap();
            let location = location.replace("node_modules/", "");
            (location, format!("{version}{marks}"))
        })
        .collect()
}

fn expected(packages: Installed<'_>) -> BTreeMap<String, String> {
    packages
        .iter()
        .map(|(location, version)| ((*location).to_owned(), (*version).to_owned()))
        .collect()
}

fn world() -> Value {
    json!({
        "app": {
            "1.0.0": { "dependencies": { "lib": "^1.0.0" } },
            "2.0.0": { "dependencies": { "lib": "^2.0.0" } },
        },
        "lib": { "1.0.0": {}, "1.1.0": {}, "2.0.0": {} },
        "loop": { "1.0.0": { "dependencies": { "pool": "*" } } },
        "pool": { "1.0.0": { "dependencies": { "loop": "^1.0.0" } } },
        "tool": {
            "1.0.0": {},
            "1.1.0": { "engines": { "node": ">=99" } },
            "1.2.0": { "deprecated": "broken" },
            "2.0.0-beta.1": {},
        },
        "maybe": {
            "1.0.0": {
                "dependencies": { "lib": "^1.0.0" },
                "optionalDependencies": { "lib": "^1.0.0", "tool": "1.0.0" },
            },
        },
    })
}

#[test]
fn a_project_without_a_lockfile_gets_npms_tree() {
    let cache = NpmCache::holding(&world());
    let cases: &[(&str, Value, Installed<'_>)] = &[
        ("no dependencies", json!({}), &[]),
        (
            "a conflicting version is nested",
            json!({ "dependencies": { "app": "^1.0.0", "lib": "^2.0.0" } }),
            &[("app", "1.0.0"), ("app/lib", "1.1.0"), ("lib", "2.0.0")],
        ),
        (
            "a shared version is hoisted",
            json!({ "dependencies": { "app": "^1.0.0", "lib": "^1.0.0" } }),
            &[("app", "1.0.0"), ("lib", "1.1.0")],
        ),
        (
            "a cycle ends",
            json!({ "dependencies": { "loop": "latest" } }),
            &[("loop", "1.0.0"), ("pool", "1.0.0")],
        ),
        (
            "a deprecated version and one for another node lose to an older one",
            json!({ "dependencies": { "tool": "^1.0.0" } }),
            &[("tool", "1.0.0")],
        ),
        (
            "a deprecated version wins over one for another node",
            json!({ "dependencies": { "tool": ">=1.1.0" } }),
            &[("tool", "1.2.0")],
        ),
        (
            "only a range that names a prerelease gets one",
            json!({ "dependencies": { "tool": ">=2.0.0-beta.0" } }),
            &[("tool", "2.0.0-beta.1")],
        ),
        (
            "packages are marked by who needs them",
            json!({
                "devDependencies": { "app": "1.0.0" },
                "optionalDependencies": { "maybe": "*" },
            }),
            &[
                ("app", "1.0.0 dev"),
                ("lib", "1.1.0 devOptional"),
                ("maybe", "1.0.0 optional"),
                ("tool", "1.0.0 optional"),
            ],
        ),
    ];
    for (case, root, packages) in cases {
        let lockfile = cache.resolve(root, None).expect(case);
        assert_eq!(listed(&lockfile), expected(packages), "{case}");
    }
}

#[test]
fn an_outdated_lockfile_changes_only_where_the_manifest_did() {
    let cache = NpmCache::holding(&json!({
        "app": { "1.0.0": { "dependencies": { "lib": "^1.0.0" } } },
        "lib": { "1.0.0": {} },
    }));
    let before = json!({ "dependencies": { "app": "^1.0.0", "lib": "^1.0.0" } });
    let lockfile = cache.resolve(&before, None).unwrap();
    let cache = NpmCache::holding(&world());
    let cases: &[(&str, Value, Installed<'_>)] = &[
        (
            "a kept version stays although a newer one exists",
            json!({ "dependencies": { "app": "^1.0.0", "lib": "^1.0.0", "pool": "1.0.0" } }),
            &[
                ("app", "1.0.0"),
                ("lib", "1.0.0"),
                ("loop", "1.0.0"),
                ("pool", "1.0.0"),
            ],
        ),
        (
            "an upgrade nests what the others still need",
            json!({ "dependencies": { "app": "^1.0.0", "lib": "^2.0.0" } }),
            &[("app", "1.0.0"), ("app/lib", "1.1.0"), ("lib", "2.0.0")],
        ),
        (
            "a package that nothing needs is dropped",
            json!({ "dependencies": { "lib": "1.0.0" } }),
            &[("lib", "1.0.0")],
        ),
        ("the last dependency is removed", json!({}), &[]),
    ];
    for (case, root, packages) in cases {
        let saved = cache.resolve(root, Some(&lockfile)).expect(case);
        assert_eq!(listed(&saved), expected(packages), "{case}");
    }

    let nested = json!({ "dependencies": { "app": "^1.0.0", "lib": "^2.0.0" } });
    let nested = cache.resolve(&nested, None).unwrap();
    let saved = cache.resolve(&before, Some(&nested)).unwrap();
    assert_eq!(
        listed(&saved),
        expected(&[("app", "1.0.0"), ("lib", "1.1.0")]),
        "a downgrade shares the nested version again"
    );
}

#[test]
fn what_the_resolver_does_not_model_is_left_to_arborist() {
    let cache = NpmCache::holding(&json!({
        "needs-git": { "1.0.0": { "dependencies": { "lib": "github:some/lib" } } },
        "elsewhere": { "1.0.0": { "dist": {
            "tarball": "https://cdn.test/elsewhere-1.0.0.tgz",
            "integrity": Integrity::from_sha512_bytes([7; 64]).to_sri(),
        } } },
        "sha1-only": { "1.0.0": { "dist": {
            "tarball": "https://registry.test/sha1-only-1.0.0.tgz",
            "shasum": "da39a3ee5e6b4b0d3255bfef95601890afd80709",
        } } },
        "lib": { "1.0.0": {} },
    }));
    let responses = [
        (
            "stale",
            Response {
                age_ms: 301_000,
                ..FRESH
            },
        ),
        (
            "stale-soon",
            Response {
                age_ms: 295_000,
                ..FRESH
            },
        ),
        (
            "no-cache",
            Response {
                cache_control: "no-cache, max-age=300",
                ..FRESH
            },
        ),
        (
            "no-max-age",
            Response {
                cache_control: "public",
                ..FRESH
            },
        ),
        (
            "other-accept",
            Response {
                accept: "text/html",
                ..FRESH
            },
        ),
        (
            "no-index",
            Response {
                is_indexed: false,
                ..FRESH
            },
        ),
    ];
    for (name, response) in &responses {
        cache.store(name, &json!({ "1.0.0": {} }), response);
    }

    let cases = [
        ("stale", "*", "no fresh packument"),
        ("stale-soon", "*", "no fresh packument"),
        ("no-cache", "*", "no fresh packument"),
        ("no-max-age", "*", "no fresh packument"),
        ("other-accept", "*", "no fresh packument"),
        ("not-cached", "*", "no fresh packument"),
        ("no-index", "*", "no usable Packument Index"),
        ("lib", "^9.0.0", "can be picked"),
        ("lib", "next", "can be picked"),
        ("lib", "npm:other@1", "no fresh packument for `other`"),
        ("lib", "npm:other/lib", "isn't a plain registry spec"),
        ("lib", "npm:other@npm:lib@1", "isn't a plain registry spec"),
        ("lib", "file:../lib", "isn't a plain registry spec"),
        (
            "lib",
            "https://cdn.test/lib.tgz",
            "isn't a plain registry spec",
        ),
        ("lib", "some/lib", "isn't a plain registry spec"),
        ("Lib", "*", "no fresh packument for `Lib`"),
        ("li b", "*", "a dependency name outside the plain ones"),
        ("needs-git", "*", "isn't a plain registry spec"),
        ("elsewhere", "*", "a tarball outside its registry"),
        ("sha1-only", "*", "no tarball URL or integrity"),
    ];
    for (name, spec, reason) in cases {
        let root = json!({ "dependencies": { name: spec } });
        let left = cache.resolve(&root, None).map_err(|why| why.to_string());
        assert!(
            left.as_ref().is_err_and(|why| why.contains(reason)),
            "{name}@{spec}: {left:?}"
        );
    }
}
