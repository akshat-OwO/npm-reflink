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

const LINK_IN_A_FOLDER: &str = r#", "node_modules/l": { "resolved": "outside", "link": true },
    "outside": { "version": "1.0.0" },
    "outside/node_modules/k": { "resolved": "kept", "link": true },
    "kept": { "version": "1.0.0" }"#;
const LINK_TO_A_PACKAGE: &str =
    r#", "node_modules/l": { "resolved": "node_modules/leaf", "link": true }"#;
const LINK_TO_THE_ROOT: &str = r#", "node_modules/l": { "resolved": "", "link": true }"#;
const LINKS: [&str; 6] = [
    LINKED,
    AWAY,
    NESTED_LINKS,
    LINK_IN_A_FOLDER,
    LINK_TO_A_PACKAGE,
    LINK_TO_THE_ROOT,
];
const CHILD_BEFORE_ITS_PARENT: &str = r#", "node_modules/p/node_modules/q": { "version": "1.0.0" },
    "node_modules/p": { "version": "1.0.0" }"#;

#[test]
fn a_rule_that_npm_matches_through_linked_folders_is_accepted() {
    let fits = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "1.5.0" } }"#;
    let never_applied = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "3.0.0" } }"#;
    for linked in LINKS {
        let verify = |order, overrides| verify_shared_host(order, linked, overrides, BEFORE_11_2);
        assert_eq!(verify(LOADED_THROUGH_A_FIRST, fits), Ok(()), "{linked}");
        for order in OTHER_ORDERS {
            assert_eq!(verify(order, never_applied), Ok(()), "{order:?} {linked}");
        }
    }
}

#[test]
fn a_rule_that_npm_breaks_through_linked_folders_is_rejected() {
    let too_high = r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "3.0.0" } }"#;
    for linked in LINKS {
        assert_eq!(
            not_satisfied_at(verify_shared_host(
                LOADED_THROUGH_A_FIRST,
                linked,
                too_high,
                BEFORE_11_2
            )),
            ("node_modules/b".to_owned(), "d@3.0.0".to_owned()),
            "{linked}"
        );
    }
}

#[test]
fn a_linked_folder_is_checked_against_the_package_its_own_link_reaches() {
    let verify = |linked: &str, hoisted: &str| {
        let packages = format!(
            r#"{{ "": {{ "dependencies": {{ "b": "1.0.0", "l": "file:outside" }} }},
                "node_modules/b": {{ "version": "1.0.0", "dependencies": {{ "k": "^1.0.0" }} }},
                "node_modules/k": {{ "version": "{hoisted}" }},
                "node_modules/l": {{ "resolved": "outside", "link": true }},
                "outside": {{ "version": "1.0.0", "dependencies": {{ "k": "^1.0.0" }} }},
                "outside/node_modules/k": {{ "resolved": "kept", "link": true }},
                "kept": {{ "name": "k", "version": "{linked}" }} }}"#
        );
        let overrides = r#"{ "k": "1.0.0", "b": { "k": ">=1.0.0" } }"#;
        verify_raw_with_runtime(&packages, overrides, &[], BEFORE_11_2)
    };
    assert_eq!(verify("1.0.0", "2.0.0"), Ok(()));
    assert_eq!(
        not_satisfied_at(verify("2.0.0", "1.0.0")),
        ("outside".to_owned(), "k@1.0.0".to_owned())
    );
}

#[test]
fn loading_a_link_matches_the_edge_that_reaches_it_once_more() {
    let verify = |second: &str, third: &str| {
        let packages = format!(
            r#"{{ "": {{ "dependencies": {{ "b": "1.0.0", "m": "file:outside/m" }} }},
                "node_modules/b": {{ "version": "1.0.0", "dependencies": {{ "m": "^1.0.0" }} }}
                {NESTED_LINKS} }}"#
        );
        let overrides = format!(
            r#"{{ "b": {{
                "m@>=3.0.0": "{third}", "m@~2.0.0": "{second}", "m": ">=1.0.0 <2.5.0"
            }} }}"#
        );
        verify_raw_with_runtime(&packages, &overrides, &[], BEFORE_11_2)
    };
    assert_eq!(verify("3.0.0", "1.0.0"), Ok(()));
    assert_eq!(
        not_satisfied_at(verify(">=1.0.0", "3.0.0")),
        ("node_modules/b".to_owned(), "m@3.0.0".to_owned())
    );
}

#[test]
fn an_unknown_load_order_leaves_rules_matched_by_another_value_to_npm() {
    let verify = |overrides| {
        verify_shared_host(
            LOADED_THROUGH_A_FIRST,
            CHILD_BEFORE_ITS_PARENT,
            overrides,
            BEFORE_11_2,
        )
    };
    assert_eq!(
        verify(r#"{ "a": { "d": ">=1.0.0" }, "c": { "d": "1.5.0" } }"#),
        Ok(())
    );
    assert_unsupported(
        verify(r#"{ "a": { "d": ">=1.0.0" }, "c": { "d@>=2.0.0": "1.5.0" } }"#),
        "by the value another override gave it",
    );
}

#[test]
fn a_package_with_one_dependent_context_also_matches_its_own_value() {
    for linked in LINKS.into_iter().chain([CHILD_BEFORE_ITS_PARENT]) {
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
