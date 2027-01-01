use super::*;

const GIT_RESOLVED: &str =
    "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";
const GIT_SPEC: &str =
    "git+https://github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";

fn write_git_project(dir: &Path, spec: &str, resolved: &str, transitive: bool) {
    let root_deps = if transitive {
        json!({"via": "^1.0.0"})
    } else {
        json!({"my-git-pkg": spec})
    };
    let mut packages = json!({
        "": {"name": "app", "version": "1.0.0", "dependencies": root_deps},
        "node_modules/my-git-pkg": {"version": "1.0.0", "resolved": resolved, "license": "MIT"},
    });
    if transitive {
        packages["node_modules/via"] = reg_entry_extra(
            "via",
            "1.0.0",
            json!({"dependencies": {"my-git-pkg": spec}}),
        );
    }
    write_json(
        &dir.join("package.json"),
        &json!({"name": "app", "version": "1.0.0", "dependencies": root_deps}),
    );
    write_json(
        &dir.join("package-lock.json"),
        &json!({"name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
}

fn eval_git(dir: &Path, npm_version: &str, env: &[(&str, &str)]) -> Eligibility {
    eval_dir_rt(
        dir,
        &["ci"],
        darwin(),
        &env_map(env),
        Some(&npm_runtime_with_version(npm_version).1),
    )
}

fn git_node(decision: &Eligibility) -> (String, bool) {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible: {decision:?}")
    };
    plan.nodes
        .iter()
        .find_map(|n| match &n.kind {
            PlannedNodeKind::Git {
                resolved,
                root_dependency,
                ..
            } => Some((resolved.clone(), *root_dependency)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_linked_entry_without_a_sha512_before_a_git_dependency_is_not_fetched_first() {
    let tmp = TempDir::new().unwrap();
    write_git_project(tmp.path(), GIT_SPEC, GIT_RESOLVED, true);
    let sha1 = format!("sha1-{}=", "A".repeat(27));
    set_lock_entry_field(
        &tmp.path().join("package-lock.json"),
        "node_modules/via",
        "integrity",
        json!(sha1),
    );
    let (_npm, rt) = modern_linked_npm_runtime("11.21.3");
    for npmrc in ["", "install-strategy=linked\n"] {
        fs::write(tmp.path().join(".npmrc"), npmrc).unwrap();
        for fetch_misses in [false, true] {
            let dirs = IntegrityDirs {
                store_dir: Some(tmp.path().join("store")),
                cacache_dir: Some(tmp.path().join("_cacache")),
                fetch_misses,
                ..IntegrityDirs::default()
            };
            let dec = evaluate_dir_with_integrity_dirs(
                tmp.path(),
                None,
                &owned_args(&["ci"]),
                darwin(),
                &empty_env(),
                None,
                Some(&rt),
                &dirs,
            )
            .decision;
            if fetch_misses && npmrc.is_empty() {
                assert_eq!(git_node(&dec).0, GIT_RESOLVED);
                let Eligibility::Eligible(plan) = &dec else {
                    unreachable!()
                };
                assert!(plan.integrity_fetches.keys().eq(["node_modules/via"]));
                continue;
            }
            assert!(
                matches!(&dec, Eligibility::Ineligible(IneligibleReason::UnsupportedIntegrity { path, integrity, .. }) if path == "node_modules/via" && *integrity == sha1)
            );
        }
    }
}

#[test]
fn git_entries_are_planned_as_npm_would_fetch_them() {
    let project = TempDir::new().unwrap();
    write_git_project(project.path(), GIT_SPEC, GIT_RESOLVED, false);
    for ver in ["10.9.9", "11.6.2"] {
        assert_eq!(
            git_node(&eval_git(project.path(), ver, &[])),
            (GIT_RESOLVED.to_owned(), true)
        );
    }
    assert_unsupported_config(&eval_git(project.path(), "12.2.3", &[]), "allow-git");
    for mode in ["all", "root"] {
        assert_eq!(
            git_node(&eval_git(
                project.path(),
                "12.2.3",
                &[("npm_config_allow_git", mode)]
            )),
            (GIT_RESOLVED.to_owned(), true)
        );
    }

    let transitive = TempDir::new().unwrap();
    write_git_project(transitive.path(), GIT_SPEC, GIT_RESOLVED, true);
    assert_eq!(
        git_node(&eval_git(transitive.path(), "11.6.2", &[])),
        (GIT_RESOLVED.to_owned(), false)
    );
    assert_unsupported_config(
        &eval_git(
            transitive.path(),
            "12.2.3",
            &[("npm_config_allow_git", "root")],
        ),
        "allow-git",
    );

    for spec in [
        "github:example/my-git-pkg",
        "example/my-git-pkg#main",
        "git+ssh://git@github.com:example/my-git-pkg.git",
        "git://github.com/example/my-git-pkg.git",
    ] {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), spec, GIT_RESOLVED, false);
        assert_eq!(
            git_node(&eval_git(dir.path(), "11.6.2", &[])).0,
            GIT_RESOLVED,
            "{spec}"
        );
    }
    set_lock_entry_field(
        &project.path().join("package-lock.json"),
        "node_modules/my-git-pkg",
        "integrity",
        json!(ZERO_SRI),
    );
    let Eligibility::Eligible(plan) = eval_git(project.path(), "11.6.2", &[]) else {
        panic!("expected eligible")
    };
    assert_eq!(
        plan.nodes[0].kind,
        PlannedNodeKind::Git {
            resolved: GIT_RESOLVED.to_owned(),
            integrity: Some(ZERO_SRI.to_owned()),
            root_dependency: true
        }
    );
}

#[test]
fn git_entries_npm_might_handle_differently_fall_back() {
    let sha256 = "0123456789abcdef".repeat(4);
    let sha256_resolved = format!("git+ssh://git@github.com/example/my-git-pkg.git#{sha256}");
    type GitCase<'a> = (
        &'a str,
        String,
        String,
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
    );
    let cases: [GitCase<'_>; 15] = [
        ("SHA-256 on npm 10", "github:example/my-git-pkg".into(), sha256_resolved.clone(), "10.9.9", &[], "SHA-256"),
        ("other commit", GIT_SPEC.replace("0123", "fedc"), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("upper-case commit", "git+https://github.com/example/my-git-pkg.git#0123456789ABCDEF0123456789ABCDEF01234567".into(), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("other hosted repo", "github:example/other-pkg".into(), GIT_RESOLVED.into(), "11.6.2", &[], "may name another repository"),
        ("other local repo", "git+file:///tmp/repo-b".into(), "git+file:///tmp/repo-a#0123456789abcdef0123456789abcdef01234567".into(), "11.6.2", &[], "may name another repository"),
        ("explicit port", "git+ssh://git@github.com:22/example/my-git-pkg.git".into(), GIT_RESOLVED.into(), "11.6.2", &[], "may name another repository"),
        ("semver range", "github:example/my-git-pkg#semver:^2.0.0".into(), GIT_RESOLVED.into(), "11.6.2", &[], "semver range"),
        ("encoded semver range", "github:example/my-git-pkg#semver%3A%5E2".into(), GIT_RESOLVED.into(), "10.9.9", &[], "encoded Git fragment"),
        ("41 hex digits", format!("{GIT_SPEC}0"), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("semver range in a folder", "github:example/my-git-pkg#path:x::semver:^2".into(), GIT_RESOLVED.into(), "11.6.2", &[], "semver range"),
        ("other commit in a folder", GIT_SPEC.replace("#0123", "#path:x::fedc"), GIT_RESOLVED.into(), "11.6.2", &[], "names another commit"),
        ("path spec", "./my-git-pkg".into(), GIT_RESOLVED.into(), "11.6.2", &[], "not a Git spec"),
        ("unpinned resolved", GIT_SPEC.into(), "git+ssh://git@github.com/example/my-git-pkg.git#main".into(), "11.6.2", &[], "Git dependency"),
        ("replace-registry-host=always", GIT_SPEC.into(), GIT_RESOLVED.into(), "11.6.2", &[("npm_config_replace_registry_host", "always")], "replace-registry-host"),
        ("allow-git=none", GIT_SPEC.into(), GIT_RESOLVED.into(), "11.6.2", &[("npm_config_allow_git", "none")], "allow-git"),
    ];
    for (what, spec, resolved, ver, env, needle) in cases {
        let dir = TempDir::new().unwrap();
        write_git_project(dir.path(), &spec, &resolved, false);
        let Eligibility::Ineligible(reason) = eval_git(dir.path(), ver, env) else {
            panic!("{what}: expected fallback")
        };
        assert!(reason.to_string().contains(needle), "{what}: {reason}");
    }
    let dir = TempDir::new().unwrap();
    write_git_project(
        dir.path(),
        &format!("github:example/my-git-pkg#{sha256}"),
        &sha256_resolved,
        false,
    );
    assert_eq!(
        git_node(&eval_git(dir.path(), "11.6.2", &[])).0,
        sha256_resolved
    );
}

#[test]
fn a_repository_page_installs_from_the_url_npm_saves() {
    let https = GIT_RESOLVED.replace("git+ssh://git@", "git+https://");
    let page = "https://github.com/example/my-git-pkg";
    for (npm, resolved, saved) in [
        ("10.9.11", GIT_RESOLVED, GIT_RESOLVED),
        ("11.21.3", GIT_RESOLVED, GIT_RESOLVED),
        ("12.2.3", GIT_RESOLVED, GIT_RESOLVED),
        ("10.9.11", &https, GIT_RESOLVED),
        ("11.21.3", &https, GIT_RESOLVED),
        ("12.2.3", &https, &https),
        ("12.2.3", &https.replace(".git#", "#"), &https),
        ("11.21.3", &GIT_RESOLVED.replace(".git#", "#"), GIT_RESOLVED),
        (
            "11.21.3",
            &GIT_RESOLVED.replace("//git@", "//"),
            GIT_RESOLVED,
        ),
    ] {
        for spec in [page, GIT_SPEC] {
            let dir = TempDir::new().unwrap();
            write_git_project(dir.path(), spec, resolved, false);
            let allow = [("npm_config_allow_git", "all")];
            let decision = eval_git(dir.path(), npm, &allow);
            assert_eq!(git_node(&decision).0, saved, "{npm} {spec} {resolved}");
        }
    }
    let dir = TempDir::new().unwrap();
    let with_login = https.replace("//", "//token@");
    write_git_project(dir.path(), page, &with_login, false);
    let decision = eval_git(dir.path(), "11.21.3", &[]);
    assert!(
        format!("{decision:?}").contains("npm writes another URL"),
        "{decision:?}"
    );
}

#[test]
fn a_peer_range_on_a_git_dependency_needs_a_matching_version() {
    for (peer, is_met) in [("^1.0.0", true), ("^2.0.0", false)] {
        let dir = TempDir::new().unwrap();
        let root = json!({
            "name": "app", "version": "1.0.0",
            "dependencies": {"my-git-pkg": GIT_SPEC, "plugin": "^1.0.0"}
        });
        write_json(&dir.path().join("package.json"), &root);
        write_json(
            &dir.path().join("package-lock.json"),
            &json!({
                "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {
                    "": root,
                    "node_modules/my-git-pkg": {"version": "1.0.0", "resolved": GIT_RESOLVED},
                    "node_modules/plugin": reg_entry_extra(
                        "plugin", "1.0.0", json!({"peerDependencies": {"my-git-pkg": peer}})
                    ),
                }
            }),
        );
        let decision = eval_git(dir.path(), "11.21.3", &[]);
        assert_eq!(decision.is_eligible(), is_met, "{peer}: {decision:?}");
    }
}
