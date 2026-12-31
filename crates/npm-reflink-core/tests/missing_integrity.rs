#![cfg(test)]

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use npm_reflink_core::{
    cacache::{REQUEST_CACHE_KEY_PREFIX, content_path, index_bucket_path, sha1_content_path},
    eligibility::{
        DerivedIntegrity, Eligibility, IneligibleReason, IntegrityDirs, IntegrityFetch, NpmRuntime,
        Plan, PlannedNodeKind, Platform, TarballSource, evaluate_dir_with_integrity_dirs,
    },
    integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest},
    store::Integrity,
};
use npm_reflink_testing::TempDir;
use sha1::Sha1;
use sha2::{Digest as _, Sha512};

const SCOPED_REGISTRY: &str = "https://npm.example.com/private/";

fn sha512_of(bytes: &[u8]) -> Integrity {
    Integrity::from_sha512_bytes(Sha512::digest(bytes).into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn put_cacache(cacache: &Path, url: &str, bytes: &[u8]) {
    let integrity = sha512_of(bytes);
    let blob = content_path(cacache, &integrity);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, bytes).unwrap();
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{url}");
    let json =
        serde_json::json!({ "key": key, "integrity": integrity.to_sri(), "time": 1 }).to_string();
    let bucket = index_bucket_path(cacache, &key);
    fs::create_dir_all(bucket.parent().unwrap()).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(bucket)
        .unwrap();
    write!(file, "\n{}\t{json}", hex(&Sha1::digest(json.as_bytes()))).unwrap();
}

fn put_packument(cacache: &Path, url: &str, version: &str, dist: serde_json::Value) {
    let doc = serde_json::json!({
        "name": "x",
        "versions": { version: { "version": version, "dist": dist } }
    });
    put_cacache(cacache, url, doc.to_string().as_bytes());
}

struct Project {
    _temp: TempDir,
    dir: PathBuf,
    store: PathBuf,
    cacache: PathBuf,
}

impl Project {
    fn dirs(&self) -> IntegrityDirs {
        IntegrityDirs {
            store_dir: Some(self.store.clone()),
            cacache_dir: Some(self.cacache.clone()),
            ..IntegrityDirs::default()
        }
    }

    fn evaluate(&self) -> (Eligibility, usize) {
        self.evaluate_dirs(&self.dirs())
    }

    fn evaluate_dirs(&self, dirs: &IntegrityDirs) -> (Eligibility, usize) {
        let runtime = NpmRuntime {
            node_exec_path: "/nonexistent-npm-reflink/bin/node".into(),
            npm_dir: "/nonexistent-npm-reflink/lib/node_modules/npm".into(),
            node_version: Some("v22.0.0".to_owned()),
        };
        let evaluated = evaluate_dir_with_integrity_dirs(
            &self.dir,
            Some("ci"),
            &[],
            Platform::new("darwin", "arm64", None::<String>),
            &BTreeMap::new(),
            None,
            Some(&runtime),
            dirs,
        );
        (evaluated.decision, evaluated.integrity_lookup.total())
    }
}

fn project(npmrc: &str) -> Project {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("app");
    fs::create_dir_all(&dir).unwrap();
    let deps = serde_json::json!({
        "plain": "1.0.0", "@scope/pkg": "1.0.0", "old": "1.0.0", "bare": "1.0.0", "pinned": "1.0.0"
    });
    fs::write(
        dir.join("package.json"),
        serde_json::json!({ "name": "app", "version": "1.0.0", "dependencies": deps }).to_string(),
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": deps },
            "node_modules/plain": { "version": "1.0.0" },
            "node_modules/@scope/pkg": { "version": "1.0.0" },
            "node_modules/old": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/old/-/old-1.0.0.tgz",
                "integrity": Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri()
            },
            "node_modules/bare": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/bare/-/bare-1.0.0.tgz"
            },
            "node_modules/pinned": {
                "version": "1.0.0",
                "integrity": sha512_of(b"pinned").to_sri()
            }
        }
    });
    fs::write(dir.join("package-lock.json"), lock.to_string()).unwrap();
    fs::write(dir.join(".npmrc"), npmrc).unwrap();
    Project {
        store: temp.path().join("store"),
        cacache: temp.path().join("_cacache"),
        _temp: temp,
        dir,
    }
}

fn fill_sources(p: &Project) {
    put_packument(
        &p.cacache,
        "https://registry.npmjs.org/plain",
        "1.0.0",
        serde_json::json!({
            "integrity": sha512_of(b"plain").to_sri(),
            "shasum": hex(&Sha1::digest(b"plain")),
            "tarball": "https://registry.npmjs.org/plain/-/plain-1.0.0.tgz"
        }),
    );
    put_packument(
        &p.cacache,
        "https://npm.example.com/private/@scope%2fpkg",
        "1.0.0",
        serde_json::json!({ "integrity": sha512_of(b"scoped").to_sri() }),
    );
    let sha1 = Sha1Digest(Sha1::digest(b"old tarball").into());
    let blob = sha1_content_path(&p.cacache, &sha1.0);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(blob, b"old tarball").unwrap();
    IntegrityMemo::new(&p.store)
        .put(
            &MemoKey::Tarball("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz"),
            FoundIntegrity {
                sha512: sha512_of(b"bare"),
                sha1: None,
            },
        )
        .unwrap();
}

fn kinds(plan: &Plan) -> BTreeMap<&str, &PlannedNodeKind> {
    plan.nodes
        .iter()
        .map(|n| (n.path.as_str(), &n.kind))
        .collect()
}

#[test]
fn entries_without_sha512_are_eligible_with_local_sources() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    fill_sources(&p);
    let (decision, lookups) = p.evaluate();
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    assert_eq!(lookups, 4);
    let kinds = kinds(&plan);
    let pkg = |integrity: Integrity, resolved: Option<&str>, derived| PlannedNodeKind::Package {
        integrity: integrity.to_sri(),
        resolved: resolved.map(str::to_owned),
        derived,
    };
    let old_sha1 = Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri();
    assert_eq!(
        kinds["node_modules/plain"],
        &pkg(
            sha512_of(b"plain"),
            None,
            Some(DerivedIntegrity {
                lockfile: None,
                sha1: Some(Sha1Digest(Sha1::digest(b"plain").into()).to_sri()),
            })
        )
    );
    assert_eq!(
        kinds["node_modules/@scope/pkg"],
        &pkg(
            sha512_of(b"scoped"),
            None,
            Some(DerivedIntegrity {
                lockfile: None,
                sha1: None,
            })
        )
    );
    assert_eq!(
        kinds["node_modules/old"],
        &pkg(
            sha512_of(b"old tarball"),
            Some("https://registry.npmjs.org/old/-/old-1.0.0.tgz"),
            Some(DerivedIntegrity {
                lockfile: Some(old_sha1.clone()),
                sha1: Some(old_sha1),
            })
        )
    );
    assert_eq!(
        kinds["node_modules/bare"],
        &pkg(
            sha512_of(b"bare"),
            Some("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz"),
            Some(DerivedIntegrity {
                lockfile: None,
                sha1: None,
            })
        )
    );
    assert_eq!(
        kinds["node_modules/pinned"],
        &pkg(sha512_of(b"pinned"), None, None)
    );

    fs::remove_dir_all(&p.cacache).unwrap();
    assert!(matches!(p.evaluate().0, Eligibility::Eligible(_)));
}

#[test]
fn an_empty_store_and_cache_fall_back_at_the_first_entry_that_needs_a_lookup() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    let (decision, lookups) = p.evaluate();
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity {
            path: "node_modules/@scope/pkg".to_owned(),
            detail: "no integrity memo, and no cached packument".to_owned(),
        })
    );
    assert_eq!(lookups, 1);
}

#[test]
fn misses_with_resolved_are_fetched_when_the_run_can_prefetch() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    fill_sources(&p);
    fs::remove_dir_all(p.cacache.join("content-v2").join("sha1")).unwrap();
    fs::remove_dir_all(&p.store).unwrap();
    let fetching = IntegrityDirs {
        fetch_misses: true,
        ..p.dirs()
    };
    let Eligibility::Eligible(plan) = p.evaluate_dirs(&fetching).0 else {
        panic!("expected eligible");
    };
    let old_sha1 = Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri();
    let fetches: Vec<(&str, &IntegrityFetch)> = plan
        .integrity_fetches
        .iter()
        .map(|(loc, fetch)| (loc.as_str(), fetch))
        .collect();
    assert_eq!(fetches.len(), 2);
    assert_eq!(fetches[0].0, "node_modules/bare");
    assert_eq!(fetches[0].1.integrity, None);
    assert!(matches!(
        fetches[0].1.reason,
        IneligibleReason::MissingIntegrity { .. }
    ));
    assert_eq!(fetches[1].0, "node_modules/old");
    assert_eq!(fetches[1].1.integrity.as_deref(), Some(old_sha1.as_str()));
    assert!(matches!(
        fetches[1].1.reason,
        IneligibleReason::UnsupportedIntegrity { .. }
    ));
    let kinds = kinds(&plan);
    assert!(!kinds.contains_key("node_modules/old") && !kinds.contains_key("node_modules/bare"));
    assert!(kinds.contains_key("node_modules/plain"));

    assert!(matches!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity { ref path, .. })
            if path == "node_modules/bare"
    ));
}

fn sources_to_fetch(p: &Project) -> Vec<(String, TarballSource)> {
    let fetching = IntegrityDirs {
        fetch_misses: true,
        ..p.dirs()
    };
    let decision = p.evaluate_dirs(&fetching).0;
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    plan.integrity_fetches
        .into_iter()
        .map(|(loc, fetch)| (loc, fetch.source))
        .collect()
}

#[test]
fn misses_without_resolved_ask_the_registry_npm_would_ask() {
    let npmrc = format!("@scope:registry={SCOPED_REGISTRY}\n");
    let packument = |url: &str| TarballSource::Packument {
        url: url.to_owned(),
        version: "1.0.0".to_owned(),
    };
    let without_resolved = |p: &Project| {
        let mut sources = sources_to_fetch(p);
        sources.retain(|(_, source)| matches!(source, TarballSource::Packument { .. }));
        sources
    };
    let both = [
        (
            "node_modules/@scope/pkg".to_owned(),
            packument("https://npm.example.com/private/@scope%2fpkg"),
        ),
        (
            "node_modules/plain".to_owned(),
            packument("https://registry.npmjs.org/plain"),
        ),
    ];
    assert_eq!(without_resolved(&project(&npmrc)), both, "empty cache");

    let outdated = project(&npmrc);
    for (url, version) in [
        ("https://npm.example.com/private/@scope%2fpkg", "0.9.0"),
        ("https://registry.npmjs.org/plain", "1.0.0"),
    ] {
        put_packument(
            &outdated.cacache,
            url,
            version,
            serde_json::json!({ "integrity": sha512_of(b"plain").to_sri() }),
        );
    }
    assert_eq!(
        without_resolved(&outdated),
        both[..1],
        "cached packument without the version"
    );
}

#[test]
fn an_entry_listed_over_http_is_fetched_where_npm_fetches_it() {
    const LISTED: &str = "http://registry.npmjs.org/old/-/old-1.0.0.tgz";
    for (npmrc, rewritten) in [
        ("", Some("https://registry.npmjs.org/old/-/old-1.0.0.tgz")),
        ("registry=https://mirror.example.com/\n", None),
    ] {
        let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n{npmrc}"));
        let lockfile = p.dir.join("package-lock.json");
        let lock = fs::read_to_string(&lockfile).unwrap();
        let https = "https://registry.npmjs.org/old/-/old-1.0.0.tgz";
        assert!(lock.contains(https));
        fs::write(&lockfile, lock.replace(https, LISTED)).unwrap();
        let Some(rewritten) = rewritten else {
            let fetching = IntegrityDirs {
                fetch_misses: true,
                ..p.dirs()
            };
            assert!(
                matches!(p.evaluate_dirs(&fetching).0, Eligibility::Ineligible(_)),
                "another registry"
            );
            continue;
        };
        let old = sources_to_fetch(&p)
            .into_iter()
            .find(|(loc, _)| loc == "node_modules/old");
        let source = TarballSource::Resolved {
            resolved: LISTED.to_owned(),
            rewritten: Some(rewritten.to_owned()),
        };
        assert_eq!(old, Some(("node_modules/old".to_owned(), source)));
    }
}

#[test]
fn the_scope_registry_decides_which_packument_is_read() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    fill_sources(&p);
    fs::remove_file(index_bucket_path(
        &p.cacache,
        &format!("{REQUEST_CACHE_KEY_PREFIX}https://npm.example.com/private/@scope%2fpkg"),
    ))
    .unwrap();
    put_packument(
        &p.cacache,
        "https://registry.npmjs.org/@scope%2fpkg",
        "1.0.0",
        serde_json::json!({ "integrity": sha512_of(b"public").to_sri() }),
    );
    assert!(matches!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity { ref path, .. })
            if path == "node_modules/@scope/pkg"
    ));

    let p = project("");
    fill_sources(&p);
    put_packument(
        &p.cacache,
        "https://registry.npmjs.org/@scope%2fpkg",
        "1.0.0",
        serde_json::json!({ "integrity": sha512_of(b"public").to_sri() }),
    );
    let Eligibility::Eligible(plan) = p.evaluate().0 else {
        panic!("expected eligible");
    };
    assert!(matches!(
        kinds(&plan)["node_modules/@scope/pkg"],
        PlannedNodeKind::Package { integrity, .. } if *integrity == sha512_of(b"public").to_sri()
    ));
}

#[test]
fn before_and_min_release_age_keep_entries_without_resolved_on_npm() {
    for npmrc in ["before=2020-01-01\n", "min-release-age=3\n"] {
        let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n{npmrc}"));
        fill_sources(&p);
        let (decision, lookups) = p.evaluate();
        assert!(
            matches!(
                decision,
                Eligibility::Ineligible(IneligibleReason::NonRegistryResolved {
                    ref path,
                    ref detail,
                    ..
                }) if path == "node_modules/@scope/pkg"
                    && detail == "missing `resolved` URL with `before` or `min-release-age` set"
            ),
            "{npmrc}: {decision:?}"
        );
        assert_eq!(lookups, 0, "{npmrc}");
    }
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\nbefore=null\n"));
    fill_sources(&p);
    assert!(matches!(p.evaluate().0, Eligibility::Eligible(_)));
}

#[test]
fn a_registry_switch_reads_the_rewritten_tarball_url_only() {
    const MIRROR: &str = "https://mirror.example.com/";
    const MIRRORED: &str = "https://mirror.example.com/bare/-/bare-1.0.0.tgz";
    let npmrc = format!("@scope:registry={SCOPED_REGISTRY}\nregistry={MIRROR}\n");
    let p = project(&npmrc);
    fill_sources(&p);
    put_packument(
        &p.cacache,
        "https://mirror.example.com/plain",
        "1.0.0",
        serde_json::json!({ "integrity": sha512_of(b"plain").to_sri() }),
    );
    assert!(matches!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity { ref path, .. })
            if path == "node_modules/bare"
    ));

    put_cacache(&p.cacache, MIRRORED, b"mirrored bare");
    let Eligibility::Eligible(plan) = p.evaluate().0 else {
        panic!("expected eligible");
    };
    assert!(matches!(
        kinds(&plan)["node_modules/bare"],
        PlannedNodeKind::Package { integrity, resolved, .. }
            if *integrity == sha512_of(b"mirrored bare").to_sri()
            && resolved.as_deref() == Some("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz")
    ));
    assert_eq!(
        IntegrityMemo::new(&p.store)
            .get(&MemoKey::Tarball(MIRRORED))
            .map(|f| f.sha512),
        Some(sha512_of(b"mirrored bare"))
    );

    let p = project(&format!("{npmrc}replace-registry-host=never\n"));
    fill_sources(&p);
    assert!(matches!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
}
