use super::*;
use crate::overrides::npm11::{loading_adds_no_contexts, npm11_load_contexts};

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
fn a_package_below_a_link_is_left_out() {
    let packages = r#"{
        "": { "dependencies": { "lib": "file:lib" } },
        "lib": { "version": "1.0.0", "dependencies": { "o": "1" } },
        "node_modules/lib/node_modules/o": { "version": "1.0.0" },
        "node_modules/lib": { "resolved": "lib", "link": true }
    }"#;
    assert_contexts(
        OverrideConflictMode::Semantic,
        packages,
        r#"{ "o": "1.0.0" }"#,
        &[("lib", ""), ("lib", "")],
    );
}

#[test]
fn a_link_without_a_folder_is_left_out() {
    let packages = r#"{
        "": { "dependencies": { "lib": "file:lib", "a": "1" } },
        "node_modules/a": { "version": "1.0.0" },
        "node_modules/lib": { "resolved": "lib", "link": true }
    }"#;
    assert_contexts(
        OverrideConflictMode::Semantic,
        packages,
        r#"{ "a": "1.0.0" }"#,
        &[("a", "a")],
    );
}

#[test]
fn a_rule_with_a_range_is_compared_with_any_spec_as_npm_does() {
    let applies = |spec: &str| {
        let packages = format!(
            r#"{{
                "": {{ "dependencies": {{ "p": "1" }} }},
                "node_modules/p": {{ "version": "1.0.0", "dependencies": {{ "a": "{spec}" }} }},
                "node_modules/a": {{ "version": "1.0.0" }}
            }}"#
        );
        let semantic = runtime(OverrideConflictMode::Semantic);
        let loaded = load(semantic, &packages, r#"{ "a@^1.0.0": "^2.0.0" }"#).unwrap();
        loaded[0] == ("a".to_owned(), "a@^1.0.0".to_owned())
    };
    for spec in [
        "latest",
        "file:../a",
        "./a",
        "o/r/a",
        "https://example.com/a.tgz",
        "npm:b@latest",
        "npm:b@1",
        "*",
        "",
        "o/r#semver:^1.0.0",
        "git+https://example.com/r.git#semver:%5E1.0.0",
    ] {
        assert!(applies(spec), "{spec}");
    }
    for spec in [
        "o/r",
        "github:o/r#main",
        "git+ssh://git@github.com/o/r.git#semver:^2.0.0",
        "npm:b@2",
        "^2.0.0",
    ] {
        assert!(!applies(spec), "{spec}");
    }
}

#[test]
fn a_folder_outside_the_project_adopts_a_package_listed_before_it() {
    assert_contexts(
        OverrideConflictMode::Semantic,
        r#"{
            "": { "dependencies": { "out": "file:../out" } },
            "node_modules/c": { "version": "1.0.0" },
            "../out/node_modules/f": { "version": "1.0.0", "dependencies": { "c": "1" } },
            "../out": { "version": "1.0.0", "dependencies": { "f": "1" } },
            "node_modules/out": { "resolved": "../out", "link": true }
        }"#,
        r#"{ "f": "1.0.0" }"#,
        &[("../out", ""), ("../out/f", "f"), ("out", "")],
    );
}

#[test]
fn only_rules_that_apply_the_same_everywhere_need_no_loading() {
    let needs_loading = |conflict_mode, overrides: &str| {
        let lock = r#"{ "lockfileVersion": 3, "packages": {
            "": { "dependencies": { "a": "1.0.0", "b": "^2.0.0" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "b": "^2.0.0" } },
            "node_modules/b": { "version": "2.0.0" }
        } }"#;
        let lock = Lockfile::parse(lock).unwrap();
        let packages = lock.packages.as_ref().unwrap();
        let manifest = format!(r#"{{ "overrides": {overrides} }}"#);
        let manifest: Manifest<'_> = serde_json::from_str(&manifest).unwrap();
        let tree = OverrideTree::build(manifest.overrides.as_ref().unwrap(), &manifest)
            .unwrap()
            .unwrap();
        let workspaces = BTreeSet::new();
        let index = DependencyIndex::new(&tree, packages, &workspaces, false);
        let found = propagate_contexts(&tree, &index, &workspaces, true, true, false).unwrap();
        !loading_adds_no_contexts(&tree, &found.edges_with_rules, runtime(conflict_mode))
    };
    for (overrides, expected) in [
        (r#"{ "b": "2.0.0" }"#, false),
        (r#"{ "a": "1.0.0", "b@2": "2.0.0" }"#, false),
        (r#"{ "b@1": "1.0.0", "b@2": "2.0.0" }"#, false),
        (r#"{ "b@1": "1.0.0" }"#, true),
        (r#"{ "b@2": "2.0.0", "b@^2.0.0": "2.0.0" }"#, true),
        (r#"{ "a": { "b": "2.0.0" } }"#, true),
    ] {
        let mode = OverrideConflictMode::Semantic;
        assert_eq!(needs_loading(mode, overrides), expected, "{overrides}");
    }
    let mode = OverrideConflictMode::Structural;
    assert!(needs_loading(mode, r#"{ "b": "2.0.0" }"#));
}
