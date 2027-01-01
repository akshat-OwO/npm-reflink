use super::{
    certificates::npm_errors,
    without_sha512::{assert_same_install, sorted_requests},
    *,
};

const INSTALL: &[&str] = &["install", "--ignore-scripts", "--no-audit", "--no-fund"];

fn with_bin(name: &str, lock_integrity: LockIntegrity) -> Pkg {
    let manifest =
        format!(r#"{{"name":"{name}","version":"1.0.0","license":"MIT","bin":"cli.js"}}"#);
    let mut package = Pkg::new(
        name,
        &[
            ("package.json", manifest.as_bytes(), 0o644),
            ("cli.js", b"#!/usr/bin/env node\n", 0o755),
        ],
    )
    .with_lock_integrity(lock_integrity);
    package.bin = Some((name.to_owned(), "cli.js".to_owned()));
    package
}

fn set_lock_integrity(project: &Path, name: &str, integrity: Option<String>) {
    let path = project.join("package-lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = lock["packages"][format!("node_modules/{name}")]
        .as_object_mut()
        .unwrap();
    match integrity {
        Some(integrity) => entry.insert("integrity".to_owned(), integrity.into()),
        None => entry.remove("integrity"),
    };
    fs::write(path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
}

#[test]
fn npm_install_fetches_only_what_npm_replaces_without_a_sha512() {
    if !assert_npm_available() {
        return;
    }
    let mut packages = basic_packages();
    packages.extend([
        with_bin("sha1-kept", LockIntegrity::Sha1),
        with_bin("none-kept", LockIntegrity::Absent),
        with_bin("sha1-unlinked", LockIntegrity::Sha1),
        Pkg::plain("sha1-added").with_lock_integrity(LockIntegrity::Absent),
        Pkg::plain("sha1-removed").with_lock_integrity(LockIntegrity::Sha1),
    ]);
    let f = Fixture::new(packages, &[]);
    let store = f.dir("store");
    let projects = ["vanilla", "hooked"].map(|label| {
        let project = f.project(label);
        let out = f.npm(&project, &f.dir("first-cache"), CI).output().unwrap();
        assert_ok(&out, "plain npm ci");
        fs::write(project.join("node_modules/sha1-kept/built"), "kept\n").unwrap();
        fs::remove_file(project.join("node_modules/.bin/sha1-unlinked")).unwrap();
        fs::File::options()
            .write(true)
            .open(project.join("node_modules/.package-lock.json"))
            .unwrap()
            .set_modified(std::time::SystemTime::now())
            .unwrap();
        let sha1 = f.pkg("sha1-added").sha1().to_sri();
        set_lock_integrity(&project, "sha1-added", Some(sha1));
        set_lock_integrity(&project, "sha1-removed", None);
        project
    });
    let [vanilla, hooked] = &projects;
    sorted_requests(&f);

    let plain = f.npm(vanilla, &f.dir("vanilla-cache"), INSTALL).output();
    let plain = plain.unwrap();
    assert_ok(&plain, "plain npm install");
    let expected_requests = sorted_requests(&f);
    let replaced = ["sha1-added", "sha1-removed", "sha1-unlinked"];
    let asked_for: Vec<&String> = expected_requests.iter().map(|(path, _)| path).collect();
    assert_eq!(
        asked_for,
        replaced
            .map(|name| f.pkg(name).tarball_path())
            .iter()
            .collect::<Vec<_>>()
    );

    let fast = f
        .hooked(hooked, &f.dir("cache"), &store, INSTALL, &[])
        .output()
        .unwrap();
    assert_ok(&fast, "hooked npm install");
    let log = stderr_str(&fast);
    assert!(log.contains("in-place update: added=0 changed=3"), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(sorted_requests(&f), expected_requests, "{log}");
    assert_eq!(npm_summary(&fast), npm_summary(&plain));
    assert_same_install(vanilla, hooked);

    let no_records = f.dir("empty-store");
    let again = f
        .hooked(
            hooked,
            &f.dir("empty-cache"),
            &no_records,
            INSTALL,
            &[("NPM_REFLINK_PREFETCH", "0")],
        )
        .output()
        .unwrap();
    assert_ok(&again, "hooked npm install of an unchanged tree");
    let log = stderr_str(&again);
    assert!(log.contains("fast-path status=noop"), "{log}");
    assert_eq!(sorted_requests(&f), [], "{log}");
    assert_eq!(npm_summary(&again), "up to date");
    assert_same_install(vanilla, hooked);

    let wrong = Sha1Digest([0; 20]).to_sri();
    let [plain, fast] = [false, true].map(|is_hooked| {
        let project = if is_hooked { hooked } else { vanilla };
        set_lock_integrity(project, "none-kept", Some(wrong.clone()));
        let cache = f.dir(if is_hooked { "wrong-hooked" } else { "wrong" });
        let mut install = if is_hooked {
            f.hooked(project, &cache, &store, INSTALL, &[])
        } else {
            f.npm(project, &cache, INSTALL)
        };
        install
            .env("npm_config_fetch_retry_mintimeout", "10")
            .env("npm_config_fetch_retry_maxtimeout", "100");
        install.output().unwrap()
    });
    assert!(npm_errors(&plain).join("\n").contains("EINTEGRITY"));
    assert_eq!(fast.status.code(), plain.status.code());
    assert_eq!(npm_errors(&fast), npm_errors(&plain));
    assert_same_install(vanilla, hooked);
}
