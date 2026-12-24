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
                    runs_on_ci_and_install(npm, field, entry, scripts, &[*omit, flag], |_| {}),
                    expected,
                    "npm {npm}, {field}, {scripts} {flag:?}"
                );
            }
        }
    }
}

#[test]
fn dependencies_scripts_run_when_npm_misses_a_command_of_a_listed_package() {
    let left_out = |bin: serde_json::Value| {
        serde_json::json!({
            "version": "1.0.0",
            "resolved": "https://registry.npmjs.org/left-out/-/left-out-1.0.0.tgz",
            "integrity": "sha512-AAAA",
            "optional": true,
            "os": ["npm-reflink-nowhere"],
            "bin": bin,
        })
    };
    for (bin, runs) in [
        (serde_json::json!({"left-out": "cli.js"}), true),
        (serde_json::json!({}), false),
    ] {
        let entry = left_out(bin);
        let list_as_npm_does = |project: &Path| {
            let hidden = project.join("node_modules/.package-lock.json");
            let mut lockfile: serde_json::Value =
                serde_json::from_slice(&fs::read(&hidden).unwrap()).unwrap();
            let mut listed = entry.clone();
            listed["ideallyInert"] = true.into();
            lockfile["packages"] = serde_json::json!({ "node_modules/left-out": listed });
            write_json_file(&hidden, &lockfile);
        };
        let [_, on_install] = runs_on_ci_and_install(
            "11.6.1",
            "optionalDependencies",
            &entry,
            r#"{"dependencies":"true"}"#,
            &[],
            list_as_npm_does,
        );
        assert_eq!(on_install, runs, "{entry}");
    }
}

fn runs_on_ci_and_install(
    npm: &str,
    field: &str,
    entry: &serde_json::Value,
    scripts: &str,
    flags: &[Option<&str>],
    before_install: impl Fn(&Path),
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
        if command == "install" {
            before_install(project);
        }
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
