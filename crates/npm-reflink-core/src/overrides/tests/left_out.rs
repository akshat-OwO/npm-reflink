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
