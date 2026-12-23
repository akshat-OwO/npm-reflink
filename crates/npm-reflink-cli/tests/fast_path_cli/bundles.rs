use super::*;

#[test]
fn packages_npm_expects_in_a_bundle_are_left_out() {
    let fake_install = TempDir::new().unwrap();
    let needs = |names: &[&str]| -> serde_json::Value {
        let dependencies: BTreeMap<&str, &str> =
            names.iter().map(|name| (*name, "1.0.0")).collect();
        serde_json::json!({ "dependencies": dependencies })
    };
    let mut bundler = needs(&["copy", "own"]);
    bundler["bundleDependencies"] = serde_json::json!(["copy"]);

    let cases = [
        (
            "the copy needs a package beside it",
            needs(&["own"]),
            vec![("own", serde_json::json!({}))],
            vec!["own"],
        ),
        (
            "the copy's peer is beside it",
            serde_json::json!({ "peerDependencies": { "own": "*" } }),
            vec![("own", serde_json::json!({}))],
            vec!["own"],
        ),
        (
            "the package beside it needs another one",
            needs(&["own"]),
            vec![("own", needs(&["deep"])), ("deep", serde_json::json!({}))],
            vec!["deep", "own"],
        ),
        (
            "only the bundler needs the package",
            serde_json::json!({}),
            vec![("own", serde_json::json!({}))],
            vec![],
        ),
    ];
    for (label, copy, beside, left_out) in cases {
        let project = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let store_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let manifest = |name: &str, fields: &serde_json::Value| {
            let mut manifest = fields.clone();
            manifest["name"] = name.into();
            manifest["version"] = "1.0.0".into();
            serde_json::to_vec(&manifest).unwrap()
        };
        let locked = |name: &str, fields: &serde_json::Value, copies: &[(&str, &[u8])]| {
            let own = manifest(name, fields);
            let mut files = vec![("package.json", own.as_slice(), 0o644)];
            files.extend(
                copies
                    .iter()
                    .map(|(path, content)| (*path, *content, 0o644)),
            );
            let (tgz, integrity) = build_tgz(&files);
            write_cacache_blob(cache_dir.path(), &integrity, &tgz);
            let mut entry = fields.clone();
            entry["version"] = "1.0.0".into();
            entry["resolved"] =
                format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz").into();
            entry["integrity"] = integrity.to_sri().into();
            entry
        };
        let root = serde_json::json!({
            "name": "bundles",
            "version": "1.0.0",
            "dependencies": { "bundler": "1.0.0" },
        });
        let copied = manifest("copy", &copy);
        let mut entries = serde_json::json!({
            "": root,
            "node_modules/bundler":
                locked("bundler", &bundler, &[("node_modules/copy/package.json", &copied)]),
        });
        for (name, fields) in &beside {
            entries[format!("node_modules/bundler/node_modules/{name}")] =
                locked(name, fields, &[]);
        }
        write_json_file(&project.path().join("package.json"), &root);
        write_json_file(
            &project.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "bundles",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": entries,
            }),
        );

        let opts = test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--no-audit"],
        );
        let result = run_fast_path(&opts, &Materializer::new()).unwrap();
        assert_eq!(
            (result.status, result.reason, result.added),
            (
                FastPathStatus::Done,
                None,
                1 + beside.len() - left_out.len()
            ),
            "{label}"
        );
        let hidden: serde_json::Value = serde_json::from_slice(
            &fs::read(project.path().join("node_modules/.package-lock.json")).unwrap(),
        )
        .unwrap();
        for (name, _) in &beside {
            let loc = format!("node_modules/bundler/node_modules/{name}");
            let is_left_out = left_out.contains(name);
            assert!(project.path().join(&loc).is_dir(), "{label}: {name}");
            let files = tree_paths(project.path(), &loc);
            let expected: &[&str] = if is_left_out { &[] } else { &["package.json"] };
            assert_eq!(files, expected, "{label}: {name}");
            assert_eq!(
                hidden["packages"][&loc]["inBundle"]
                    .as_bool()
                    .unwrap_or(false),
                is_left_out,
                "{label}: {name}"
            );
        }
    }
}
