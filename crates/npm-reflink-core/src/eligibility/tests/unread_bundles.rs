use serde_json::json;

use super::*;

#[test]
fn a_listed_bundle_is_read_only_when_it_can_change_what_npm_skips() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let npm_dir = dir.path().join("npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        r#"{"name":"npm","version":"10.9.11"}"#,
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: PathBuf::new(),
        npm_dir,
        node_version: None,
    };
    let entry = |name: &str, fields: serde_json::Value| {
        let mut entry = json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
            "optional": true,
        });
        entry
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        entry
    };
    let bundler = json!({
        "dependencies": { "copy": "1.0.0", "beside": "1.0.0" },
        "bundleDependencies": ["copy"],
    });
    let read = BTreeSet::from(["node_modules/bundler".to_owned()]);
    for (label, beside, unfit, expected) in [
        ("nothing ties them", json!({}), json!({}), BTreeSet::new()),
        (
            "an optional dependency",
            json!({ "optionalDependencies": { "unfit": "1.0.0" } }),
            json!({}),
            BTreeSet::new(),
        ),
        (
            "it needs the skipped package",
            json!({ "dependencies": { "unfit": "1.0.0" } }),
            json!({}),
            read.clone(),
        ),
        (
            "it needs what the skipped package needs",
            json!({ "dependencies": { "shared": "1.0.0" } }),
            json!({ "dependencies": { "shared": "1.0.0" } }),
            read,
        ),
    ] {
        let root = json!({
            "name": "root", "version": "1.0.0",
            "optionalDependencies": { "bundler": "1.0.0", "unfit": "1.0.0" },
        });
        let mut skipped = entry("unfit", unfit);
        skipped["os"] = json!(["npm-reflink-nowhere"]);
        let lockfile = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                "node_modules/bundler": entry("bundler", bundler.clone()),
                "node_modules/bundler/node_modules/beside": entry("beside", beside),
                "node_modules/bundler/node_modules/copy":
                    { "version": "1.0.0", "inBundle": true, "optional": true },
                "node_modules/shared": entry("shared", json!({})),
                "node_modules/unfit": skipped,
            },
        });
        fs::write(dir.path().join("package.json"), root.to_string()).unwrap();
        fs::write(dir.path().join("package-lock.json"), lockfile.to_string()).unwrap();
        let decision = evaluate_dir(
            dir.path(),
            &["ci".to_owned()],
            test_platform(),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        );
        let Eligibility::Eligible(plan) = decision else {
            unreachable!("{label}: {decision:?}")
        };
        assert_eq!(plan.unpack_skips.unread_bundlers, expected, "{label}");
    }
}
