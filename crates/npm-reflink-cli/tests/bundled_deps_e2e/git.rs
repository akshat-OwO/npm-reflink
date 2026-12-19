use super::*;

fn create_git_bundler_repo(dir: &Path) -> String {
    fs::create_dir_all(dir.join("node_modules/git-inner/bin")).unwrap();
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "git-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "git-inner": "1.0.0" },
            "bundleDependencies": ["git-inner"],
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("index.js"),
        "module.exports = require('git-inner');\n",
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "git-inner",
            "version": "1.0.0",
            "license": "MIT",
            "bin": { "git-inner-cli": "bin/cli.js" },
            "scripts": {
                "postinstall": script_append_line("git-inner-postinstall"),
            },
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/index.js"),
        "module.exports = 'from-git-bundle';\n",
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/bin/cli.js"),
        "#!/usr/bin/env node\nconsole.log('git-inner');\n",
    )
    .unwrap();

    git(dir, &["init", "-q"]);
    git(dir, &["add", "-f", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
    git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn git_bundler_fast_path_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let work = TempDir::new().unwrap();
    let work_root = fs::canonicalize(work.path()).unwrap();
    let scratch = work_root.join("scratch");
    let home = work_root.join("home");
    let store = work_root.join("store");
    let cache = work_root.join("cache");
    let v_cache = work_root.join("v-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let repo = work_root.join("repo-git-bundler");
    let sha = create_git_bundler_repo(&repo);
    let git_spec = format!("git+file://{}#{sha}", repo.display());

    let pkg_json = json!({
        "name": "git-bundle-app",
        "version": "1.0.0",
        "dependencies": {
            "git-bundler": git_spec,
        },
    });
    let npmrc = "allow-git=all\n";

    let seed = work_root.join("seed");
    fs::create_dir_all(&seed).unwrap();
    fs::write(
        seed.join("package.json"),
        serde_json::to_string_pretty(&pkg_json).unwrap(),
    )
    .unwrap();
    fs::write(seed.join(".npmrc"), npmrc).unwrap();
    let seed_out = isolated_npm_cmd(&seed, &scratch, &v_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed git bundler");
    let lock_raw = fs::read_to_string(seed.join("package-lock.json")).unwrap();
    assert!(
        lock_raw.contains("\"inBundle\": true"),
        "expected inBundle for git bundler child:\n{lock_raw}"
    );

    let make_copy = |name: &str| -> PathBuf {
        let dir = work_root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg_json).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("package-lock.json"), &lock_raw).unwrap();
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        dir
    };

    let v_proj = make_copy("vanilla");
    let v_log = work_root.join("v-git.log");
    let v_out = isolated_npm_cmd(&v_proj, &scratch, &v_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla git bundler ci");
    let cold = make_copy("cold");
    let cold_log = work_root.join("cold.log");
    let cold_out = hooked_npm_cmd(&cold, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &cold_log)
        .output()
        .unwrap();
    assert_ok(&cold_out, "cold git bundler ci");
    let cold_err = stderr_str(&cold_out);
    assert!(
        cold_err.contains("hook git prepared clone node_modules/git-bundler")
            && cold_err.contains("fast-path status=done")
            && !cold_err.contains("hook extract hook installed"),
        "expected the Fast-Path to prepare the Git bundler:\n{cold_err}"
    );
    assert_project_matches(&v_proj, &cold);
    assert_eq!(read_sorted_log(&cold_log), read_sorted_log(&v_log));

    let h_proj = make_copy("fast-path");
    let h_log = work_root.join("h-git.log");
    let h_out = hooked_npm_cmd(&h_proj, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "warm git bundler ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done")
            && !h_err.contains("hook git prepared clone")
            && !h_err.contains("hook extract hook installed"),
        "expected a Fast-Path hit for the recorded Git bundler:\n{h_err}"
    );
    assert_project_matches(&v_proj, &h_proj);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert!(
        h_proj
            .join("node_modules/git-bundler/node_modules/.bin/git-inner-cli")
            .symlink_metadata()
            .is_ok(),
        "Git bundler child bin must be linked"
    );
}
