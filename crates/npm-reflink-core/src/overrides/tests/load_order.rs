use super::*;
use crate::overrides::npm11::npm11_load_contexts;

fn load(
    runtime: OverrideRuntime,
    packages: &str,
    overrides: &str,
) -> Result<Vec<(String, String)>, IneligibleReason> {
    let lock = format!(r#"{{ "lockfileVersion": 3, "packages": {packages} }}"#);
    let lock = Lockfile::parse(&lock).unwrap();
    let manifest = format!(r#"{{ "overrides": {overrides} }}"#);
    let manifest: Manifest<'_> = serde_json::from_str(&manifest).unwrap();
    let tree = OverrideTree::build(manifest.overrides.as_ref().unwrap(), &manifest)
        .unwrap()
        .unwrap();
    let loaded = npm11_load_contexts(
        &tree,
        lock.packages.as_ref().unwrap(),
        &lock.package_order,
        &BTreeSet::new(),
        false,
        runtime,
    )?;
    let mut contexts: Vec<(String, String)> = loaded
        .contexts
        .into_iter()
        .filter(|(loc, _)| !loc.is_empty())
        .map(|(loc, ctx)| (loc.replace("node_modules/", ""), tree.describe(ctx)))
        .collect();
    contexts.sort();
    Ok(contexts)
}

fn runtime(conflict_mode: OverrideConflictMode) -> OverrideRuntime {
    OverrideRuntime {
        conflict_mode,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::Forwarded,
    }
}

fn owned(contexts: &[(&str, &str)]) -> Vec<(String, String)> {
    contexts
        .iter()
        .map(|&(loc, ctx)| (loc.to_owned(), ctx.to_owned()))
        .collect()
}

fn assert_contexts(
    conflict_mode: OverrideConflictMode,
    packages: &str,
    overrides: &str,
    expected: &[(&str, &str)],
) {
    let loaded = load(runtime(conflict_mode), packages, overrides);
    assert_eq!(loaded, Ok(owned(expected)));
}

#[test]
fn a_package_reached_before_its_nested_copy_loads_passes_the_override_on() {
    assert_contexts(
        OverrideConflictMode::Semantic,
        r#"{
            "": { "dependencies": { "b": "1", "d": "1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "1" } },
            "node_modules/c": { "version": "1.0.0" },
            "node_modules/d": { "version": "1.0.0", "dependencies": { "b": "1" } },
            "node_modules/d/node_modules/b": { "version": "1.0.0" }
        }"#,
        r#"{ "d": { "x": "1" } }"#,
        &[("b", ""), ("c", "d"), ("d", "d"), ("d/b", "d")],
    );
}

#[test]
fn unrelated_contexts_merge_only_where_npm_merges_them() {
    let packages = r#"{
        "": { "dependencies": { "a": "1", "b": "1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "1" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "1" } },
        "node_modules/c": { "version": "1.0.0", "dependencies": { "d": "1" } },
        "node_modules/d": { "version": "1.0.0" }
    }"#;
    for (conflict_mode, shared) in [
        (OverrideConflictMode::Semantic, ""),
        (OverrideConflictMode::SemanticWithoutMerge, "a"),
        (OverrideConflictMode::Structural, "a"),
    ] {
        assert_contexts(
            conflict_mode,
            packages,
            r#"{ "a": { "x": "1" }, "b": { "y": "1" } }"#,
            &[("a", "a"), ("b", "b"), ("c", shared), ("d", shared)],
        );
    }
}

#[test]
fn a_name_listed_as_peer_and_dependency_loads_twice() {
    assert_contexts(
        OverrideConflictMode::Semantic,
        r#"{
            "": { "dependencies": { "e": "1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "e": "1" } },
            "node_modules/e": {
                "version": "1.0.0",
                "dependencies": { "e": "1" },
                "peerDependencies": { "e": "1" }
            }
        }"#,
        r#"{ "x": "1" }"#,
        &[],
    );
}

#[test]
fn a_package_listed_before_its_parent_still_loads() {
    assert_contexts(
        OverrideConflictMode::Semantic,
        r#"{
            "": { "dependencies": { "z": "1" } },
            "node_modules/o": { "version": "2.0.0" },
            "node_modules/z/node_modules/o": { "version": "1.0.0" },
            "node_modules/z/node_modules/q": { "version": "1.0.0", "dependencies": { "o": "1" } },
            "node_modules/z": { "version": "1.0.0", "dependencies": { "q": "1" } }
        }"#,
        r#"{ "o": "1.0.0" }"#,
        &[("z", ""), ("z/o", "o"), ("z/q", "")],
    );
}

#[test]
fn a_link_passes_overrides_on_only_where_npm_does() {
    let packages = r#"{
        "": { "dependencies": { "lib": "file:lib" } },
        "lib": { "version": "1.0.0", "dependencies": { "a": "1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "b": "1" } },
        "node_modules/b": { "version": "1.0.0" },
        "node_modules/lib": { "resolved": "lib", "link": true }
    }"#;
    for (workspace_mode, expected) in [
        (
            WorkspaceOverrideMode::Forwarded,
            &[("a", "a"), ("b", "a > b"), ("lib", ""), ("lib", "")][..],
        ),
        (WorkspaceOverrideMode::NotForwarded, &[("lib", "")]),
    ] {
        let runtime = OverrideRuntime {
            workspace_mode,
            ..runtime(OverrideConflictMode::Semantic)
        };
        let loaded = load(runtime, packages, r#"{ "a": { "b": "1.0.0" } }"#);
        assert_eq!(loaded, Ok(owned(expected)), "{workspace_mode:?}");
    }
}

#[test]
fn a_package_below_a_link_is_left_to_npm() {
    let packages = r#"{
        "": { "dependencies": { "lib": "file:lib" } },
        "lib": { "version": "1.0.0", "dependencies": { "o": "1" } },
        "node_modules/lib/node_modules/o": { "version": "1.0.0" },
        "node_modules/lib": { "resolved": "lib", "link": true }
    }"#;
    let loaded = load(
        runtime(OverrideConflictMode::Semantic),
        packages,
        r#"{ "o": "1.0.0" }"#,
    );
    assert!(
        matches!(loaded, Err(IneligibleReason::UnsupportedOverride { .. })),
        "{loaded:?}"
    );
}
