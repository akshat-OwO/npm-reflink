use super::*;

#[test]
fn the_first_run_answers_only_when_no_listed_package_counts() {
    for (case, tree, answers) in [
        ("listed", LeftOut::Listed, true),
        ("listed with its command", LeftOut::ListedWithLink, true),
        (
            "listed, its command is gone",
            LeftOut::ListedWithoutLink,
            false,
        ),
        ("installed", LeftOut::Installed, true),
    ] {
        let answer = first_answer(tree, None);
        assert_eq!(answer.is_some(), answers, "{case}: {answer:?}");
        if let Some(answer) = answer {
            let expected = serde_json::json!(["node_modules/left-out"]);
            assert_eq!(answer["unsupported"], expected, "{case}");
            assert_eq!(answer["result"]["status"], "noop", "{case}");
            let folders: Vec<_> = answer["folders"].as_object().unwrap().keys().collect();
            let expected = [
                "node_modules",
                "node_modules/.bin",
                "node_modules/bundler/node_modules",
            ];
            assert_eq!(folders, expected, "{case}");
        }
    }
}

#[test]
fn the_first_run_leaves_changed_marks_to_the_next_one() {
    for (location, mark) in [
        ("node_modules/bundler", "hasInstallScript"),
        ("node_modules/bundler/node_modules/inner", "dev"),
        ("node_modules/bundler/node_modules/inner", "extraneous"),
    ] {
        let answer = first_answer(LeftOut::Installed, Some((location, mark)));
        assert_eq!(answer, None, "{location} was {mark}");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LeftOut {
    Listed,
    ListedWithLink,
    ListedWithoutLink,
    Installed,
}

fn first_answer(tree: LeftOut, outdated_mark: Option<(&str, &str)>) -> Option<serde_json::Value> {
    let dirs: [TempDir; 5] = std::array::from_fn(|_| TempDir::new().unwrap());
    let [project, home, install, store, cache] = dirs.each_ref().map(TempDir::path);
    let npm_dir = install.join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    write_json_file(
        &npm_dir.join("package.json"),
        &serde_json::json!({ "name": "npm", "version": "11.6.1" }),
    );
    let mut left_out = serde_json::json!({
        "version": "1.0.0",
        "resolved": "https://registry.npmjs.org/left-out/-/left-out-1.0.0.tgz",
        "integrity": format!("sha512-{}==", "A".repeat(86)),
        "optional": true,
        "os": ["npm-reflink-nowhere"],
    });
    if matches!(tree, LeftOut::ListedWithLink | LeftOut::ListedWithoutLink) {
        left_out["bin"] = serde_json::json!({ "left-out": "cli.js" });
    }
    let root = serde_json::json!({
        "name": "resolves",
        "version": "1.0.0",
        "workspaces": ["ws"],
        "dependencies": { "bundler": "1.0.0" },
        "optionalDependencies": { "left-out": "1.0.0" },
    });
    let workspace = serde_json::json!({
        "name": "ws",
        "version": "1.0.0",
        "peerDependencies": { "left-out": "^1.0.0beta" },
    });
    let locked_workspace = serde_json::json!({
        "version": "1.0.0",
        "peerDependencies": { "left-out": "^1.0.0beta" },
    });
    let link = serde_json::json!({ "resolved": "ws", "link": true });
    let bundler = serde_json::json!({
        "version": "1.0.0",
        "resolved": "https://registry.npmjs.org/bundler/-/bundler-1.0.0.tgz",
        "integrity": format!("sha512-{}==", "A".repeat(86)),
        "bundleDependencies": ["inner"],
        "dependencies": { "inner": "1.0.0" },
    });
    let inner = serde_json::json!({ "version": "1.0.0", "inBundle": true });
    let mut lockfile = serde_json::json!({
        "name": "resolves",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": root,
            "node_modules/bundler": bundler,
            "node_modules/bundler/node_modules/inner": inner,
            "node_modules/left-out": left_out,
            "node_modules/ws": link,
            "ws": locked_workspace,
        },
    });
    fs::create_dir_all(project.join("ws")).unwrap();
    fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
    write_json_file(&project.join("package.json"), &root);
    write_json_file(&project.join("ws/package.json"), &workspace);
    write_json_file(&project.join("package-lock.json"), &lockfile);
    std::os::unix::fs::symlink("../ws", project.join("node_modules/ws")).unwrap();
    for (folder, name) in [
        ("node_modules/bundler", "bundler"),
        ("node_modules/bundler/node_modules/inner", "inner"),
    ] {
        let mut manifest = serde_json::json!({ "name": name, "version": "1.0.0" });
        if name == "bundler" {
            manifest["dependencies"] = bundler["dependencies"].clone();
            manifest["bundleDependencies"] = bundler["bundleDependencies"].clone();
        }
        fs::create_dir_all(project.join(folder)).unwrap();
        write_json_file(&project.join(folder).join("package.json"), &manifest);
    }
    if tree == LeftOut::Installed {
        let folder = project.join("node_modules/left-out");
        fs::create_dir_all(&folder).unwrap();
        let manifest = serde_json::json!({ "name": "left-out", "version": "1.0.0" });
        write_json_file(&folder.join("package.json"), &manifest);
    } else {
        left_out["ideallyInert"] = true.into();
    }
    if tree == LeftOut::ListedWithLink {
        fs::write(project.join("node_modules/.bin/left-out"), "").unwrap();
    }
    lockfile["packages"] = serde_json::json!({
        "node_modules/bundler": bundler,
        "node_modules/bundler/node_modules/inner": inner,
        "node_modules/left-out": left_out,
        "node_modules/ws": link,
        "ws": locked_workspace,
    });
    if let Some((location, mark)) = outdated_mark {
        lockfile["packages"][location][mark] = true.into();
    }
    write_json_file(&project.join("node_modules/.package-lock.json"), &lockfile);

    let opts = FastPathOptions {
        npm_major: Some(11),
        ..test_fast_path_opts(
            project,
            home,
            install,
            store,
            cache,
            &["install", "--no-audit"],
        )
    };
    let result = run_fast_path(&opts, &Materializer::new().with_hardlinks(true)).unwrap();
    assert_eq!(result.status, FastPathStatus::Fallback);
    assert!(result.post_resolve, "{:?}", result.reason);
    let result = serde_json::to_value(&result).unwrap();
    result.get("ifUnchanged").cloned()
}
