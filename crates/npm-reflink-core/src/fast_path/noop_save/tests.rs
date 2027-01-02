use super::lists_what_npm_resolved;

fn saved(name: &str, packages: &str) -> String {
    format!(r#"{{"name":"{name}","version":"1.0.0","packages":{{{packages}}}}}"#)
}

#[test]
fn a_hidden_lockfile_is_current_only_with_the_entries_npm_resolved() {
    let a = r#""node_modules/a":{"version":"1.0.0"}"#;
    let resolved = saved("p", &format!(r#""":{{}},{a}"#));
    assert!(lists_what_npm_resolved(&saved("p", a), None, &resolved));
    for (case, hidden) in [
        ("other name", saved("q", a)),
        (
            "other flags",
            saved("p", r#""node_modules/a":{"version":"1.0.0","dev":true}"#),
        ),
        (
            "unknown package",
            saved("p", &format!(r#"{a},"node_modules/b":{{}}"#)),
        ),
    ] {
        assert!(!lists_what_npm_resolved(&hidden, None, &resolved), "{case}");
    }
    let extraneous = saved("p", r#""node_modules/a":{"extraneous":true}"#);
    assert!(!lists_what_npm_resolved(&extraneous, None, &extraneous));

    let with_extra = r#"{"name":"p","version":"1.0.0","zzz":1,"packages":{"":{},"node_modules/a":{"version":"1.0.0"}}}"#;
    let hidden_without_extra = saved("p", a);
    let hidden_with_extra = "{\n  \"name\": \"p\",\n  \"version\": \"1.0.0\",\n  \"zzz\": 1,\n  \"packages\": {\n    \"node_modules/a\": {\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
    assert!(!lists_what_npm_resolved(
        &hidden_without_extra,
        None,
        with_extra
    ));
    assert!(lists_what_npm_resolved(hidden_with_extra, None, with_extra));
}

#[test]
fn bundled_packages_need_the_lockfile_npm_resolved() {
    let resolved = saved(
        "p",
        r#""node_modules/a/node_modules/b":{"version":"1.0.0","inBundle":true}"#,
    );
    let other = saved("p", "");
    assert!(lists_what_npm_resolved(
        &resolved,
        Some(&resolved),
        &resolved
    ));
    for package_lock in [None, Some(other.as_str())] {
        assert!(!lists_what_npm_resolved(&resolved, package_lock, &resolved));
    }
}
