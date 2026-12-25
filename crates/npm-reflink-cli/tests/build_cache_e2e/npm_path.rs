use super::*;

#[test]
fn npm_path_follows_the_script_policy() {
    let test = "npm_path_follows_the_script_policy";
    if !assert_npm_available() {
        return;
    }
    let allowed = simple_pkg("fixture-allowed", "postinstall");
    let denied = simple_pkg("fixture-denied", "postinstall");
    let env = Env::new(&[&allowed, &denied]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&allowed, &denied], &[&allowed, &denied], json!({}));
    let manifest_path = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["allowScripts"] = json!({ "fixture-allowed": true, "fixture-denied": false });
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let ran = env.log_lines();
    assert!(ran.contains(&"fixture-allowed".to_owned()), "{ran:?}");

    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path npm ci");
    let err = stderr_str(&out);
    for name in ["fixture-allowed", "fixture-denied"] {
        assert_eq!(
            err.contains(&format!("build save saved node_modules/{name}\n")),
            ran.contains(&name.to_owned()),
            "{test}: only a package whose scripts npm runs is saved:\n{err}"
        );
    }
    let mut cold = env.log_lines()[ran.len()..].to_vec();
    let mut expected = ran.clone();
    cold.sort();
    expected.sort();
    assert_eq!(cold, expected);
    env.parity(&vanilla, dir);

    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path npm ci");
    let err = stderr_str(&out);
    assert!(
        err.contains("build hit node_modules/fixture-allowed\n"),
        "{err}"
    );
    assert_eq!(
        err.contains("build hit node_modules/fixture-denied\n"),
        ran.contains(&"fixture-denied".to_owned()),
        "{err}"
    );
    assert!(!err.contains("without its scripts"), "{err}");
    assert_eq!(
        env.log_lines().len(),
        2 * ran.len(),
        "every script npm runs hits"
    );
    env.parity(&vanilla, dir);
}

#[test]
fn npm_path_saves_nothing_for_a_failed_optional_dependency() {
    let test = "npm_path_saves_nothing_for_a_failed_optional_dependency";
    if !assert_npm_available() {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let fail = failing_pkg();
    let env = Env::new(&[&simple, &fail]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let mut optional = env.lock_entry(&fail);
    optional["optional"] = json!(true);
    env.write_project(
        dir,
        &[&simple],
        &[&simple],
        json!({ "lock": { "node_modules/fixture-fail": optional } }),
    );
    for (file, root) in [("package.json", None), ("package-lock.json", Some(""))] {
        let p = dir.join(file);
        let mut doc: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        let target = match root {
            Some(key) => &mut doc["packages"][key],
            None => &mut doc,
        };
        target["optionalDependencies"] = json!({ "fixture-fail": "^1.0.0" });
        fs::write(&p, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    }
    allow_scripts(dir, &["fixture-fail"]);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    assert!(!dir.join("node_modules/fixture-fail").exists());

    for run in ["cold", "warm"] {
        let out = env.npm_path(dir);
        assert_ok(&out, &format!("{run} npm-path npm ci"));
        let err = stderr_str(&out);
        for line in [
            "build save saved node_modules/fixture-fail",
            "build hit node_modules/fixture-fail",
        ] {
            assert!(!err.contains(line), "{test}: {run}:\n{err}");
        }
        env.parity(&vanilla, dir);
        assert_eq!(hidden_lockfile(dir), vanilla_lock);
    }
    assert_eq!(
        env.built_entries(),
        1,
        "only the dependency that built is saved"
    );
    assert_eq!(env.log_lines(), ["fixture-simple", "fixture-simple"]);
}

#[test]
fn npm_path_saves_before_workspace_and_root_scripts() {
    let test = "npm_path_saves_before_workspace_and_root_scripts";
    if !assert_npm_available() {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let log_root =
        "node -e \"require('node:fs').appendFileSync(process.env.FIXTURE_LOG, 'root\\n')\"";
    env.write_project(
        dir,
        &[&simple],
        &[&simple],
        json!({
            "scripts": { "postinstall": log_root },
            "workspaces": ["packages/ws"],
            "lock": {
                "packages/ws": { "name": "ws", "version": "1.0.0" },
                "node_modules/ws": { "resolved": "packages/ws", "link": true },
            },
        }),
    );
    let ws = dir.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -e \"const fs = require('node:fs'); fs.appendFileSync('../../node_modules/fixture-simple/out/built.txt', 'workspace\\n'); fs.appendFileSync(process.env.FIXTURE_LOG, 'workspace\\n')\"" }
        }))
        .unwrap(),
    )
    .unwrap();
    let built =
        || fs::read_to_string(dir.join("node_modules/fixture-simple/out/built.txt")).unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_log = env.log_lines();
    assert_eq!(vanilla_log, ["fixture-simple", "workspace", "root"]);
    assert_eq!(built(), "built\nworkspace\n");

    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path npm ci");
    assert!(
        stderr_str(&out).contains("build save saved node_modules/fixture-simple\n"),
        "{test}:\n{}",
        stderr_str(&out)
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.log_lines()[3..], vanilla_log);

    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path npm ci");
    assert!(
        stderr_str(&out).contains("build hit node_modules/fixture-simple\n"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.log_lines()[6..], ["workspace", "root"]);
    assert_eq!(
        built(),
        "built\nworkspace\n",
        "the save came before the workspace script"
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 1, "only the dependency is saved");

    if !active_npm_has_lifecycle_api() {
        return;
    }
    let out = env.hooked(dir);
    assert_ok(&out, "warm Fast-Path npm ci");
    assert_fast_path(&out, "warm Fast-Path npm ci");
    let err = stderr_str(&out);
    assert!(
        err.contains("build hit node_modules/fixture-simple"),
        "{err}"
    );
    assert!(!err.contains("hook npm load:"), "{err}");
    assert_eq!(env.log_lines()[8..], ["workspace", "root"]);
    assert_eq!(built(), "built\nworkspace\n");
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 1);
}

#[test]
fn npm_path_never_serves_over_a_kept_unbuilt_dependency() {
    let test = "npm_path_never_serves_over_a_kept_unbuilt_dependency";
    if !assert_npm_available() {
        return;
    }
    let dep = simple_pkg("fixture-dep", "install");
    let user = pkg(
        "fixture-user",
        "1.0.0",
        json!({
            "dependencies": { "fixture-dep": "^1.0.0" },
            "scripts": { "postinstall": "node build.js" },
        }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}const fs = require('node:fs');\n\
const path = require('node:path');\n\
const dep = path.dirname(require.resolve('fixture-dep/package.json'));\n\
fs.mkdirSync('out');\n\
fs.writeFileSync('out/seen.txt', fs.existsSync(path.join(dep, 'out/built.txt')) ? 'built\\n' : 'missing\\n');\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-dep": "^1.0.0" } }),
    );
    let env = Env::new(&[&dep, &user]);
    let seen = |dir: &Path| {
        fs::read_to_string(dir.join("node_modules/fixture-user/out/seen.txt")).unwrap()
    };
    let install = |dir: &Path, hooked: bool| {
        let cmd = if hooked {
            let mut cmd = hooked_npm_cmd(
                dir,
                env.scratch.path(),
                env.cache.path(),
                env.store.path(),
                &env.hook,
                true,
            );
            cmd.env("NPM_REFLINK_FAST_PATH", "0");
            cmd
        } else {
            isolated_npm_cmd(dir, env.scratch.path(), env.cache.path())
        };
        env.fixture_env(cmd)
            .args(["install", "--no-audit", "--no-fund"])
            .output()
            .unwrap()
    };

    let seed = TempDir::new().unwrap();
    env.write_project(seed.path(), &[&user], &[&user, &dep], json!({}));
    let out = env.npm_path(seed.path());
    assert_ok(&out, "seeding npm-path install");
    assert_eq!(
        stderr_str(&out).matches("build save saved ").count(),
        2,
        "{}",
        stderr_str(&out)
    );
    assert_eq!(seen(seed.path()), "built\n");

    let vanilla_dir = TempDir::new().unwrap();
    let hooked_dir = TempDir::new().unwrap();
    for (dir, hooked) in [(vanilla_dir.path(), false), (hooked_dir.path(), true)] {
        env.write_project(dir, &[&user], &[&user, &dep], json!({}));
        let out = if hooked {
            env.npm_path_cmd(dir)
                .arg("--ignore-scripts")
                .output()
                .unwrap()
        } else {
            env.vanilla_with(dir, &["--ignore-scripts"])
        };
        assert_ok(&out, "npm ci --ignore-scripts");
        fs::remove_dir_all(dir.join("node_modules/fixture-user")).unwrap();
        let out = install(dir, hooked);
        assert_ok(&out, "npm install");
        assert_eq!(
            seen(dir),
            "missing\n",
            "{test}: hooked={hooked}:\n{}",
            stderr_str(&out)
        );
        if hooked {
            let err = stderr_str(&out);
            assert!(
                !err.contains("build hit node_modules/fixture-user"),
                "{test}:\n{err}"
            );
            assert!(
                !err.contains("build save saved node_modules/fixture-user"),
                "{test}:\n{err}"
            );
        }
    }
    env.parity(
        &snapshot_tree(&vanilla_dir.path().join("node_modules")),
        hooked_dir.path(),
    );
}

#[test]
fn a_bin_whose_mode_a_script_changes_is_never_saved() {
    let test = "a_bin_whose_mode_a_script_changes_is_never_saved";
    if skip(test) {
        return;
    }
    let tool = pkg(
        "fixture-chmod-bin",
        "1.0.0",
        json!({
            "bin": { "chmod-bin": "bin/chmod-bin.js" },
            "scripts": { "postinstall": "node build.js" },
        }),
        &[
            (
                "bin/chmod-bin.js",
                b"#!/usr/bin/env node\nconsole.log('tool ran');\n",
                0o755,
            ),
            (
                "build.js",
                format!(
                    "{LOG_JS}require('node:fs').chmodSync('bin/chmod-bin.js', 0o666 & ~process.umask());\n"
                )
                .as_bytes(),
                0o644,
            ),
        ],
        json!({ "hasInstallScript": true, "bin": { "chmod-bin": "bin/chmod-bin.js" } }),
    );
    let user = pkg(
        "fixture-bin-user",
        "1.0.0",
        json!({
            "dependencies": { "fixture-chmod-bin": "^1.0.0" },
            "scripts": { "install": "node build.js" },
        }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}const out = require('node:child_process')\n\
  .execFileSync(require.resolve('fixture-chmod-bin/bin/chmod-bin.js'));\n\
require('node:fs').writeFileSync('ran.txt', out);\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-chmod-bin": "^1.0.0" } }),
    );
    let env = Env::new(&[&tool, &user]);
    let skipped = "build save skipped (a script changed bin target ";

    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&tool], &[&tool], json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path install");
    assert!(
        stderr_str(&out).contains(skipped),
        "{test}:\n{}",
        stderr_str(&out)
    );
    env.parity(&vanilla, dir);
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path install");
    assert_fast_path(&out, "Fast-Path install");
    assert!(
        stderr_str(&out).contains(skipped),
        "{test}:\n{}",
        stderr_str(&out)
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 0);

    let with_user =
        |dir: &Path| env.write_project(dir, &[&tool, &user], &[&tool, &user], json!({}));
    let vanilla_dir = TempDir::new().unwrap();
    with_user(vanilla_dir.path());
    let out = env.vanilla(vanilla_dir.path());
    assert_ok(&out, "vanilla npm ci with a dependent");
    let vanilla = snapshot_tree(&vanilla_dir.path().join("node_modules"));
    let hooked = TempDir::new().unwrap();
    with_user(hooked.path());
    let out = env.npm_path(hooked.path());
    assert_ok(&out, "npm-path install with a dependent");
    assert_eq!(
        fs::read_to_string(hooked.path().join("node_modules/fixture-bin-user/ran.txt")).unwrap(),
        "tool ran\n"
    );
    env.parity(&vanilla, hooked.path());
}
