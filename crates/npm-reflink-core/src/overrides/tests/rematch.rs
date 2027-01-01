use super::*;

const LOADED_THROUGH_A_FIRST: [&str; 4] = ["a", "b", "c", "d"];
const OTHER_ORDERS: [[&str; 4]; 4] = [
    ["c", "d", "a", "b"],
    ["b", "c", "d", "a"],
    ["d", "b", "a", "c"],
    ["b", "a", "d", "c"],
];
const BEFORE_11_2: OverrideRuntime = OverrideRuntime {
    conflict_mode: OverrideConflictMode::Unchecked,
    matches_raw_spec: false,
    workspace_mode: WorkspaceOverrideMode::Conservative,
};

fn verify_shared_host(
    order: [&str; 4],
    linked: &str,
    overrides: &str,
    runtime: OverrideRuntime,
) -> Result<(), IneligibleReason> {
    let entry = |name: &str| match name {
        "a" | "c" => json!({ "version": "1.0.0", "dependencies": { "b": "^1.0.0" } }),
        "b" => json!({ "version": "1.0.0", "dependencies": { "d": "^1.0.0" } }),
        "d" => json!({ "version": "1.5.0", "dependencies": { "leaf": "1.0.0" } }),
        _ => json!({ "version": "1.0.0" }),
    };
    let root = json!({ "dependencies": { "a": "1.0.0", "c": "1.0.0" } });
    let packages: Vec<String> = order
        .iter()
        .chain(&["leaf"])
        .map(|name| format!(r#""node_modules/{name}": {}"#, entry(name)))
        .collect();
    let packages = format!(r#"{{ "": {root}, {}{linked} }}"#, packages.join(", "));
    verify_raw_with_runtime(&packages, overrides, &[], runtime)
}

#[test]
fn before_11_2_a_reloaded_edge_matches_the_value_its_last_override_gave_it() {
    let another_value = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "3.0.0" } }"#;
    let nested = r#"{
        "a": { "d": ">=1.0.0" },
        "c": { "d@>=2.0.0": { ".": "1.5.0", "leaf": "2.0.0" } }
    }"#;
    let own_value = r#"{ "b": { "d@>=2.0.0": "2.5.0", "d": ">=1.0.0" } }"#;
    let unkeyed = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d": "1.5.0" } }"#;
    let verify = |order, overrides| verify_shared_host(order, "", overrides, BEFORE_11_2);
    let rejected = |from: &str, spec: &str| (from.to_owned(), spec.to_owned());

    assert_eq!(
        not_satisfied_at(verify(LOADED_THROUGH_A_FIRST, another_value)),
        rejected("node_modules/b", "d@3.0.0")
    );
    assert_eq!(
        not_satisfied_at(verify(LOADED_THROUGH_A_FIRST, nested)),
        rejected("node_modules/d", "leaf@2.0.0")
    );
    for order in OTHER_ORDERS {
        for overrides in [another_value, nested] {
            assert_eq!(verify(order, overrides), Ok(()), "{order:?} {overrides}");
        }
    }
    for order in OTHER_ORDERS.into_iter().chain([LOADED_THROUGH_A_FIRST]) {
        assert_eq!(verify(order, unkeyed), Ok(()), "{order:?}");
        assert_eq!(
            not_satisfied_at(verify(order, own_value)),
            rejected("node_modules/b", "d@2.5.0"),
            "{order:?}"
        );
        let since_11_2 = OverrideRuntime {
            conflict_mode: OverrideConflictMode::Semantic,
            matches_raw_spec: true,
            ..BEFORE_11_2
        };
        let result = verify_shared_host(order, "", another_value, since_11_2);
        assert_eq!(result, Ok(()), "{order:?} since 11.2");
    }
}

const LINKED: &str = r#", "node_modules/l": { "resolved": "outside", "link": true },
    "outside": { "version": "1.0.0" }"#;
const AWAY: &str = r#", "node_modules/l": { "resolved": "../away", "link": true },
    "../away": { "version": "1.0.0" }"#;
const NESTED_LINKS: &str = r#", "node_modules/l": { "resolved": "outside", "link": true },
    "outside": { "version": "1.0.0" },
    "node_modules/m": { "resolved": "outside/m", "link": true },
    "outside/m": { "version": "1.0.0" }"#;

#[test]
fn links_to_folders_keep_the_load_order_known_unless_they_are_nested() {
    let another_value = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "1.5.0" } }"#;
    for linked in [LINKED, AWAY] {
        let verify = |order, overrides| verify_shared_host(order, linked, overrides, BEFORE_11_2);
        assert_eq!(verify(LOADED_THROUGH_A_FIRST, another_value), Ok(()));
        let rejected = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "3.0.0" } }"#;
        assert_eq!(
            not_satisfied_at(verify(LOADED_THROUGH_A_FIRST, rejected)),
            ("node_modules/b".to_owned(), "d@3.0.0".to_owned())
        );
        for order in OTHER_ORDERS {
            assert_eq!(verify(order, rejected), Ok(()), "{order:?}");
        }
    }
    let verify = |overrides| {
        verify_shared_host(LOADED_THROUGH_A_FIRST, NESTED_LINKS, overrides, BEFORE_11_2)
    };
    assert_eq!(
        verify(r#"{ "a": { "d": ">=1.0.0" }, "c": { "d": "1.5.0" } }"#),
        Ok(())
    );
    assert_unsupported(
        verify(another_value),
        "by the value another override gave it",
    );
}

#[test]
fn a_package_with_one_dependent_context_also_matches_its_own_value() {
    for linked in [LINKED, AWAY, NESTED_LINKS] {
        let verify =
            |overrides| verify_shared_host(LOADED_THROUGH_A_FIRST, linked, overrides, BEFORE_11_2);
        assert_eq!(
            not_satisfied_at(verify(
                r#"{ "b": { "d@>=2.0.0": "2.5.0", "d": ">=1.0.0" } }"#
            )),
            ("node_modules/b".to_owned(), "d@2.5.0".to_owned()),
            "{linked}"
        );
        let lost_rule = r#"{ "b": { "d@>=1.6.0": "1.5.0" } }"#;
        assert_eq!(verify(lost_rule), Ok(()), "{linked}");

        let packages = format!(
            r#"{{ "": {{ "dependencies": {{ "d": "^1.0.0" }} }},
                "node_modules/d": {{ "version": "1.5.0" }}{linked} }}"#
        );
        let from_the_root = r#"{ "d@>=2.0.0": "2.5.0", "d": ">=1.0.0" }"#;
        assert!(
            matches!(
                verify_raw_with_runtime(&packages, from_the_root, &[], BEFORE_11_2),
                Err(IneligibleReason::OverrideConflict { .. })
            ),
            "{linked}"
        );
    }
}
