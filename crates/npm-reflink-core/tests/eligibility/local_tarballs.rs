use flate2::{Compression, write::GzEncoder};
use sha2::{Digest as _, Sha512};

use super::*;

fn tarball(manifest: &Value, extra: &[&str]) -> Vec<u8> {
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    let manifest = manifest.to_string();
    let files = extra.iter().map(|name| (*name, ""));
    for (name, contents) in [("package.json", manifest.as_str())]
        .into_iter()
        .chain(files)
    {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        archive
            .append_data(&mut header, format!("package/{name}"), contents.as_bytes())
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

fn plain_manifest() -> Value {
    json!({"name": "pkg", "version": "1.0.0"})
}

fn write_project(dir: &Path, spec: &str, resolved: &str, bytes: &[u8]) {
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {"pkg": spec}});
    let integrity = Integrity::from_sha512_bytes(Sha512::digest(bytes).into()).to_sri();
    write_json(&dir.join("package.json"), &root);
    write_json(
        &dir.join("package-lock.json"),
        &json!({
            "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                "node_modules/pkg": {
                    "version": "1.0.0", "resolved": resolved, "integrity": integrity
                },
            }
        }),
    );
    fs::create_dir_all(dir.join("vendor")).unwrap();
    fs::write(dir.join("vendor/pkg.tgz"), bytes).unwrap();
}

fn fallback(dir: &Path, npm: &str) -> Option<String> {
    match eval_with_npm(dir, npm, &["ci"]) {
        Eligibility::Eligible(_) => None,
        Eligibility::Ineligible(reason) => Some(reason.to_string()),
    }
}

#[test]
fn a_local_tarball_is_planned_only_when_it_is_the_locked_one() {
    let file = "file:vendor/pkg.tgz";
    for (spec, resolved, expected) in [
        (file, file, None),
        ("./vendor/pkg.tgz", file, None),
        ("file:./vendor/../vendor/pkg.tgz", file, None),
        (
            "file:vendor/other.tgz",
            file,
            Some("doesn't name its local tarball"),
        ),
        (
            "file:vendor/gone.tgz",
            "file:vendor/gone.tgz",
            Some("can't be read"),
        ),
        (file, "file:./vendor/pkg.tgz", Some("npm rewrites")),
        (
            "file:node_modules/vendor/pkg.tgz",
            "file:node_modules/vendor/pkg.tgz",
            Some("inside `node_modules`"),
        ),
        (
            "file:linked/pkg.tgz",
            "file:linked/pkg.tgz",
            Some("inside `node_modules`"),
        ),
        (
            "file:/vendor/pkg.tgz",
            "file:/vendor/pkg.tgz",
            Some("isn't a plain path"),
        ),
        (
            "file:vendor/pkg%2etgz",
            "file:vendor/pkg%2etgz",
            Some("isn't a plain path"),
        ),
    ] {
        let dir = TempDir::new().unwrap();
        write_project(dir.path(), spec, resolved, &tarball(&plain_manifest(), &[]));
        let hidden = dir.path().join("node_modules/vendor");
        fs::create_dir_all(&hidden).unwrap();
        fs::copy(dir.path().join("vendor/pkg.tgz"), hidden.join("pkg.tgz")).unwrap();
        std::os::unix::fs::symlink(&hidden, dir.path().join("linked")).unwrap();
        let reason = fallback(dir.path(), "11.21.3");
        match expected {
            None => assert_eq!(reason, None, "{spec}"),
            Some(why) => assert!(
                reason.as_ref().is_some_and(|reason| reason.contains(why)),
                "{spec}: {reason:?}"
            ),
        }
    }

    let dir = TempDir::new().unwrap();
    let project = dir.path();
    write_project(project, file, file, &tarball(&plain_manifest(), &[]));
    for (npmrc, npm, limited) in [
        ("allow-file=none\n", "12.2.3", true),
        ("allow-file=root\n", "12.2.3", true),
        ("allow-file=all\n", "12.2.3", false),
        ("", "12.2.3", false),
        ("allow-file=none\n", "10.9.11", false),
    ] {
        fs::write(project.join(".npmrc"), npmrc).unwrap();
        let reason = fallback(project, npm);
        let is_limited = reason.as_ref().is_some_and(|r| r.contains("allow-file"));
        assert_eq!(is_limited, limited, "{npmrc} {npm}: {reason:?}");
        assert_eq!(reason.is_some(), limited, "{npmrc} {npm}: {reason:?}");
    }
    fs::remove_file(project.join(".npmrc")).unwrap();
    fs::write(
        project.join("vendor/pkg.tgz"),
        tarball(&plain_manifest(), &["changed.js"]),
    )
    .unwrap();
    let reason = fallback(project, "11.21.3").unwrap();
    assert!(reason.contains("doesn't match its integrity"), "{reason}");
}

#[test]
fn a_local_tarball_the_lockfile_misdescribes_is_left_to_npm() {
    let file = "file:vendor/pkg.tgz";
    for (field, value, files, why) in [
        ("scripts", json!({"install": "x"}), &[][..], "scripts"),
        ("scripts", json!({"test": "x"}), &["binding.gyp"], "scripts"),
        ("bin", json!("cli.js"), &["cli.js"], "`bin`"),
        ("directories", json!({"bin": "bin"}), &["bin/a"], "`bin`"),
        ("bundleDependencies", json!(["a"]), &[], "bundled"),
        ("scripts", json!({"test": "x"}), &[], ""),
    ] {
        let dir = TempDir::new().unwrap();
        let mut manifest = plain_manifest();
        manifest[field] = value;
        write_project(dir.path(), file, file, &tarball(&manifest, files));
        let reason = fallback(dir.path(), "11.21.3");
        assert_eq!(reason.is_none(), why.is_empty(), "{manifest}: {reason:?}");
        assert!(
            reason.unwrap_or_default().contains(why),
            "{manifest}: {why}"
        );
    }
}

#[test]
fn a_remote_tarball_listed_with_a_sha1_is_fetched_before_the_plan() {
    let url = "https://cdn.example.com/pkg/pkg-1.0.0.tgz";
    let sha1 = format!("sha1-{}=", "A".repeat(27));
    let dir = TempDir::new().unwrap();
    write_project(dir.path(), url, url, b"");
    let (_npm, runtime) = npm_runtime_with_version("11.21.3");
    for (integrity, is_fetched) in [(json!(sha1), true), (Value::Null, false)] {
        set_lock_entry_field(
            &dir.path().join("package-lock.json"),
            "node_modules/pkg",
            "integrity",
            integrity.clone(),
        );
        let dirs = IntegrityDirs {
            store_dir: Some(dir.path().join("store")),
            cacache_dir: Some(dir.path().join("_cacache")),
            fetch_misses: true,
            ..IntegrityDirs::default()
        };
        let decision = evaluate_dir_with_integrity_dirs(
            dir.path(),
            None,
            &owned_args(&["ci"]),
            linux_glibc(),
            &empty_env(),
            None,
            Some(&runtime),
            &dirs,
        )
        .decision;
        let fetch = match &decision {
            Eligibility::Eligible(plan) => plan.integrity_fetches.get("node_modules/pkg"),
            Eligibility::Ineligible(_) => None,
        };
        assert_eq!(fetch.is_some(), is_fetched, "{integrity}: {decision:?}");
        assert!(fetch.is_none_or(|fetch| fetch.is_root && !fetch.allow_remote_all));
    }
}
