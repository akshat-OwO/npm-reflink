use super::*;

fn specs_npm_loads(
    tree: &Value,
    overrides: &Value,
    workspaces: &[&str],
    matches_raw_spec: bool,
) -> BTreeMap<String, Option<String>> {
    let runtime = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    };
    verified_overrides(
        &tree.to_string(),
        &overrides.to_string(),
        workspaces,
        runtime,
    )
    .expect("verified")
    .overridden
    .into_iter()
    .map(|((from, name), spec)| {
        let from = from.rsplit('/').next().unwrap_or_default();
        (format!("{from} > {name}"), spec)
    })
    .collect()
}

fn specs(expected: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
    expected
        .iter()
        .map(|(edge, spec)| ((*edge).to_owned(), spec.map(str::to_owned)))
        .collect()
}

#[test]
fn npm10_keeps_the_range_of_an_edge_that_lost_its_nested_override() {
    let tree = json!({
        "": { "name": "root", "dependencies": { "p": "^1" } },
        "node_modules/d": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
        "node_modules/e": { "version": "8.5.0" },
        "node_modules/p": { "version": "1.0.0", "dependencies": { "d": "^1", "q": "^1" } },
        "node_modules/q": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
    });
    let overrides = json!({ "p": { "e": "8.5.0" } });

    assert_eq!(
        specs_npm_loads(&tree, &overrides, &[], false),
        specs(&[("d > e", Some("^8.0.0")), ("q > e", Some("8.5.0"))])
    );
    assert_eq!(
        specs_npm_loads(&tree, &overrides, &[], true),
        specs(&[("d > e", Some("8.5.0")), ("q > e", Some("8.5.0"))])
    );
}

#[test]
fn npm10_keeps_the_range_of_a_workspaces_own_dependency() {
    let tree = json!({
        "": { "name": "root", "dependencies": { "p": "^1" }, "workspaces": ["packages/*"] },
        "node_modules/e": { "version": "8.5.0" },
        "node_modules/p": { "version": "1.0.0", "dependencies": { "e": "^8.0.0" } },
        "node_modules/ws": { "resolved": "packages/ws", "link": true },
        "packages/ws": { "version": "1.0.0", "dependencies": { "e": "^8.1.0" } },
    });
    let overrides = json!({ "e": "8.5.0" });

    for (matches_raw_spec, workspace_spec) in [(false, "^8.1.0"), (true, "8.5.0")] {
        assert_eq!(
            specs_npm_loads(&tree, &overrides, &["packages/ws"], matches_raw_spec),
            specs(&[("p > e", Some("8.5.0")), ("ws > e", Some(workspace_spec))])
        );
    }
}

fn shared_by_a_and_b() -> Value {
    json!({
        "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "shared": "^1" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "shared": "^1" } },
        "node_modules/leaf": { "version": "1.5.0" },
        "node_modules/shared": { "version": "1.0.0", "dependencies": { "leaf": "^1.0.0" } },
    })
}

#[test]
fn load_order_decides_only_between_overrides_of_unrelated_parents() {
    for (why, overrides, expected) in [
        (
            "only one parent has a rule",
            json!({ "a": { "leaf": "^1.2.0" }, "b": { "other": "1" } }),
            None,
        ),
        (
            "the parents' rules differ",
            json!({ "a": { "leaf": "^1.2.0" }, "b": { "leaf": "^1.3.0" } }),
            None,
        ),
        (
            "npm can drop a rule that both parents have",
            json!({ "a": { "leaf": "^1.2.0" }, "b": { "leaf": "^1.2.0" } }),
            None,
        ),
        (
            "npm takes the nested rule over the root's",
            json!({ "leaf": "^1.1.0", "a": { "leaf": "^1.2.0" } }),
            Some("^1.2.0"),
        ),
        (
            "npm takes the nested rule over the dependency's own range",
            json!({ "a": { "leaf": "^1.2.0" } }),
            Some("^1.2.0"),
        ),
    ] {
        assert_eq!(
            specs_npm_loads(&shared_by_a_and_b(), &overrides, &[], true),
            specs(&[("shared > leaf", expected)]),
            "{why}"
        );
    }
}
