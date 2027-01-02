use super::*;

fn tree_with(fields: Value) -> Value {
    let mut host = json!({ "version": "1.0.0" });
    for (key, value) in fields.as_object().unwrap() {
        host[key] = value.clone();
    }
    json!({
        "": { "dependencies": { "host": "1.0.0" } },
        "node_modules/host": host,
    })
}

#[test]
fn an_override_needs_no_package_npm_leaves_out() {
    let optional_peer = json!({
        "peerDependencies": { "extra": "^1" },
        "peerDependenciesMeta": { "extra": { "optional": true } },
    });
    let optional = json!({ "optionalDependencies": { "extra": "^1" } });
    let bundled = json!({
        "optionalDependencies": { "extra": "^1" },
        "bundleDependencies": ["extra"],
    });
    let left_out = [("optional peer", optional_peer), ("optional", optional)];
    for (case, fields) in left_out {
        for overrides in [
            json!({ "extra": "2.0.0" }),
            json!({ "host": { "extra": "2.0.0" } }),
        ] {
            let verified = verify_with(&tree_with(fields.clone()), overrides, &[]);
            assert_eq!(verified, Ok(()), "{case}");
        }
    }
    for fields in [
        json!({ "dependencies": { "extra": "^1" } }),
        json!({ "peerDependencies": { "extra": "^1" } }),
        bundled,
    ] {
        assert_unsupported(
            verify_with(&tree_with(fields), json!({ "extra": "2.0.0" }), &[]),
            "`node_modules/host`'s dependency `extra`, which the lockfile does not lock",
        );
    }
}

#[test]
fn an_unneeded_package_in_a_cycle_carries_its_override_on_npm_11() {
    let packages = r#"{
        "": { "name": "root", "version": "1.0.0", "dependencies": { "f": ">=1.0.0" } },
        "node_modules/e": { "version": "1.5.0", "dependencies": { "f": "^2.0.0" } },
        "node_modules/f": { "version": "2.0.0", "dependencies": { "e": "^2.0.0" } },
        "node_modules/f/node_modules/e": { "version": "2.0.0" }
    }"#;
    let overrides = r#"{ "e": { "e": "1.5.0" } }"#;
    for conflict_mode in [
        OverrideConflictMode::Structural,
        OverrideConflictMode::Semantic,
    ] {
        let runtime = OverrideRuntime {
            conflict_mode,
            matches_raw_spec: true,
            workspace_mode: WorkspaceOverrideMode::Forwarded,
        };
        let result = verify_raw_with_runtime(packages, overrides, &[], runtime);
        assert_eq!(
            not_satisfied_at(result),
            ("node_modules/f".to_owned(), "e@1.5.0".to_owned()),
            "{conflict_mode:?}"
        );
    }

    let without_unneeded = r#"{
        "": { "name": "root", "version": "1.0.0", "dependencies": { "f": ">=1.0.0" } },
        "node_modules/f": { "version": "2.0.0", "dependencies": { "e": "^2.0.0" } },
        "node_modules/f/node_modules/e": { "version": "2.0.0" }
    }"#;
    let runtime = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::Forwarded,
    };
    assert_eq!(
        verify_raw_with_runtime(without_unneeded, overrides, &[], runtime),
        Ok(())
    );
}
