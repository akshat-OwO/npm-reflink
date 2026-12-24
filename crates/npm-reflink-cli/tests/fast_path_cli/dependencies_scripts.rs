use super::*;

#[test]
fn dependencies_scripts_run_when_this_npm_counts_a_change() {
    let nowhere = serde_json::json!({
        "version": "1.0.0",
        "resolved": "https://registry.npmjs.org/left-out/-/left-out-1.0.0.tgz",
        "integrity": "sha512-AAAA",
        "optional": true,
        "os": ["npm-reflink-nowhere"],
    });
    let mut dev = nowhere.clone();
    dev.as_object_mut().unwrap().remove("optional");
    dev.as_object_mut().unwrap().remove("os");
    dev["dev"] = true.into();
    let skipped = ("optionalDependencies", nowhere, None);
    let omitted = ("devDependencies", dev, Some("--omit=dev"));

    for (npm, skipped_counts, omitted_counts) in [
        ("10.9.11", [true, true], [true, true]),
        ("11.6.1", [true, false], [false, false]),
        ("11.21.3", [false, false], [false, false]),
        ("12.2.3", [false, false], [false, false]),
    ] {
        for ((field, entry, omit), counts) in
            [(&skipped, skipped_counts), (&omitted, omitted_counts)]
        {
            for (scripts, flag, runs) in [
                (r#"{"postdependencies":"true"}"#, None, true),
                (r#"{"dependencies":""}"#, None, false),
                (
                    r#"{"dependencies":"true"}"#,
                    Some("--ignore-scripts"),
                    false,
                ),
            ] {
                let expected = counts.map(|count| count && runs);
                assert_eq!(
                    runs_on_ci_and_install(npm, field, entry, scripts, &[*omit, flag]),
                    expected,
                    "npm {npm}, {field}, {scripts} {flag:?}"
                );
            }
        }
    }
}

fn runs_on_ci_and_install(
    npm: &str,
    field: &str,
    entry: &serde_json::Value,
    scripts: &str,
    flags: &[Option<&str>],
) -> [bool; 2] {
    let dirs: [TempDir; 5] = std::array::from_fn(|_| TempDir::new().unwrap());
    let [project, home, install, store, cache] = dirs.each_ref().map(TempDir::path);
    let npm_dir = install.join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    write_json_file(
        &npm_dir.join("package.json"),
        &serde_json::json!({ "name": "npm", "version": npm }),
    );
    let mut root = serde_json::json!({ "name": "left-out-only", "version": "1.0.0" });
    root[field] = serde_json::json!({ "left-out": "1.0.0" });
    write_json_file(
        &project.join("package-lock.json"),
        &serde_json::json!({
            "name": "left-out-only",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": { "": root, "node_modules/left-out": entry },
        }),
    );
    root["scripts"] = serde_json::from_str(scripts).unwrap();
    write_json_file(&project.join("package.json"), &root);

    ["ci", "install"].map(|command| {
        let argv: Vec<&str> = [command, "--no-audit"]
            .into_iter()
            .chain(flags.iter().flatten().copied())
            .collect();
        let opts = FastPathOptions {
            npm_major: npm.split('.').next().unwrap().parse().ok(),
            ..test_fast_path_opts(project, home, install, store, cache, &argv)
        };
        let result = run_fast_path(&opts, &Materializer::new()).unwrap();
        assert!(
            matches!(result.status, FastPathStatus::Done | FastPathStatus::Noop),
            "npm {npm} {command}: {:?}",
            result.reason
        );
        result.runs_dependencies_scripts
    })
}
