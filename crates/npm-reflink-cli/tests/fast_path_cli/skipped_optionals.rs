use std::{io::Write as _, process::Stdio};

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
    let run = |command: &str| {
        let opts = FastPathOptions {
            npm_major: Some(10),
            ..test_fast_path_opts(
                project.path(),
                scratch.path(),
                fake_install.path(),
                store_dir.path(),
                cache_dir.path(),
                &[command, "--no-audit"],
            )
        };
        let result = run_fast_path(&opts, &Materializer::new()).unwrap();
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

    let hidden_path = project.path().join("node_modules/.package-lock.json");
    let resolved = fs::read_to_string(project.path().join("package-lock.json")).unwrap();
    fs::remove_dir(project.path().join("node_modules/@win")).unwrap();
    fs::File::open(&hidden_path)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    let modified = || fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let before = modified();
    let after_resolve = |grant: &str| {
        let mut child = fast_path_cli_cmd(
            project.path(),
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            Some((Path::new("node"), &npm_dir)),
            &["--command", "install", "--resolved-lockfile-stdin"],
            false,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        let input = format!("{}\n{resolved}{grant}", resolved.len());
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
        )
    };
    let asked = "{\"notice\":\"publishing\"}\n";
    assert_eq!(after_resolve(""), (false, asked.to_owned()));
    assert_eq!(
        (tree_paths(project.path(), "node_modules"), modified()),
        (vec![".package-lock.json".to_owned()], before),
        "a refused no-op changes nothing"
    );
    let (ok, answer) = after_resolve("{\"publish\":true}\n");
    let answer = answer.strip_prefix(asked).unwrap();
    let answer: serde_json::Value = serde_json::from_str(answer).unwrap();
    assert_eq!((ok, &answer["status"]), (true, &"noop".into()));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );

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
