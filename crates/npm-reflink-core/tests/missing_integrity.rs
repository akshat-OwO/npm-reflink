//! Eligibility verdicts for lockfile entries without a SHA-512 integrity: entries without
//! `integrity` (with or without `resolved`) and entries with only `sha1-`, resolved from the
//! integrity memo and npm's `_cacache`.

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
        Plan, PlannedNodeKind, Platform, evaluate_dir_with_integrity_dirs,
    },
    integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest},
    store::Integrity,
};
use sha1::Sha1;
use sha2::{Digest as _, Sha512};
use tempfile::TempDir;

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
            fetch_misses: false,
            resolved_lockfile: None,
            resolved_key_orders: None,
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

/// A project with one entry of each kind:
/// - `plain`: no `resolved`, no `integrity`;
/// - `@scope/pkg`: the same, from the scope's registry;
/// - `old`: `resolved` and a `sha1-` integrity;
/// - `bare`: `resolved`, no `integrity`;
/// - `pinned`: no `resolved`, a SHA-512 integrity (needs no lookup).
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
    let store = temp.path().join("store");
    let cacache = temp.path().join("_cacache");
    Project {
        _temp: temp,
        dir,
        store,
        cacache,
    }
}

/// Fills npm's cache (and the memo, for `bare`) so every entry resolves.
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
    // Only the four entries without a SHA-512 are looked up.
    assert_eq!(lookups, 4);
    let kinds = kinds(&plan);
    let package =
        |integrity: Integrity, resolved: Option<&str>, derived| PlannedNodeKind::Package {
            integrity: integrity.to_sri(),
            resolved: resolved.map(str::to_owned),
            derived,
        };
    assert_eq!(
        kinds["node_modules/plain"],
        &package(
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
        &package(
            sha512_of(b"scoped"),
            None,
            Some(DerivedIntegrity {
                lockfile: None,
                sha1: None
            })
        )
    );
    let old_sha1 = Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri();
    assert_eq!(
        kinds["node_modules/old"],
        &package(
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
        &package(
            sha512_of(b"bare"),
            Some("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz"),
            Some(DerivedIntegrity {
                lockfile: None,
                sha1: None
            })
        )
    );
    assert_eq!(
        kinds["node_modules/pinned"],
        &package(sha512_of(b"pinned"), None, None)
    );

    // The packument and SHA-1 results went into the memo: a second evaluation needs no cache.
    fs::remove_dir_all(&p.cacache).unwrap();
    let (decision, _) = p.evaluate();
    assert!(matches!(decision, Eligibility::Eligible(_)), "{decision:?}");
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
    // The first miss stops evaluation: no other entry is looked up.
    assert_eq!(lookups, 1);
}

/// With `fetch_misses` (a run that can prefetch), a miss for an entry with `resolved` becomes an
/// [`IntegrityFetch`] carrying the lockfile's own integrity, and the entry stays out of the
/// plan. An entry without `resolved` still makes the install ineligible.
#[test]
fn misses_with_resolved_are_fetched_when_the_run_can_prefetch() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    // Only the entries without `resolved` have a local source.
    fill_sources(&p);
    fs::remove_dir_all(p.cacache.join("content-v2").join("sha1")).unwrap();
    fs::remove_dir_all(&p.store).unwrap();
    let fetching = IntegrityDirs {
        fetch_misses: true,
        ..p.dirs()
    };
    let (decision, _) = p.evaluate_dirs(&fetching);
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    let old_sha1 = Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri();
    let fetches: Vec<(&str, &IntegrityFetch)> = plan
        .integrity_fetches
        .iter()
        .map(|(loc, fetch)| (loc.as_str(), fetch))
        .collect();
    assert_eq!(
        fetches,
        vec![
            (
                "node_modules/bare",
                &IntegrityFetch {
                    name: "bare".to_owned(),
                    package_name: "bare".to_owned(),
                    resolved: "https://registry.npmjs.org/bare/-/bare-1.0.0.tgz".to_owned(),
                    integrity: None,
                    allow_remote_all: false,
                    reason: IneligibleReason::MissingIntegrity {
                        path: "node_modules/bare".to_owned(),
                        detail: "no integrity memo, and no cached tarball for its `resolved` URL"
                            .to_owned(),
                    },
                }
            ),
            (
                "node_modules/old",
                &IntegrityFetch {
                    name: "old".to_owned(),
                    package_name: "old".to_owned(),
                    resolved: "https://registry.npmjs.org/old/-/old-1.0.0.tgz".to_owned(),
                    integrity: Some(old_sha1.clone()),
                    allow_remote_all: false,
                    reason: IneligibleReason::UnsupportedIntegrity {
                        path: "node_modules/old".to_owned(),
                        integrity: old_sha1,
                        detail: "only `sha1`: no integrity memo, and no cached tarball matches \
                                 the sha1"
                            .to_owned(),
                    },
                }
            ),
        ]
    );
    let kinds = kinds(&plan);
    assert!(!kinds.contains_key("node_modules/old"));
    assert!(!kinds.contains_key("node_modules/bare"));
    assert!(kinds.contains_key("node_modules/plain"));

    // Without it, the same project falls back at the first miss, as before.
    let (decision, _) = p.evaluate();
    assert!(
        matches!(
            &decision,
            Eligibility::Ineligible(IneligibleReason::MissingIntegrity { path, .. })
                if path == "node_modules/bare"
        ),
        "{decision:?}"
    );

    // An entry without `resolved` is never fetched this way.
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    let fetching = IntegrityDirs {
        fetch_misses: true,
        ..p.dirs()
    };
    let (decision, _) = p.evaluate_dirs(&fetching);
    assert!(
        matches!(
            &decision,
            Eligibility::Ineligible(IneligibleReason::MissingIntegrity { path, .. })
                if path == "node_modules/@scope/pkg"
        ),
        "{decision:?}"
    );
}

#[test]
fn the_scope_registry_decides_which_packument_is_read() {
    // The scoped packument cached under the default registry does not count.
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
    let (decision, _) = p.evaluate();
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity {
            path: "node_modules/@scope/pkg".to_owned(),
            detail: "no integrity memo, and no cached packument".to_owned(),
        })
    );

    // Without the scope's registry config, the default registry's packument is the right one.
    let p = project("");
    fill_sources(&p);
    put_packument(
        &p.cacache,
        "https://registry.npmjs.org/@scope%2fpkg",
        "1.0.0",
        serde_json::json!({ "integrity": sha512_of(b"public").to_sri() }),
    );
    let (decision, _) = p.evaluate();
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    assert!(matches!(
        kinds(&plan)["node_modules/@scope/pkg"],
        PlannedNodeKind::Package { integrity, .. } if *integrity == sha512_of(b"public").to_sri()
    ));
}

#[test]
fn a_packument_without_the_version_or_a_sha1_without_its_tarball_is_a_miss() {
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    fill_sources(&p);
    put_packument(
        &p.cacache,
        "https://npm.example.com/private/@scope%2fpkg",
        "0.9.0",
        serde_json::json!({ "integrity": sha512_of(b"scoped").to_sri() }),
    );
    let (decision, _) = p.evaluate();
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity {
            path: "node_modules/@scope/pkg".to_owned(),
            detail: "no integrity memo, and the cached packument does not list this version"
                .to_owned(),
        })
    );

    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n"));
    fill_sources(&p);
    fs::remove_dir_all(p.cacache.join("content-v2").join("sha1")).unwrap();
    let (decision, _) = p.evaluate();
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity {
            path: "node_modules/old".to_owned(),
            integrity: Sha1Digest(Sha1::digest(b"old tarball").into()).to_sri(),
            detail: "only `sha1`: no integrity memo, and no cached tarball matches the sha1"
                .to_owned(),
        })
    );
}

impl Project {
    fn evaluate_with(&self, argv: &[&str], env: &[(&str, &str)]) -> Eligibility {
        let runtime = NpmRuntime {
            node_exec_path: "/nonexistent-npm-reflink/bin/node".into(),
            npm_dir: "/nonexistent-npm-reflink/lib/node_modules/npm".into(),
            node_version: Some("v22.0.0".to_owned()),
        };
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
        evaluate_dir_with_integrity_dirs(
            &self.dir,
            Some("ci"),
            &argv,
            Platform::new("darwin", "arm64", None::<String>),
            &env,
            None,
            Some(&runtime),
            &self.dirs(),
        )
        .decision
    }
}

fn release_age_blocks(decision: &Eligibility) -> bool {
    match decision {
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { path, detail, .. }) => {
            assert_eq!(path, "node_modules/@scope/pkg");
            assert_eq!(
                detail,
                "missing `resolved` URL with `before` or `min-release-age` set"
            );
            true
        }
        Eligibility::Eligible(_) => false,
        other => panic!("unexpected decision {other:?}"),
    }
}

#[test]
fn before_and_min_release_age_keep_entries_without_resolved_on_npm() {
    for npmrc in ["before=2020-01-01\n", "min-release-age=3\n"] {
        let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n{npmrc}"));
        fill_sources(&p);
        let (decision, lookups) = p.evaluate();
        assert!(release_age_blocks(&decision), "{npmrc}");
        assert_eq!(lookups, 0, "{npmrc}");
    }
    // `before=null` clears it, as in npm.
    let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\nbefore=null\n"));
    fill_sources(&p);
    assert!(matches!(p.evaluate().0, Eligibility::Eligible(_)));
}

/// npm flattens each config source from the lowest priority to the highest (`Config#flat`).
/// Within one source an own `before` decides whatever the key order, and `min-release-age=null`
/// sets nothing; `min-release-age=0` clears a lower cutoff.
#[test]
fn release_age_cutoffs_follow_npm_precedence_within_and_across_sources() {
    let within_one_source = [
        ("before=2020-01-01\nmin-release-age=null\n", true),
        ("min-release-age=null\nbefore=2020-01-01\n", true),
        ("before=null\nmin-release-age=7\n", false),
        ("min-release-age=7\nbefore=null\n", false),
        ("min-release-age=0\n", false),
        ("min-release-age=null\n", false),
    ];
    for (npmrc, blocked) in within_one_source {
        let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n{npmrc}"));
        fill_sources(&p);
        assert_eq!(
            release_age_blocks(&p.evaluate_with(&[], &[])),
            blocked,
            "{npmrc:?}"
        );
    }

    // Across sources (user < project < env), a higher source only changes the result when it
    // sets `before`, or a non-null `min-release-age`. (Either flag on the command line already
    // sends the install to npm.)
    /// (user `.npmrc`, project `.npmrc`, `npm_config_*` variables, whether the cutoff applies)
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], bool);
    let across_sources: [Case<'_>; 7] = [
        ("before=2020-01-01\n", "min-release-age=null\n", &[], true),
        (
            "before=2020-01-01\n",
            "",
            &[("npm_config_min_release_age", "null")],
            true,
        ),
        (
            "before=2020-01-01\n",
            "",
            &[("npm_config_min_release_age", "0")],
            false,
        ),
        ("before=2020-01-01\n", "before=null\n", &[], false),
        (
            "",
            "min-release-age=7\n",
            &[("npm_config_before", "null")],
            false,
        ),
        ("before=null\n", "min-release-age=3\n", &[], true),
        (
            "",
            "min-release-age=0\n",
            &[("npm_config_before", "2020-01-01")],
            true,
        ),
    ];
    for (user, npmrc, env, blocked) in across_sources {
        let p = project(&format!("@scope:registry={SCOPED_REGISTRY}\n{npmrc}"));
        fill_sources(&p);
        let user_rc = p.dir.parent().unwrap().join("user.npmrc");
        fs::write(&user_rc, user).unwrap();
        let user_rc = user_rc.to_str().unwrap().to_owned();
        let mut env = env.to_vec();
        env.push(("npm_config_userconfig", &user_rc));
        assert_eq!(
            release_age_blocks(&p.evaluate_with(&[], &env)),
            blocked,
            "user={user:?} project={npmrc:?} env={env:?}"
        );
    }
}

/// npm fetches `resolved` from the URL `replace-registry-host` rewrites it to, so a registry
/// switch keys the memo and npm's cache by the new URL; the plan keeps the lockfile's own URL.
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
    // The memo holds `bare`'s SHA-512 for the npmjs URL only: npm would fetch the mirror's.
    let (decision, _) = p.evaluate();
    assert_eq!(
        decision,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity {
            path: "node_modules/bare".to_owned(),
            detail: "no integrity memo, and no cached tarball for its `resolved` URL".to_owned(),
        })
    );

    // npm's cache entry for the mirror's URL answers, and is remembered under that URL.
    put_cacache(&p.cacache, MIRRORED, b"mirrored bare");
    let (decision, _) = p.evaluate();
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    assert_eq!(
        kinds(&plan)["node_modules/bare"],
        &PlannedNodeKind::Package {
            integrity: sha512_of(b"mirrored bare").to_sri(),
            resolved: Some("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz".to_owned()),
            derived: Some(DerivedIntegrity {
                lockfile: None,
                sha1: None
            }),
        }
    );
    assert_eq!(
        IntegrityMemo::new(&p.store)
            .get(&MemoKey::Tarball(MIRRORED))
            .map(|f| f.sha512),
        Some(sha512_of(b"mirrored bare"))
    );

    // `replace-registry-host=never` fetches the npmjs URL, which the mirror registry does not
    // serve, so npm's normal path decides.
    let p = project(&format!("{npmrc}replace-registry-host=never\n"));
    fill_sources(&p);
    assert!(matches!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::NonRegistryResolved { .. })
    ));
}

#[test]
fn a_scheme_relative_rewrite_is_left_to_npm() {
    // pacote fetches `new URL('//evil.example/bare/-/bare-1.0.0.tgz', registry)`, which is
    // `https://evil.example/...`: another host than either URL npm-reflink could key it by.
    const RESOLVED: &str = "https://registry.npmjs.org/a/..//evil.example/bare/-/bare-1.0.0.tgz";
    let p = project(&format!(
        "@scope:registry={SCOPED_REGISTRY}\nreplace-registry-host=always\n"
    ));
    fill_sources(&p);
    let lock_path = p.dir.join("package-lock.json");
    let lock = fs::read_to_string(&lock_path)
        .unwrap()
        .replace("https://registry.npmjs.org/bare/-/bare-1.0.0.tgz", RESOLVED);
    fs::write(&lock_path, lock).unwrap();
    // Both the memo and npm's cache are warm for the URL the registry's authority would give.
    let unrewritten = "https://registry.npmjs.org//evil.example/bare/-/bare-1.0.0.tgz";
    IntegrityMemo::new(&p.store)
        .put(
            &MemoKey::Tarball(unrewritten),
            FoundIntegrity {
                sha512: sha512_of(b"bare"),
                sha1: None,
            },
        )
        .unwrap();
    put_cacache(&p.cacache, unrewritten, b"bare");
    put_cacache(&p.cacache, RESOLVED, b"bare");
    assert_eq!(
        p.evaluate().0,
        Eligibility::Ineligible(IneligibleReason::MissingIntegrity {
            path: "node_modules/bare".to_owned(),
            detail: "npm's fetch URL for its `resolved` URL cannot be determined".to_owned(),
        })
    );
}
