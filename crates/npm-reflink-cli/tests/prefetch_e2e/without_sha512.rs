use super::*;

fn packages_without_sha512() -> Vec<Pkg> {
    let mut packages = basic_packages();
    packages.push(Pkg::plain("old-pkg").with_lock_integrity(LockIntegrity::Sha1));
    packages.push(Pkg::plain("bare-pkg").with_lock_integrity(LockIntegrity::Absent));
    packages
}

#[test]
fn cold_install_fetches_entries_without_a_sha512() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_without_sha512(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());
    let shapes = ["old-pkg", "bare-pkg"].map(|name| {
        let path = f.pkg(name).tarball_path();
        let headers = f.take_pacote_headers(&path);
        assert_eq!(headers.len(), 1, "{name}: {headers:?}");
        (path, headers)
    });

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(
        log.contains(&format!("hook prefetch: {} packages in ", f.packages.len())),
        "{log}"
    );
    assert!(
        log.contains("integrity lookup: memo=0 packument=0 tarball=1 sha1=1 miss=0"),
        "{log}"
    );
    for (path, headers) in &shapes {
        assert_eq!(&f.take_pacote_headers(path), headers, "{path}");
    }
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(tarball_requests(&f.take_requests()), expected_requests);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );
    assert_eq!(store_entry_dirs(&store).len(), f.packages.len());

    let again = f.project("again");
    let empty_cache = f.dir("empty-cache");
    let out = f
        .hooked(&again, &empty_cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "second hooked npm ci");
    let log = stderr_str(&out);
    assert!(
        log.contains("integrity lookup: memo=2 packument=0 tarball=0 sha1=0 miss=0"),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());
}

#[test]
fn linked_install_fetches_what_only_an_entry_without_a_sha512_depends_on() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    let mut old = Pkg::new(
        "old-pkg",
        &[
            (
                "package.json",
                br#"{"name":"old-pkg","version":"1.0.0","license":"MIT","dependencies":{"only-dep":"^1.0.0"}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = require('only-dep');\n", 0o644),
        ],
    )
    .with_lock_integrity(LockIntegrity::Sha1);
    old.dependencies
        .insert("only-dep".to_owned(), "^1.0.0".to_owned());
    let mut packages = basic_packages();
    packages.push(old);
    packages.push(Pkg::plain("only-dep"));
    let f = Fixture::new(packages, &[]);
    let linked = |label: &str| {
        let dir = f.project(label);
        let npmrc = fs::read_to_string(dir.join(".npmrc")).unwrap();
        fs::write(dir.join(".npmrc"), npmrc + "install-strategy=linked\n").unwrap();
        dir
    };

    let vanilla = linked("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());
    let old_path = f.pkg("old-pkg").tarball_path();
    let npm_headers = f.take_pacote_headers(&old_path);
    assert_eq!(npm_headers.len(), 1, "{npm_headers:?}");
    assert!(
        !npm_headers[0]
            .iter()
            .any(|h| h.starts_with("pacote-integrity")),
        "{npm_headers:?}"
    );

    let project = linked("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(
        log.contains(&format!(
            "hook prefetch: {} packages in ",
            f.packages.len() - 1
        )),
        "{log}"
    );
    assert!(log.contains("hook prefetch: 1 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(tarball_requests(&f.take_requests()), expected_requests);
    assert_eq!(f.take_pacote_headers(&old_path), npm_headers);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );
}
