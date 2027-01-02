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

    let child_before_its_parent = r#"{
        "": { "name": "root", "version": "1.0.0", "dependencies": { "f": ">=1.0.0", "z": "1" } },
        "node_modules/z/node_modules/q": { "version": "1.0.0" },
        "node_modules/e": { "version": "1.5.0", "dependencies": { "f": "^2.0.0" } },
        "node_modules/f": { "version": "2.0.0", "dependencies": { "e": "^2.0.0" } },
        "node_modules/f/node_modules/e": { "version": "2.0.0" },
        "node_modules/z": { "version": "1.0.0", "dependencies": { "q": "1" } }
    }"#;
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
        not_satisfied_at(verify_raw_with_runtime(
            child_before_its_parent,
            overrides,
            &[],
            runtime
        )),
        ("node_modules/f".to_owned(), "e@1.5.0".to_owned())
    );
    assert_eq!(
        verify_raw_with_runtime(without_unneeded, overrides, &[], runtime),
        Ok(())
    );
}

#[test]
fn npm11_override_loader_handles_20000_package_chain_and_cycle_on_small_stack() {
    let runtime = OverrideRuntime {
        conflict_mode: OverrideConflictMode::Semantic,
        matches_raw_spec: true,
        workspace_mode: WorkspaceOverrideMode::Forwarded,
    };
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let count = 20_000usize;
            let build = |cyclic: bool| -> String {
                use std::fmt::Write;
                let mut out = String::with_capacity(count * 96);
                let _ = write!(
                    out,
                    r#"{{"":{{"name":"root","version":"1.0.0","dependencies":{{"p{:05}":"1.0.0"}}}}"#,
                    count - 1
                );
                for i in 0..count {
                    let _ = write!(out, r#","node_modules/p{i:05}":{{"version":"1.0.0""#);
                    if i > 0 {
                        let prev = i - 1;
                        let _ = write!(out, r#","dependencies":{{"p{prev:05}":"1.0.0"}}"#);
                    } else if cyclic {
                        let last = count - 1;
                        let _ = write!(out, r#","dependencies":{{"p{last:05}":"1.0.0"}}"#);
                    }
                    out.push('}');
                }
                out.push('}');
                out
            };

            let chain = build(false);
            let chain_ok = verify_raw_with_runtime(
                &chain,
                r#"{"p19999":{"p00000":"1.0.0"}}"#,
                &[],
                runtime,
            );
            assert_eq!(chain_ok, Ok(()));
            let chain_miss = verify_raw_with_runtime(
                &chain,
                r#"{"p19999":{"p00000":"2.0.0"}}"#,
                &[],
                runtime,
            );
            assert_eq!(
                not_satisfied_at(chain_miss),
                ("node_modules/p00001".to_owned(), "p00000@2.0.0".to_owned())
            );

            let cycle = build(true);
            let cycle_ok = verify_raw_with_runtime(
                &cycle,
                r#"{"p19999":{"p00000":"1.0.0"}}"#,
                &[],
                runtime,
            );
            assert_eq!(cycle_ok, Ok(()));
            let cycle_miss = verify_raw_with_runtime(
                &cycle,
                r#"{"p00000":{"p19999":"2.0.0"}}"#,
                &[],
                runtime,
            );
            assert_eq!(
                not_satisfied_at(cycle_miss),
                ("node_modules/p00000".to_owned(), "p19999@2.0.0".to_owned())
            );
        })
        .unwrap();
    handle.join().unwrap();
}
