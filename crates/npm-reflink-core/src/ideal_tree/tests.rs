use super::*;
use crate::lockfile::Lockfile;

fn parse(raw: &str) -> Lockfile<'_> {
    Lockfile::parse(raw).expect("lockfile parses")
}

fn ws(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|p| (*p).to_owned()).collect()
}

fn problem(raw: &str, overridden: &[(&str, &str)], trusts: bool) -> Option<ProblemEdge> {
    problem_for(raw, overridden, trusts, true)
}

fn problem_for(
    raw: &str,
    overridden: &[(&str, &str)],
    trusts: bool,
    adds_missing_optional: bool,
) -> Option<ProblemEdge> {
    let specs = UncheckedSpecs::ResolvedAgain;
    problem_with(raw, overridden, trusts, adds_missing_optional, specs)
}

fn problem_with(
    raw: &str,
    overridden: &[(&str, &str)],
    trusts: bool,
    adds_missing_optional: bool,
    unchecked_specs: UncheckedSpecs,
) -> Option<ProblemEdge> {
    let lock = parse(raw);
    let packages = lock.packages.as_ref().expect("packages");
    let overridden = overridden
        .iter()
        .map(|(from, name)| ((*from).to_owned(), (*name).to_owned()))
        .collect();
    let graph = crate::eligibility::build_lockfile_graph(packages, &ws(&["packages/a"]), false);
    first_problem_edge(
        packages,
        &graph,
        &ws(&["packages/a"]),
        false,
        Some(&overridden),
        &mut || trusts,
        unchecked_specs,
        &|| adds_missing_optional,
        LeftOpen::Nothing,
    )
}

fn workspace_lock(spec: &str, nested_version: &str) -> String {
    serde_json::json!({
        "lockfileVersion": 3,
        "packages": {
            "": { "workspaces": ["packages/a"], "dependencies": { "x": "^1.0.0" } },
            "node_modules/a": { "resolved": "packages/a", "link": true },
            "node_modules/x": { "version": "1.2.0" },
            "packages/a": { "version": "1.0.0", "devDependencies": { "x": spec } },
            "packages/a/node_modules/x": {
                "version": nested_version,
                "resolved": format!("https://registry.npmjs.org/x/-/x-{nested_version}.tgz")
            },
            "node_modules/deep": { "version": "1.0.0", "dependencies": { "x": "^9.0.0" } }
        }
    })
    .to_string()
}

fn peer_lock(host_extra: serde_json::Value, lib_loc: Option<&str>, lib: &str) -> String {
    let mut host = serde_json::json!({
        "version": "1.0.0",
        "peerDependencies": { "lib": "^2.0.0" }
    });
    for (k, v) in host_extra.as_object().expect("object") {
        host[k] = v.clone();
    }
    let mut packages = serde_json::json!({
        "": { "workspaces": ["packages/a"], "dependencies": { "mid": "1.0.0" } },
        "node_modules/a": { "resolved": "packages/a", "link": true },
        "packages/a": { "version": "1.0.0" },
        "node_modules/mid": { "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
        "node_modules/host": host
    });
    if let Some(loc) = lib_loc {
        packages[loc] = serde_json::json!({
            "version": lib,
            "resolved": format!("https://registry.npmjs.org/lib/-/lib-{lib}.tgz")
        });
    }
    serde_json::json!({ "lockfileVersion": 3, "packages": packages }).to_string()
}

fn found_at(found: Option<ProblemEdge>) -> Option<(String, String)> {
    found.map(|f| (f.from, f.name))
}

#[test]
fn peers_of_packages_the_root_reaches_are_checked() {
    let host = Some(("node_modules/host".to_owned(), "lib".to_owned()));
    let lib = Some("node_modules/lib");
    let nested = Some("node_modules/host/node_modules/lib");
    let none = serde_json::json!({});
    for (lock, why) in [
        (peer_lock(none.clone(), lib, "1.0.0"), "invalid"),
        (peer_lock(none.clone(), None, "2.0.0"), "missing"),
        (peer_lock(none.clone(), nested, "2.0.0"), "PEER LOCAL"),
    ] {
        let found = problem(&lock, &[], false);
        assert_eq!(found_at(found.clone()), host, "{why}");
        if why == "PEER LOCAL" {
            assert!(found.expect("found").detail.contains("PEER LOCAL"));
        }
    }
    for (lock, overridden, why) in [
        (peer_lock(none.clone(), lib, "2.0.0"), &[][..], "valid"),
        (
            peer_lock(none.clone(), lib, "1.0.0"),
            &[("node_modules/host", "lib")][..],
            "overridden",
        ),
        (
            peer_lock(
                serde_json::json!({ "dependencies": { "lib": "^1.0.0" } }),
                lib,
                "1.0.0",
            ),
            &[][..],
            "a regular dependency replaces the peer",
        ),
        (
            peer_lock(
                serde_json::json!({ "bundleDependencies": ["lib"] }),
                lib,
                "1.0.0",
            ),
            &[][..],
            "bundled",
        ),
    ] {
        assert_eq!(problem(&lock, overridden, false), None, "{why}");
    }
}

#[test]
fn peer_specs_npm_reflink_cannot_check_go_to_npm() {
    let loose = |lib: &str, meta: bool| {
        let mut extra = serde_json::json!({ "peerDependencies": { "lib": "^2.0.0beta" } });
        if meta {
            extra["peerDependenciesMeta"] = serde_json::json!({ "lib": { "optional": true } });
        }
        peer_lock(extra, Some("node_modules/lib"), lib)
    };
    let host = Some(("node_modules/host".to_owned(), "lib".to_owned()));
    for lib in ["1.0.0", "2.0.0"] {
        let found = problem(&loose(lib, false), &[], false);
        assert!(
            found
                .as_ref()
                .is_some_and(|f| f.detail.contains("can't check")),
            "{lib}: {found:?}"
        );
        assert_eq!(found_at(found), host, "{lib}");
    }
    assert_eq!(
        problem(
            &loose("1.0.0", false),
            &[("node_modules/host", "lib")],
            false
        ),
        None
    );
    assert!(problem(&loose("1.0.0", true), &[], false).is_some());
    assert_eq!(problem(&loose("1.0.0", true), &[], true), None);
    let dropped = |lib: &str| {
        let extra = serde_json::json!({ "peerDependencies": { "lib": "^2.0.0 || insiders" } });
        problem(&peer_lock(extra, Some("node_modules/lib"), lib), &[], false)
    };
    assert_eq!(dropped("2.0.0"), None);
    let found = dropped("1.0.0").expect("an invalid peer");
    assert!(
        found.detail.contains("does not satisfy"),
        "{}",
        found.detail
    );
    assert_eq!(
        problem(&workspace_lock("^1.0.0beta", "2.0.0"), &[], false),
        None
    );
}

#[test]
fn missing_and_invalid_dependencies_count_only_where_npm_resolves_them() {
    let lock = |root: serde_json::Value, reaches: &str, host: serde_json::Value| {
        let mut packages = serde_json::json!({
            "": { "workspaces": ["packages/a"], "dependencies": root },
            "node_modules/a": { "resolved": "packages/a", "link": true },
            "packages/a": { "version": "1.0.0" },
            "node_modules/mid": { "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
            "node_modules/other": { "version": "1.0.0" },
            "node_modules/tagged": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/tagged/-/tagged-1.0.0.tgz"
            },
            "node_modules/host": host
        });
        packages[reaches]["dependencies"]["mid"] = serde_json::json!("1.0.0");
        serde_json::json!({ "lockfileVersion": 3, "packages": packages }).to_string()
    };
    let host = |fields: serde_json::Value| {
        let mut host = serde_json::json!({ "version": "1.0.0" });
        for (key, value) in fields.as_object().expect("object") {
            host[key] = value.clone();
        }
        host
    };
    let needs = || serde_json::json!({ "dependencies": { "zlib": "1.0.0", "lib": "^2.0.0" } });
    let none = serde_json::json!({});
    let root = "";
    let from_host = |name: &str| Some(("node_modules/host".to_owned(), name.to_owned()));
    for (case, lock, expected) in [
        (
            "the root reaches it",
            lock(none.clone(), root, host(needs())),
            from_host("lib"),
        ),
        (
            "a nested entry is missing, so the wrong version resolves",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({ "dependencies": { "mid": "~1.0.0", "other": "^2.0.0" } })),
            ),
            from_host("other"),
        ),
        (
            "an optional dependency resolves to the wrong version",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({ "optionalDependencies": { "other": "2.x || 3.x" } })),
            ),
            from_host("other"),
        ),
        (
            "every version is in range",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({
                    "dependencies": { "mid": "^1.0.0", "other": "1.x || 3.x" },
                    "optionalDependencies": { "a": "1.0.0" }
                })),
            ),
            None,
        ),
        (
            "npm-reflink can't check the spec",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({ "dependencies": { "tagged": "github:owner/tagged" } })),
            ),
            None,
        ),
        (
            "the bundled package has another version",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({
                    "dependencies": { "other": "^2.0.0" }, "bundleDependencies": ["other"]
                })),
            ),
            None,
        ),
        (
            "npm skips it on this platform",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({
                    "optional": true, "os": ["none"], "dependencies": { "lib": "^2.0.0" }
                })),
            ),
            from_host("lib"),
        ),
        (
            "an alias",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({ "dependencies": { "nick": "npm:other@1.0.0" } })),
            ),
            from_host("nick"),
        ),
        (
            "bundled",
            lock(
                none.clone(),
                root,
                host(serde_json::json!({
                    "dependencies": { "lib": "^2.0.0" }, "bundleDependencies": ["lib"]
                })),
            ),
            None,
        ),
        (
            "only a workspace reaches it",
            lock(none.clone(), "packages/a", host(needs())),
            None,
        ),
        (
            "nothing reaches it",
            lock(none.clone(), "node_modules/mid", host(needs())),
            None,
        ),
        (
            "an earlier problem of the root wins",
            lock(serde_json::json!({ "gone": "1.0.0" }), root, host(needs())),
            Some((String::new(), "gone".to_owned())),
        ),
    ] {
        assert_eq!(found_at(problem(&lock, &[], false)), expected, "{case}");
    }
    let wrong = lock(
        none,
        root,
        host(serde_json::json!({ "dependencies": { "other": "^2.0.0" } })),
    );
    let overridden = [("node_modules/host", "other")];
    assert_eq!(problem(&wrong, &overridden, false), None, "overridden");
}

#[test]
fn a_tag_git_or_url_dependency_on_a_package_without_an_origin_waits_for_npm() {
    let lock = |reaches: &str, kind: &str, spec: &str, host_fields: serde_json::Value| {
        let mut host = serde_json::json!({ "version": "1.0.0" });
        for (key, value) in host_fields.as_object().expect("object") {
            host[key] = value.clone();
        }
        host[kind]["part"] = spec.into();
        let mut packages = serde_json::json!({
            "": { "workspaces": ["packages/a"] },
            "node_modules/a": { "resolved": "packages/a", "link": true },
            "packages/a": { "version": "1.0.0" },
            "node_modules/host": host,
            "node_modules/part": { "version": "1.0.0", "inBundle": true }
        });
        packages[reaches]["dependencies"]["host"] = "1.0.0".into();
        serde_json::json!({ "lockfileVersion": 3, "packages": packages }).to_string()
    };
    let unchecked = |lock: &str, overridden: &[(&str, &str)], specs: UncheckedSpecs| {
        let found = problem_with(lock, overridden, false, true, specs);
        found.map(|edge| (edge.from, edge.name, edge.unchecked))
    };
    let none = serde_json::json!({});
    let commit = format!("git+ssh://git@example.com/part.git#{}", "a".repeat(40));
    for (case, lock, waits) in [
        (
            "a tag",
            lock("", "dependencies", "latest", none.clone()),
            true,
        ),
        (
            "an aliased tag",
            lock("", "optionalDependencies", "npm:part@next", none.clone()),
            true,
        ),
        (
            "a peer on a tag",
            lock("", "peerDependencies", "latest", none.clone()),
            true,
        ),
        (
            "a Git commit",
            lock("", "dependencies", &commit, none.clone()),
            true,
        ),
        (
            "a URL",
            lock(
                "",
                "dependencies",
                "https://example.com/part.tgz",
                none.clone(),
            ),
            true,
        ),
        (
            "a package npm skips on this platform",
            lock(
                "",
                "dependencies",
                "latest",
                serde_json::json!({ "optional": true, "os": ["none"] }),
            ),
            true,
        ),
        (
            "the package bundles it itself",
            lock(
                "",
                "dependencies",
                "latest",
                serde_json::json!({ "bundleDependencies": ["part"] }),
            ),
            false,
        ),
        (
            "only a workspace reaches it",
            lock("packages/a", "dependencies", "latest", none.clone()),
            false,
        ),
        (
            "a version in range",
            lock("", "dependencies", "^1.0.0", none),
            false,
        ),
    ] {
        let expected = waits.then(|| ("node_modules/host".to_owned(), "part".to_owned(), true));
        assert_eq!(
            unchecked(&lock, &[], UncheckedSpecs::ResolvedAgain),
            expected,
            "{case}"
        );
        assert_eq!(
            unchecked(&lock, &[], UncheckedSpecs::ConfirmedByNpm),
            None,
            "confirmed: {case}"
        );
        let overridden = [("node_modules/host", "part")];
        assert_eq!(
            unchecked(&lock, &overridden, UncheckedSpecs::ResolvedAgain),
            None,
            "overridden: {case}"
        );
    }
    let outside = lock("", "dependencies", "^2.0.0", serde_json::json!({}));
    let expected = Some(("node_modules/host".to_owned(), "part".to_owned(), false));
    assert_eq!(
        unchecked(&outside, &[], UncheckedSpecs::ConfirmedByNpm),
        expected,
        "npm's answers don't cover a version outside its range"
    );
}

#[test]
fn older_npm_resolves_a_missing_optional_dependency_of_a_package_with_an_invalid_bundled_one() {
    let lock = |bundler: serde_json::Value, bundled: serde_json::Value| {
        let mut bundler = bundler;
        bundler["version"] = serde_json::json!("1.0.0");
        bundler["bundleDependencies"] = serde_json::json!(["b"]);
        bundler["optionalDependencies"] = serde_json::json!({ "gone": "1.0.0" });
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": { "dependencies": { "a": "1.0.0" } },
                "node_modules/a": bundler,
                "node_modules/a/node_modules/b": bundled
            }
        })
        .to_string()
    };
    let on = |spec: &str| serde_json::json!({ "dependencies": { "b": spec } });
    let bundled = serde_json::json!({ "version": "1.0.0", "inBundle": true });
    let tagged = serde_json::json!({
        "version": "1.0.0", "inBundle": true, "resolved": "https://registry.npmjs.org/b/-/b-1.0.0.tgz"
    });
    for (case, lock, expected) in [
        ("out of range", lock(on("2.0.0"), bundled.clone()), true),
        ("a tag", lock(on("latest"), bundled.clone()), true),
        (
            "a peer in its own folder",
            lock(
                serde_json::json!({ "peerDependencies": { "b": "1.0.0" } }),
                bundled.clone(),
            ),
            true,
        ),
        ("in range", lock(on("^1.0.0"), bundled), false),
        (
            "a tag of a registry package",
            lock(on("latest"), tagged),
            false,
        ),
    ] {
        let found = found_at(problem_for(&lock, &[], false, false));
        let gone = || ("node_modules/a".to_owned(), "gone".to_owned());
        assert_eq!(found, expected.then(gone), "{case}");
    }
}

#[test]
fn an_edge_the_resolver_has_checked_is_no_problem() {
    let raw = serde_json::json!({
        "lockfileVersion": 3,
        "packages": {
            "": { "dependencies": { "host": "1.0.0", "lib": "1.0.0" } },
            "node_modules/host": {
                "version": "1.0.0",
                "dependencies": { "lib": "npm:other@1.x" },
            },
            "node_modules/lib": { "version": "1.0.0" },
        },
    })
    .to_string();
    let lock = parse(&raw);
    let packages = lock.packages.as_ref().unwrap();
    let graph = crate::eligibility::build_lockfile_graph(packages, &BTreeSet::new(), false);
    let with = |left_open| {
        first_problem_edge(
            packages,
            &graph,
            &BTreeSet::new(),
            false,
            Some(&BTreeSet::new()),
            &mut || false,
            UncheckedSpecs::ConfirmedByNpm,
            &|| true,
            left_open,
        )
        .map(|edge| (edge.from, edge.name))
    };
    let edge = ("node_modules/host".to_owned(), "lib".to_owned());
    assert_eq!(with(LeftOpen::Nothing), Some(edge));
    let mut checked = OpenEdges::default();
    checked.record("node_modules/host", "lib");
    assert_eq!(with(LeftOpen::Listed(&checked)), None);
}
