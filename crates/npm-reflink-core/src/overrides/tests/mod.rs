mod support;

use serde_json::{Value, json};
use support::*;

use super::*;
use crate::lockfile::Lockfile;

#[test]
fn name_and_range_keys_match_edges_like_get_edge_rule() {
    assert_eq!(verify(json!({ "c": "^1.5.0" })), Ok(()));
    assert_eq!(
        not_satisfied_at(verify(json!({ "c": "2.0.0" }))),
        ("node_modules/a".to_owned(), "c@2.0.0".to_owned())
    );
    assert_eq!(verify(json!({ "c@^2": "3.0.0" })), Ok(()));
    assert_eq!(verify(json!({ "c@^1": "1.5.0" })), Ok(()));
    let mut tree = hoisted_tree();
    tree["node_modules/c"]["version"] = json!("2.0.0");
    assert_eq!(verify_with(&tree, json!({ "c": "2.0.0" }), &[]), Ok(()));
    assert_eq!(verify_with(&tree, json!({ "c@^1": "2.0.0" }), &[]), Ok(()));
    let z_after_c = r#"{
            "": { "dependencies": { "z": "^1" } },
            "node_modules/c": { "version": "2.0.0" },
            "node_modules/z": { "version": "1.0.0", "dependencies": { "c": "^1" } }
        }"#;
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            z_after_c,
            r#"{ "c@^1": "2.0.0" }"#,
            &[],
            OverrideRuntime {
                conflict_mode: OverrideConflictMode::Semantic,
                matches_raw_spec: false,
                workspace_mode: WorkspaceOverrideMode::Conservative,
            },
        )),
        ("node_modules/z".to_owned(), "c@^1".to_owned())
    );
    assert_eq!(
        verify_raw_with_runtime(
            z_after_c,
            r#"{ "c@^1": "2.0.0" }"#,
            &[],
            OverrideRuntime {
                conflict_mode: OverrideConflictMode::Semantic,
                matches_raw_spec: true,
                workspace_mode: WorkspaceOverrideMode::Conservative,
            },
        ),
        Ok(())
    );
    assert_eq!(verify(json!({ "c": "*", "d": "" })), Ok(()));
}

#[test]
fn nested_overrides_and_dot_key_apply_within_their_subtree() {
    assert_eq!(verify(json!({ "a": { "c": "1.5.0" } })), Ok(()));
    assert_eq!(
        not_satisfied_at(verify(json!({ "a": { "c": "1.4.0" } }))),
        ("node_modules/a".to_owned(), "c@1.4.0".to_owned())
    );
    assert_eq!(
        not_satisfied_at(verify(json!({ "a": { "d": "2.0.0" } }))),
        ("node_modules/c".to_owned(), "d@2.0.0".to_owned())
    );
    assert_eq!(
        verify(json!({ "c": { ".": "^1.5.0", "d": "1.0.0" } })),
        Ok(())
    );
    assert_eq!(
        not_satisfied_at(verify(json!({ "c": { ".": "^1.6.0" } }))),
        ("node_modules/a".to_owned(), "c@^1.6.0".to_owned())
    );
    assert_eq!(
        verify(json!({ "a": { "x": "1" }, "b": { "x": "1" } })),
        Ok(())
    );
    assert_unsupported(
        verify(json!({ "a": { "x": "1" }, "b": { "x": "2" } })),
        "conflicting overrides `a` and `b`",
    );
}

#[test]
fn unrelated_conflicting_overrides_fall_back() {
    assert_unsupported(
        verify(json!({ "a": { "x": "1.0.0" }, "b": { "x": "2.0.0" } })),
        "conflicting overrides `a` and `b`",
    );
    assert_unsupported(
        verify(json!({ "a": "^1", "x": "1.0.0", "b": { "x": "2.0.0" } })),
        "conflicting overrides `a` and `b`",
    );
    assert_unsupported(
        verify(json!({ "a": { "*": "1.0.0" }, "b": { "*": "2.0.0" } })),
        "conflicting overrides `a` and `b`",
    );
    for overrides in [
        json!({ "a": { "x": "1.0.0-alpha.1" }, "b": { "x": "*" } }),
        json!({ "a": { "x": "*" }, "b": { "x": "1.0.0-alpha.1" } }),
    ] {
        assert_unsupported(verify(overrides), "conflicting overrides `a` and `b`");
    }
    assert_unsupported(
        verify(json!({ "a": { "x": "<0.0.0-0" }, "b": { "x": "<0.0.0-0" } })),
        "conflicting overrides `a` and `b`",
    );
    let mut leaf_c = hoisted_tree();
    leaf_c["node_modules/c"] = json!({ "version": "1.5.0" });
    leaf_c.as_object_mut().unwrap().remove("node_modules/d");
    assert_eq!(
        verify_with(
            &leaf_c,
            json!({ "a": { "x": "1.0.0" }, "b": { "x": "2.0.0" } }),
            &[]
        ),
        Ok(())
    );
}

#[test]
fn structural_mode_preserves_fallback_for_incomparable_overrides() {
    assert_unsupported(
        verify_raw_with_mode(
            &hoisted_tree(),
            r#"{ "a": "^1", "b": "^1" }"#,
            &[],
            OverrideConflictMode::Structural,
        ),
        "unrelated overrides `a` and `b`",
    );
    assert_unsupported(
        verify_raw_with_mode(
            &two_glob_majors(),
            r#"{ "glob@10": "10.4.5", "glob@11": "11.0.3" }"#,
            &[],
            OverrideConflictMode::Structural,
        ),
        "unrelated overrides `glob@10` and `glob@11`",
    );
    assert_eq!(
        verify_raw_with_mode(
            &hoisted_tree(),
            r#"{ "a": { "c": "1.5.0" } }"#,
            &[],
            OverrideConflictMode::Structural,
        ),
        Ok(())
    );
    assert_unsupported(
        verify_raw_with_mode(
            &hoisted_tree(),
            r#"{ "d": "1.0.0" }"#,
            &[],
            OverrideConflictMode::UnsupportedRuntime,
        ),
        "npm 11.6.3",
    );
    assert_eq!(
        verify_raw_with_mode(
            &hoisted_tree(),
            r#"{}"#,
            &[],
            OverrideConflictMode::UnsupportedRuntime,
        ),
        Ok(())
    );
}

#[test]
fn common_ancestor_propagates_and_detects_indirect_conflicts() {
    let deep_tree = |d_version: &str, e_version: &str| {
        json!({
            "": { "name": "root", "dependencies": { "p": "^1" } },
            "node_modules/p": { "version": "1.0.0", "dependencies": { "a": "^1", "b": "^1" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "1.0.0", "dependencies": { "d": "^1" } },
            "node_modules/d": { "version": d_version, "dependencies": { "e": "^1" } },
            "node_modules/e": { "version": e_version },
        })
    };
    let overrides = json!({
        "p": {
            "d": "^1.5.0",
            "e": "1.0.0",
            "a": { "d": "^1.0.0" },
            "b": { "d": "^1.2.0" }
        }
    });
    assert_eq!(
        verify_with(&deep_tree("1.5.0", "1.0.0"), overrides.clone(), &[]),
        Ok(())
    );
    assert_eq!(
        not_satisfied_at(verify_with(
            &deep_tree("1.3.0", "1.0.0"),
            overrides.clone(),
            &[]
        )),
        ("node_modules/c".to_owned(), "d@^1.5.0".to_owned())
    );
    assert_eq!(
        not_satisfied_at(verify_with(&deep_tree("1.5.0", "1.2.0"), overrides, &[])),
        ("node_modules/d".to_owned(), "e@1.0.0".to_owned())
    );

    let three_way = json!({
        "": { "name": "root", "dependencies": { "p": "^1", "q": "^1" } },
        "node_modules/p": { "version": "1.0.0", "dependencies": { "a": "^1", "b": "^1" } },
        "node_modules/q": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/c": { "version": "1.0.0", "dependencies": { "d": "^1" } },
        "node_modules/d": { "version": "1.0.0" },
    });
    assert_unsupported(
        verify_with(
            &three_way,
            json!({
                "p": {
                    "x": "1.0.0",
                    "a": { "x": "^1.0.0 || ^2.0.0" },
                    "b": { "x": "^1.0.0 || ^2.0.0" }
                },
                "q": { "x": "2.0.0" }
            }),
            &[],
        ),
        "conflicting overrides `p` and `q`",
    );
}

#[test]
fn references_aliases_and_root_conflicts() {
    let mut tree = hoisted_tree();
    tree[""]["devDependencies"] = json!({ "c": "^1.2.0" });
    assert_eq!(verify_with(&tree, json!({ "c": "$c" }), &[]), Ok(()));
    assert_unsupported(
        verify_with(&tree, json!({ "c": "$missing" }), &[]),
        "does not name a root dependency",
    );

    let mut aliased = hoisted_tree();
    aliased["node_modules/c"] = json!({ "name": "c-fork", "version": "2.1.0" });
    assert_eq!(
        verify_with(&aliased, json!({ "c": "npm:c-fork@^2" }), &[]),
        Ok(())
    );
    assert_eq!(
        verify_with(&aliased, json!({ "c": "npm:c-fork" }), &[]),
        Ok(())
    );
    assert!(matches!(
        verify_with(&aliased, json!({ "c": "npm:other@^2" }), &[]),
        Err(IneligibleReason::OverrideNotSatisfied { .. })
    ));

    assert_eq!(
        verify(json!({ "a": "1.0.0" })),
        Err(IneligibleReason::OverrideConflict {
            name: "a".to_owned(),
            spec: "^1".to_owned(),
            override_spec: "1.0.0".to_owned(),
        })
    );
    assert!(matches!(
        verify(json!({ "a": { ".": "1.0.0", "c": "1.5.0" } })),
        Err(IneligibleReason::OverrideConflict { .. })
    ));
    assert_eq!(verify(json!({ "a": "^1" })), Ok(()));
}

#[test]
fn syntax_outside_the_verified_subset_is_unsupported() {
    let cases = [
        (json!("c"), "not an object"),
        (json!(["c"]), "not an object"),
        (json!({ "c": 1 }), "neither a string nor an object"),
        (json!({ "c": { ".": 1 } }), "non-string `.` value"),
        (json!({ "c@latest": "1.5.0" }), "override key `c@latest`"),
        (json!({ "C": "1.5.0" }), "override key `C`"),
        (json!({ "../c": "1.5.0" }), "override key `../c`"),
        (json!({ "c.tgz": "1.5.0" }), "override key `c.tgz`"),
        (
            json!({ "favicon.ico": "1.0.0" }),
            "override key `favicon.ico`",
        ),
        (
            json!({ "node_modules": "1.0.0" }),
            "override key `node_modules`",
        ),
        (json!({ "c": "latest" }), "value `latest`"),
        (json!({ "c": "github:user/c" }), "value `github:user/c`"),
        (json!({ "c": "file:../c" }), "value `file:../c`"),
        (json!({ "c": ">= 1.x.2" }), "value `>= 1.x.2`"),
        (
            json!({ "c": "npm:c-fork@latest" }),
            "value `npm:c-fork@latest`",
        ),
        (
            json!({ "c@^1": { "d": "1.0.0" }, "c@>=1": "2.0.0" }),
            "override `c@^1` has nested overrides and shares its package name",
        ),
        (
            json!({ "c@^1": { "d": "1.0.0" }, "c": "2.0.0" }),
            "override `c@^1` has nested overrides and shares its package name",
        ),
        (json!({ "*foo": "1.0.0" }), "override key `*foo`"),
        (json!({ "*@latest": "1.0.0" }), "override key `*@latest`"),
        (json!({ "*": { "C": "1.0.0" } }), "override key `C`"),
        (json!({ "*": 1 }), "neither a string nor an object"),
    ];
    for (overrides, needle) in cases {
        assert_unsupported(verify(overrides), needle);
    }

    let mut tree = hoisted_tree();
    tree["node_modules/b"]["dependencies"] = json!({ "c": "latest" });
    assert_unsupported(
        verify_with(&tree, json!({ "c@^1": "1.5.0" }), &[]),
        "`c@latest`",
    );
    assert_eq!(verify_with(&tree, json!({ "c": "^1.5.0" }), &[]), Ok(()));
    assert_eq!(verify(json!({})), Ok(()));
}

fn two_glob_majors() -> Value {
    json!({
        "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "glob": "^10.3.0" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "glob": "^11.0.0" } },
        "node_modules/glob": { "version": "10.4.5", "dependencies": { "minipass": "^7" } },
        "node_modules/b/node_modules/glob": {
            "version": "11.0.3",
            "dependencies": { "minipass": "^7" }
        },
        "node_modules/minipass": { "version": "7.1.2", "dependencies": { "safe": "^1" } },
        "node_modules/safe": { "version": "1.0.0" },
    })
}

#[test]
fn name_range_major_bump_tracks_npm_10_reload_parity_and_npm_11_raw_spec() {
    let npm10 = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: false,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };
    let npm11 = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };
    let npm11_0 = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Structural,
        matches_raw_spec: false,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };

    let nested_even = r#"{
            "": { "dependencies": { "glob": "^7", "rimraf": "^5" } },
            "node_modules/glob": { "version": "7.2.3" },
            "node_modules/rimraf": { "version": "5.0.10", "dependencies": { "glob": "^10.3.7" } },
            "node_modules/rimraf/node_modules/glob": { "version": "14.0.2" }
        }"#;
    let glob_overrides = r#"{ "glob@10": "14.0.2", "glob@11": "14.0.2" }"#;
    assert_eq!(
        verify_raw_with_runtime(nested_even, glob_overrides, &[], npm10),
        Ok(())
    );
    assert_eq!(
        verify_raw_with_runtime(nested_even, glob_overrides, &[], npm11),
        Ok(())
    );

    let nested_odd = r#"{
            "": { "dependencies": { "a": "^1", "c": "^0.5" } },
            "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/c": { "version": "0.5.0" },
            "node_modules/a/node_modules/c": { "version": "2.0.0" }
        }"#;
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            nested_odd,
            r#"{ "c@^1": "2.0.0" }"#,
            &[],
            npm10
        )),
        ("node_modules/a".to_owned(), "c@^1".to_owned())
    );
    assert_eq!(
        verify_raw_with_runtime(nested_odd, r#"{ "c@^1": "2.0.0" }"#, &[], npm11),
        Ok(())
    );

    let inherited_ancestor = r#"{
            "": { "dependencies": { "pkg-z": "^1.0.0" } },
            "node_modules/pkg-c": { "version": "2.0.0", "dependencies": { "pkg-a": "^1.0.0" } },
            "node_modules/pkg-c/node_modules/pkg-a": { "version": "1.0.0", "dependencies": { "pkg-c": "^0.5.0" } },
            "node_modules/pkg-c/node_modules/pkg-a/node_modules/pkg-c": { "version": "3.0.0" },
            "node_modules/pkg-z": { "version": "1.0.0", "dependencies": { "pkg-c": "^2.0.0" } }
        }"#;
    let two_c_rules = r#"{ "pkg-c@^1": "2.0.0", "pkg-c@^0.5": "3.0.0" }"#;
    for rt in [npm10, npm11_0] {
        assert_eq!(
            not_satisfied_at(verify_raw_with_runtime(
                inherited_ancestor,
                two_c_rules,
                &[],
                rt
            )),
            (
                "node_modules/pkg-c/node_modules/pkg-a".to_owned(),
                "pkg-c@^0.5.0".to_owned()
            )
        );
    }
    assert_eq!(
        verify_raw_with_runtime(inherited_ancestor, two_c_rules, &[], npm11),
        Ok(())
    );
}

#[test]
fn workspace_overrides_respect_runtime_forwarding_mode() {
    let forwarded = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::Forwarded,
    };
    let conservative = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: false,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };
    let unsupported_1114 = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::UnsupportedRuntime,
    };

    let direct_ws = |c_version: &str| {
        json!({
            "": { "name": "root", "workspaces": ["packages/*"] },
            "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "c": "^1" } },
            "node_modules/w": { "resolved": "packages/w", "link": true },
            "node_modules/c": { "version": c_version },
        })
        .to_string()
    };
    let ws = ["packages/w"];
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            &direct_ws("2.0.0"),
            r#"{ "c": "2.0.0" }"#,
            &ws,
            conservative,
        )),
        ("packages/w".to_owned(), "c@^1".to_owned())
    );
    assert_eq!(
        verify_raw_with_runtime(&direct_ws("2.0.0"), r#"{ "c": "2.0.0" }"#, &ws, forwarded),
        Ok(())
    );
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            &direct_ws("1.5.0"),
            r#"{ "c": "2.0.0" }"#,
            &ws,
            forwarded,
        )),
        ("packages/w".to_owned(), "c@2.0.0".to_owned())
    );
    assert_unsupported(
        verify_raw_with_runtime(
            &direct_ws("2.0.0"),
            r#"{ "c": "2.0.0" }"#,
            &ws,
            unsupported_1114,
        ),
        "npm 11.14.x",
    );

    let transitive_peer_ws = json!({
            "": { "name": "root", "workspaces": ["packages/*"], "devDependencies": { "eslint": "^10.0.0" } },
            "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "plugin": "^2.0.0" } },
            "node_modules/w": { "resolved": "packages/w", "link": true },
            "node_modules/plugin": { "version": "2.0.0", "peerDependencies": { "eslint": "^9" } },
            "node_modules/eslint": { "version": "10.0.0" },
        })
        .to_string();
    let nested_override = r#"{ "plugin": { "eslint": "^10.0.0" } }"#;
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            &transitive_peer_ws,
            nested_override,
            &ws,
            conservative,
        )),
        ("node_modules/plugin".to_owned(), "eslint@^9".to_owned())
    );
    assert_eq!(
        verify_raw_with_runtime(&transitive_peer_ws, nested_override, &ws, forwarded),
        Ok(())
    );

    let nested_into_ws = json!({
        "": { "name": "root", "workspaces": ["packages/*"], "dependencies": { "pkg-x": "^1" } },
        "packages/w": { "name": "w", "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/w": { "resolved": "./packages/w", "link": true },
        "node_modules/pkg-x": { "version": "1.0.0", "dependencies": { "w": "^1" } },
        "node_modules/c": { "version": "2.0.0" },
    })
    .to_string();
    assert_eq!(
        not_satisfied_at(verify_raw_with_runtime(
            &nested_into_ws,
            r#"{ "pkg-x": { "c": "2.0.0" } }"#,
            &ws,
            forwarded,
        )),
        ("packages/w".to_owned(), "c@^1".to_owned())
    );
}

#[test]
fn disjoint_nested_same_name_overrides_propagate_individually() {
    let tree = json!({
        "": { "name": "root", "dependencies": { "a": "^1", "b": "^1", "c": "^1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "minimatch": "^3.0.4" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "minimatch": "^5.1.0" } },
        "node_modules/c": { "version": "1.0.0", "dependencies": { "minimatch": "^11.0.0" } },
        "node_modules/a/node_modules/minimatch": {
            "version": "3.1.4",
            "dependencies": { "brace-expansion": "^1.1.7" }
        },
        "node_modules/a/node_modules/brace-expansion": { "version": "1.1.16" },
        "node_modules/b/node_modules/minimatch": {
            "version": "5.1.9",
            "dependencies": { "brace-expansion": "^2.0.1" }
        },
        "node_modules/b/node_modules/brace-expansion": { "version": "2.1.2" },
        "node_modules/minimatch": {
            "version": "11.0.10",
            "dependencies": { "brace-expansion": "^5.0.0" }
        },
        "node_modules/brace-expansion": { "version": "5.0.8" }
    });
    let overrides = r#"{
            "minimatch@3": { "brace-expansion": "^1.1.16" },
            "minimatch@5": { "brace-expansion": "^2.1.2" },
            "minimatch@9": { "brace-expansion": "^2.1.2" },
            "minimatch@10": { "brace-expansion": "^5.0.8" }
        }"#;
    assert_eq!(verify_raw(&tree, overrides, &[]), Ok(()));

    let mut wrong_nested = tree.clone();
    wrong_nested["node_modules/b/node_modules/brace-expansion"]["version"] = json!("2.0.1");
    assert_eq!(
        not_satisfied_at(verify_raw(&wrong_nested, overrides, &[])),
        (
            "node_modules/b/node_modules/minimatch".to_owned(),
            "brace-expansion@^2.1.2".to_owned()
        )
    );

    let mut multi_edge = tree.clone();
    multi_edge["node_modules/a"]["dependencies"]["minimatch"] = json!("^3.0.4 || ^5.1.0");
    assert_unsupported(verify_raw(&multi_edge, overrides, &[]), "also matches");

    assert_unsupported(
        verify_raw(
            &tree,
            r#"{ "minimatch@>=3": { "brace-expansion": "^1.1.16" }, "minimatch@5": { "brace-expansion": "^2.1.2" } }"#,
            &[],
        ),
        "has nested overrides and shares its package name",
    );
    assert_unsupported(
        verify_raw(
            &tree,
            r#"{ "minimatch": { "brace-expansion": "^1.1.16" }, "minimatch@5": "5.1.9" }"#,
            &[],
        ),
        "has nested overrides and shares its package name",
    );
}

#[test]
fn npm10_edges_keep_the_context_their_package_loaded_with() {
    let runtime = |matches_raw_spec| OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };
    let tree = |d_field: &str| {
        json!({
            "": { "name": "root", "dependencies": { "e": "9.0.0", "p": "^1" } },
            "node_modules/d": { "version": "1.0.0", d_field: { "e": "^8.0.0" } },
            "node_modules/e": { "version": "9.0.0" },
            "node_modules/p": {
                "version": "1.0.0",
                "dependencies": { "d": "^1", "q": "^1" },
                "peerDependencies": { "e": "^8.0.0" },
            },
            "node_modules/q": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
        })
    };
    let overrides = json!({ "p": { "e": "$e" } }).to_string();
    let edges = |tree: &Value, matches_raw_spec| {
        overridden_edges(
            &tree.to_string(),
            &overrides,
            &[],
            runtime(matches_raw_spec),
        )
        .map(|edges| edges.into_iter().collect::<Vec<_>>())
    };
    let edge = |from: &str| (from.to_owned(), "e".to_owned());

    let peer = tree("peerDependencies");
    assert_eq!(
        edges(&peer, false).expect("verified"),
        vec![edge("node_modules/p"), edge("node_modules/q")]
    );
    assert_eq!(
        edges(&peer, true).expect("verified"),
        vec![
            edge("node_modules/d"),
            edge("node_modules/p"),
            edge("node_modules/q")
        ]
    );

    let regular = tree("dependencies");
    let resolved_again = |tree: &Value, workspaces: &[&str], matches_raw_spec| {
        verified_overrides(
            &tree.to_string(),
            &overrides,
            workspaces,
            runtime(matches_raw_spec),
        )
        .expect("verified")
        .resolved_again
        .into_iter()
        .map(|edge| (edge.from, edge.name, edge.spec))
        .collect::<Vec<_>>()
    };
    assert_eq!(
        resolved_again(&regular, &[], false),
        vec![(
            "node_modules/d".to_owned(),
            "e".to_owned(),
            "^8.0.0".to_owned()
        )]
    );
    assert_eq!(
        edges(&regular, false).expect("verified"),
        vec![edge("node_modules/p"), edge("node_modules/q")]
    );
    assert!(resolved_again(&regular, &[], true).is_empty());
    assert!(edges(&regular, true).is_ok());

    let mut nested = regular.clone();
    nested["node_modules/d/node_modules/e"] = json!({ "version": "8.0.0" });
    let (from, spec) = not_satisfied_at(edges(&nested, false).map(|_| ()));
    assert_eq!(
        (from.as_str(), spec.as_str()),
        ("node_modules/d", "e@9.0.0")
    );
    let after =
        verified_overrides_after(&nested.to_string(), &overrides, &[], runtime(false), true)
            .expect("verified");
    assert!(after.resolved_again.is_empty());
    assert_eq!(
        after.overridden.into_keys().collect::<Vec<_>>(),
        vec![edge("node_modules/p"), edge("node_modules/q")]
    );

    let mut late = tree("dependencies");
    let d = late["node_modules/d"].take();
    let object = late.as_object_mut().unwrap();
    object.remove("node_modules/d");
    object.insert("node_modules/r".to_owned(), d);
    late["node_modules/p"]["dependencies"] = json!({ "q": "^1", "r": "^1" });
    assert_eq!(
        edges(&late, false).expect("verified"),
        vec![
            edge("node_modules/p"),
            edge("node_modules/q"),
            edge("node_modules/r")
        ]
    );
}

#[test]
fn registry_spec_valid_keeps_literal_star_apart_from_wildcard_ranges() {
    let check = |version: &str, spec: &str| {
        let raw = json!({
            "lockfileVersion": 3,
            "packages": { "node_modules/t": { "version": version } }
        });
        let raw = serde_json::to_string(&raw).expect("json");
        let lock = Lockfile::parse(&raw).expect("lockfile");
        let packages = lock.packages.as_ref().expect("packages");
        registry_spec_valid("node_modules/t", &packages["node_modules/t"], spec)
    };
    for (spec, npm) in [
        ("*", "TTT"),
        (" * ", "TTT"),
        ("", "TTT"),
        ("x", "TFT"),
        ("X", "TFT"),
        ("* || insiders", "TFT"),
        ("insiders || *", "TFT"),
        (" * || insiders ", "TFT"),
        ("*||insiders", "TFT"),
        ("x || insiders", "TFT"),
        (">=0.0.0 || insiders", "TFT"),
        ("* || insiders || next", "TFT"),
        (">=1.0.0 || insiders", "TFT"),
        (">=2.0.0-rc.0 || insiders", "FTT"),
        ("^2.0.0-rc.0 || insiders", "FTF"),
        ("2.0.0-rc.1 || insiders", "FTF"),
        ("npm:t@*", "TTT"),
        ("npm:t@* || insiders", "TFT"),
        ("npm:t@insiders || *", "TFT"),
        ("npm:t@x || insiders", "TFT"),
        ("npm:t@", "TTT"),
        ("npm:t", "TTT"),
        ("npm:t@ * ", "TTT"),
        ("npm:t@>=3.0.0 || insiders", "FFT"),
        ("npm:t@>=2.0.0-rc.0 || insiders", "FTT"),
    ] {
        for (version, expected) in ["1.0.0", "2.0.0-rc.1", "4.3.3"]
            .into_iter()
            .zip(npm.chars())
        {
            assert_eq!(
                check(version, spec),
                Some(expected == 'T'),
                "{version} for `{spec}`"
            );
        }
    }
}

#[test]
fn npm10_keeps_the_range_of_an_edge_that_lost_its_nested_override() {
    let tree = json!({
        "": { "name": "root", "dependencies": { "p": "^1" } },
        "node_modules/d": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
        "node_modules/e": { "version": "8.5.0" },
        "node_modules/p": { "version": "1.0.0", "dependencies": { "d": "^1", "q": "^1" } },
        "node_modules/q": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
    })
    .to_string();
    let overrides = json!({ "p": { "e": "8.5.0" } }).to_string();
    let specs = |matches_raw_spec| {
        let runtime = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        };
        verified_overrides(&tree, &overrides, &[], runtime)
            .expect("verified")
            .overridden
            .into_iter()
            .map(|((from, _), spec)| (from, spec))
            .collect::<Vec<_>>()
    };
    let edge = |from: &str, spec: &str| (from.to_owned(), spec.to_owned());

    assert_eq!(
        specs(false),
        [
            edge("node_modules/d", "^8.0.0"),
            edge("node_modules/q", "8.5.0")
        ]
    );
    assert_eq!(
        specs(true),
        [
            edge("node_modules/d", "8.5.0"),
            edge("node_modules/q", "8.5.0")
        ]
    );
}
