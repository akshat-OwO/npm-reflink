use super::{
    certificates::npm_errors,
    without_sha512::{assert_same_install, project_with, sorted_requests},
    *,
};

fn dated_packages() -> Vec<Pkg> {
    let mut packages = basic_packages();
    packages.extend(
        [
            ("neither", LockIntegrity::Absent),
            ("sha1-only", LockIntegrity::Sha1),
            ("sha512-only", LockIntegrity::Sha512),
        ]
        .map(|(name, lock_integrity)| {
            let mut package = Pkg::plain(name)
                .with_lock_integrity(lock_integrity)
                .with_lock_resolved(LockResolved::Absent);
            package.published = Some("2024-03-01T00:00:00.000Z");
            package
        }),
    );
    packages
}

#[test]
fn a_release_cutoff_installs_the_locked_versions_it_admits() {
    if !assert_npm_available() {
        return;
    }
    let cutoff = if npm_major_version().unwrap_or(0) >= 11 {
        "min-release-age=7\n"
    } else {
        "before=2024-03-01\n"
    };
    let f = Fixture::new(dated_packages(), &[]);
    let vanilla = project_with(&f, "vanilla", cutoff);
    let out = f.npm(&vanilla, &f.dir("vanilla-cache"), CI).output();
    assert_ok(&out.unwrap(), "vanilla npm ci");
    let expected_requests = sorted_requests(&f);
    assert_eq!(expected_requests.len(), f.packages.len() + 3);

    let store = f.dir("store");
    let project = project_with(&f, "hooked", cutoff);
    let out = f
        .hooked(&project, &f.dir("cache"), &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(sorted_requests(&f), expected_requests, "{log}");
    assert_same_install(&vanilla, &project);

    let again = project_with(&f, "again", cutoff);
    let out = f
        .hooked(&again, &f.dir("empty-cache"), &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "npm ci with only the Package Store");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(sorted_requests(&f), [], "{log}");
    assert_same_install(&vanilla, &again);

    let too_early = "before=2024-02-29T23:59:59.999Z\n";
    let refused = project_with(&f, "refused-vanilla", too_early);
    let v = f.npm(&refused, &f.dir("refused-cache"), CI).output();
    let v = v.unwrap();
    assert!(npm_errors(&v).join("\n").contains("ETARGET"), "{v:?}");
    let project = project_with(&f, "refused-hooked", too_early);
    let h = f
        .hooked(&project, &f.dir("refused-hooked-cache"), &store, CI, &[])
        .output()
        .unwrap();
    let log = stderr_str(&h);
    assert_eq!(h.status.code(), v.status.code(), "{log}");
    assert_eq!(npm_errors(&h), npm_errors(&v), "{log}");
    assert!(
        log.contains("this version was published after the cutoff date"),
        "{log}"
    );
}
