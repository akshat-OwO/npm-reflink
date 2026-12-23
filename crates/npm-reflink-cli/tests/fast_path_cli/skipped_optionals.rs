use super::*;

#[cfg(test)]
fn tree_paths(project: &Path, tree: &str) -> Vec<String> {
    snapshot_tree(&project.join(tree)).into_keys().collect()
}

#[test]
fn npm_10_keeps_the_parent_folders_of_skipped_packages_on_every_path() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let npm_dir = fake_install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        r#"{"name":"npm","version":"10.9.11"}"#,
    )
    .unwrap();

    let (tgz, integrity) = build_tgz(&[(
        "package.json",
        br#"{"name":"kept","version":"1.0.0","optionalDependencies":{"nested":"1.0.0"}}"#,
        0o644,
    )]);
    write_cacache_blob(cache_dir.path(), &integrity, &tgz);
    let entry = |name: &str, extra: serde_json::Value| {
        let base = name.rsplit('/').next().unwrap();
        let mut entry = serde_json::json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{base}-1.0.0.tgz"),
            "integrity": integrity.to_sri(),
        });
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    };
    let skipped = |name: &str| {
        entry(
            name,
            serde_json::json!({ "optional": true, "os": ["npm-reflink-nowhere"] }),
        )
    };
    let write_project = |mut root: serde_json::Value, mut packages: serde_json::Value| {
        root["name"] = "skipped-parents".into();
        root["version"] = "1.0.0".into();
        write_json_file(&project.path().join("package.json"), &root);
        packages[""] = root;
        write_json_file(
            &project.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "skipped-parents",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            }),
        );
    };
    let run_with = |args: &[&str]| {
        let opts = FastPathOptions {
            npm_major: Some(10),
            ..test_fast_path_opts(
                project.path(),
                scratch.path(),
                fake_install.path(),
                store_dir.path(),
                cache_dir.path(),
                args,
            )
        };
        run_fast_path(&opts, &Materializer::new()).unwrap()
    };
    let run = |command: &str| {
        let result = run_with(&[command, "--no-audit"]);
        (result.status, result.reason)
    };

    write_project(
        serde_json::json!({ "optionalDependencies": { "@win/tool": "1.0.0" } }),
        serde_json::json!({ "node_modules/@win/tool": skipped("@win/tool") }),
    );
    let nothing_installed = [".package-lock.json", "@win"];
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );
    assert_eq!(run("install"), (FastPathStatus::Noop, None));

    fs::remove_dir(project.path().join("node_modules/@win")).unwrap();
    fs::File::open(project.path().join("node_modules/.package-lock.json"))
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    for repeat in ["a missing folder", "a restored folder"] {
        assert_eq!(run("install"), (FastPathStatus::Noop, None), "{repeat}");
        assert_eq!(
            tree_paths(project.path(), "node_modules"),
            nothing_installed,
            "{repeat}"
        );
    }

    let kept = entry(
        "kept",
        serde_json::json!({ "optionalDependencies": { "nested": "1.0.0" } }),
    );
    write_project(
        serde_json::json!({
            "dependencies": { "kept": "1.0.0" },
            "optionalDependencies": { "@win/tool": "1.0.0" },
        }),
        serde_json::json!({
            "node_modules/@win/tool": skipped("@win/tool"),
            "node_modules/kept": kept,
            "node_modules/kept/node_modules/nested": skipped("nested"),
        }),
    );
    assert_eq!(run("install"), (FastPathStatus::Done, None));
    let kept_paths = [
        ".package-lock.json",
        "@win",
        "kept",
        "kept/node_modules",
        "kept/package.json",
    ];
    assert_eq!(tree_paths(project.path(), "node_modules"), kept_paths);
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(tree_paths(project.path(), "node_modules"), kept_paths);

    let mut dev_only = kept;
    dev_only["dev"] = true.into();
    let mut dev_nested = skipped("nested");
    dev_nested["dev"] = true.into();
    write_project(
        serde_json::json!({
            "devDependencies": { "kept": "1.0.0" },
            "optionalDependencies": { "@win/tool": "1.0.0" },
        }),
        serde_json::json!({
            "node_modules/@win/tool": skipped("@win/tool"),
            "node_modules/kept": dev_only,
            "node_modules/kept/node_modules/nested": dev_nested,
        }),
    );
    let omitted = run_with(&["install", "--omit=dev", "--no-audit"]);
    assert_eq!(
        (omitted.status, omitted.reason),
        (FastPathStatus::Done, None)
    );
    assert_eq!((omitted.changed, omitted.removed), (0, 0));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );

    let workspace = serde_json::json!({
        "name": "w",
        "version": "1.0.0",
        "optionalDependencies": { "nested": "1.0.0" },
    });
    fs::create_dir_all(project.path().join("packages/w")).unwrap();
    write_json_file(&project.path().join("packages/w/package.json"), &workspace);
    write_project(
        serde_json::json!({ "workspaces": ["packages/*"] }),
        serde_json::json!({
            "node_modules/w": { "resolved": "packages/w", "link": true },
            "packages/w": workspace,
            "packages/w/node_modules/nested": skipped("nested"),
        }),
    );
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        [".package-lock.json", "w"]
    );
    assert_eq!(
        tree_paths(project.path(), "packages/w"),
        ["node_modules", "package.json"]
    );
}
