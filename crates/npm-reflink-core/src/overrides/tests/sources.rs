use super::*;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn runtime(matches_raw_spec: bool) -> OverrideRuntime {
    OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec,
        workspace_mode: WorkspaceOverrideMode::Conservative,
    }
}

fn sources(packages: &Value, overrides: Value) -> Result<Vec<SourceEdge>, IneligibleReason> {
    verified_overrides(
        &packages.to_string(),
        &overrides.to_string(),
        &[],
        runtime(true),
    )
    .map(|verified| verified.sources)
}

fn git_tree() -> Value {
    let mut tree = hoisted_tree();
    tree["node_modules/c"]["resolved"] =
        json!(format!("git+ssh://git@github.com/user/c.git#{COMMIT}"));
    tree
}

fn linked_tree() -> Value {
    json!({
        "": {
            "dependencies": { "a": "^1" },
            "devDependencies": { "c": "file:stubs/c" },
        },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/c": { "resolved": "stubs/c", "link": true },
        "stubs/c": { "version": "1.0.0" },
    })
}

fn edge(from: &str, value: &str) -> SourceEdge {
    SourceEdge {
        from: from.to_owned(),
        name: "c".to_owned(),
        raw_spec: "^1".to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn a_git_override_matches_the_repository_and_commit_npm_locked() {
    let same_commit = format!("github:user/c#{COMMIT}");
    for value in ["github:user/c", "github:user/c#main", same_commit.as_str()] {
        assert_eq!(
            sources(&git_tree(), json!({ "c": value })),
            Ok(vec![
                edge("node_modules/a", value),
                edge("node_modules/b", value)
            ])
        );
    }
    let other_commit = format!("github:user/c#{}", COMMIT.replace('0', "f"));
    let longer_commit = format!("{same_commit}0");
    for value in [
        "github:other/c",
        other_commit.as_str(),
        longer_commit.as_str(),
    ] {
        assert_unsupported(
            sources(&git_tree(), json!({ "c": value })).map(|_| ()),
            "can't be matched to locked `node_modules/c`",
        );
    }
    assert_unsupported(
        sources(&hoisted_tree(), json!({ "c": "github:user/c" })).map(|_| ()),
        "can't be matched to locked `node_modules/c`",
    );
}

#[test]
fn a_git_override_replaces_the_original_range_on_every_npm() {
    let mut tree = git_tree();
    tree["node_modules/c"]["version"] = json!("2.0.0");
    for matches_raw_spec in [false, true] {
        let verified = verify_raw_with_runtime(
            &tree.to_string(),
            r#"{ "c": "github:user/c" }"#,
            &[],
            runtime(matches_raw_spec),
        );
        assert_eq!(verified, Ok(()), "matches_raw_spec={matches_raw_spec}");
    }
}

#[test]
fn a_folder_override_matches_the_folder_npm_linked() {
    for value in ["$c", "file:stubs/c", "file:./stubs/c", "./stubs/c"] {
        let from_dependent: Vec<_> = sources(&linked_tree(), json!({ "a": { "c": value } }))
            .unwrap()
            .into_iter()
            .map(|edge| edge.from)
            .collect();
        assert_eq!(from_dependent, ["node_modules/a"], "{value}");
    }
    let mut with_dependencies = linked_tree();
    with_dependencies["stubs/c"]["dependencies"] = json!({ "a": "^1" });
    for (tree, value) in [
        (linked_tree(), "file:stubs/other"),
        (linked_tree(), "./stubs/other"),
        (with_dependencies, "file:stubs/c"),
    ] {
        assert_unsupported(
            sources(&tree, json!({ "a": { "c": value } })).map(|_| ()),
            "can't be matched to locked",
        );
    }
}

#[test]
fn source_overrides_npm_may_apply_to_some_versions_only_stay_unsupported() {
    assert_unsupported(
        sources(&git_tree(), json!({ "c@^1": "github:user/c" })).map(|_| ()),
        "value `github:user/c`",
    );
    let in_folder = format!("github:user/c#path:x::{}", COMMIT.replace('0', "f"));
    for value in [
        "github:user/c#semver%3A%5E2",
        "github:user/c#path:x::semver:^2",
        in_folder.as_str(),
    ] {
        assert_unsupported(
            sources(&git_tree(), json!({ "c": value })).map(|_| ()),
            &format!("value `{value}`"),
        );
    }
    let mut raw_git = git_tree();
    raw_git["node_modules/a"]["dependencies"] = json!({ "c": "github:user/c#main" });
    assert_unsupported(
        sources(&raw_git, json!({ "c": "github:user/c" })).map(|_| ()),
        "which `node_modules/a` needs as `c@github:user/c#main`",
    );
    for value in [
        "file:~/c",
        "file:stubs/%63",
        "file:node_modules/c",
        "file:.",
        ".",
    ] {
        assert_unsupported(
            sources(&linked_tree(), json!({ "a": { "c": value } })).map(|_| ()),
            value,
        );
    }
}
