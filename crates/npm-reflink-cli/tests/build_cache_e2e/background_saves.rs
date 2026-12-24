use std::{
    os::unix::process::CommandExt as _,
    process::Stdio,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::*;

const STALL: &str = "NPM_REFLINK_TEST_BUILD_STALL";

impl Env {
    fn quiet_cmd(&self, dir: &Path) -> Command {
        let mut cmd = self.hooked_cmd(dir);
        cmd.env_remove("NPM_REFLINK_DEBUG");
        cmd
    }

    fn quiet_npm_path_cmd(&self, dir: &Path) -> Command {
        let mut cmd = self.npm_path_cmd(dir);
        cmd.env_remove("NPM_REFLINK_DEBUG");
        cmd
    }

    fn wait_for_a_built_entry(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.built_entries() == 0 {
            assert!(Instant::now() < deadline, "no build was saved");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn staging_folders(&self) -> usize {
        ["v2/packages", "v2/writable-packages"]
            .iter()
            .filter_map(|dir| fs::read_dir(self.store.path().join(dir)).ok())
            .flatten()
            .filter_map(|shard| fs::read_dir(shard.unwrap().path()).ok())
            .flatten()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with(".tmp-")
            })
            .count()
    }
}

fn output_of_group(npm: &mut Command) -> Output {
    let npm = npm
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let group = format!("-{}", npm.id());
    let (ended, output) = mpsc::channel();
    thread::spawn(move || ended.send(npm.wait_with_output()));
    let in_time = output.recv_timeout(Duration::from_secs(120));
    let _ = Command::new("kill")
        .args(["-KILL", "--", &group])
        .stderr(Stdio::null())
        .status()
        .unwrap();
    in_time.map(Result::unwrap).unwrap_or_else(|_| {
        let killed = output.recv().unwrap().unwrap();
        panic!("npm still ran after 2 minutes: {}", stderr_str(&killed))
    })
}

fn assert_installed(out: &Output, what: &str) {
    assert_ok(out, what);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("added 1 package"), "{what}: {stdout}");
}

fn built(dir: &Path) -> String {
    fs::read_to_string(dir.join("node_modules/fixture-simple/out/built.txt")).unwrap()
}

#[test]
fn a_build_is_read_before_the_projects_own_scripts_change_it() {
    if skip("a_build_is_read_before_the_projects_own_scripts_change_it") {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let [editing, plain] = [(); 2].map(|()| TempDir::new().unwrap());
    let edit = "node -e \"require('node:fs').appendFileSync('node_modules/fixture-simple/out/built.txt', process.env.npm_lifecycle_event + '\\n')\"";
    env.write_project(
        editing.path(),
        &[&simple],
        &[&simple],
        json!({ "scripts": { "dependencies": edit, "postinstall": edit } }),
    );
    env.write_project(plain.path(), &[&simple], &[&simple], json!({}));

    let out = env
        .quiet_cmd(editing.path())
        .env(STALL, "reading-project:1000")
        .output()
        .unwrap();
    assert_installed(&out, "npm ci with root scripts");
    assert_eq!(built(editing.path()), "built\ndependencies\npostinstall\n");
    env.wait_for_a_built_entry();

    let out = env.hooked(plain.path());
    assert_installed(&out, "npm ci with a saved build");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(built(plain.path()), "built\n");
}

#[test]
fn npms_path_reads_a_build_before_a_dependencies_script_changes_it() {
    if skip("npms_path_reads_a_build_before_a_dependencies_script_changes_it") {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let [editing, plain] = [(); 2].map(|()| TempDir::new().unwrap());
    let edit = "node -e \"require('node:fs').appendFileSync('node_modules/fixture-simple/out/built.txt', 'root\\n')\"";
    env.write_project(
        editing.path(),
        &[&simple],
        &[&simple],
        json!({ "scripts": { "dependencies": edit } }),
    );
    env.write_project(plain.path(), &[&simple], &[&simple], json!({}));

    let out = env
        .quiet_npm_path_cmd(editing.path())
        .env(STALL, "reading-project:1000")
        .output()
        .unwrap();
    assert_installed(&out, "npm ci with a dependencies script");
    assert_eq!(built(editing.path()), "built\nroot\n");
    env.wait_for_a_built_entry();

    let out = env.npm_path(plain.path());
    assert_installed(&out, "npm ci with a saved build");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(built(plain.path()), "built\n");
}

#[test]
fn npms_path_waits_until_a_build_is_read() {
    if skip("npms_path_waits_until_a_build_is_read") {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&simple], &[&simple], json!({}));
    let local = TempDir::new().unwrap();
    fs::write(
        local.path().join("package.json"),
        r#"{ "name": "fixture-local", "version": "1.0.0" }"#,
    )
    .unwrap();

    let npm = hooked_npm_cmd(
        dir,
        env.scratch.path(),
        env.cache.path(),
        env.store.path(),
        &env.hook,
        false,
    );
    let out = env
        .fixture_env(npm)
        .env("NPM_REFLINK_FAST_PATH", "0")
        .env(STALL, "reading-project:1000")
        .args(["install", "--no-audit", "--no-fund"])
        .arg(local.path())
        .output()
        .unwrap();
    assert_ok(&out, "npm install of one more package");
    fs::remove_dir_all(dir.join("node_modules")).unwrap();
    env.wait_for_a_built_entry();
}

#[test]
fn a_build_is_read_before_npm_undoes_the_install() {
    if skip("a_build_is_read_before_npm_undoes_the_install") {
        return;
    }
    let slow = pkg(
        "fixture-slow",
        "1.0.0",
        json!({ "scripts": { "postinstall": "node build.js" } }),
        &[(
            "build.js",
            b"require('node:fs').writeFileSync(process.env.FIXTURE_LOG, 'started\\n');\n\
setTimeout(() => require('node:fs').writeFileSync('built.txt', 'built'), 1000);\n",
            0o644,
        )],
        json!({ "hasInstallScript": true }),
    );
    let env = Env::new(&[&slow]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&slow], &[&slow], json!({}));

    let npm = env
        .quiet_npm_path_cmd(dir)
        .env(STALL, "reading-project:500")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while env.log_lines().is_empty() {
        assert!(Instant::now() < deadline, "the script never started");
        thread::sleep(Duration::from_millis(20));
    }
    let killed = Command::new("kill")
        .args(["-TERM", &npm.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let out = npm.wait_with_output().unwrap();

    assert!(!out.status.success(), "{}", stderr_str(&out));
    assert!(!dir.join("node_modules/fixture-slow").exists());
    env.wait_for_a_built_entry();
}

#[test]
fn a_build_is_published_before_npm_ends() {
    if skip("a_build_is_published_before_npm_ends") {
        return;
    }
    for fast_path in [true, false] {
        let what = if fast_path { "Fast-Path" } else { "npm's path" };
        let simple = simple_pkg("fixture-simple", "postinstall");
        let env = Env::new(&[&simple]);
        let project = TempDir::new().unwrap();
        let dir = project.path();
        env.write_project(dir, &[&simple], &[&simple], json!({}));
        let command = || {
            if fast_path {
                env.quiet_cmd(dir)
            } else {
                env.quiet_npm_path_cmd(dir)
            }
        };

        let out = output_of_group(command().env(STALL, "project-read:1000"));
        assert_installed(&out, what);
        assert_eq!(env.built_entries(), 1, "{what}: npm ended before the save");
        assert_eq!(env.staging_folders(), 0, "{what}");

        assert_installed(&command().output().unwrap(), what);
        assert_eq!(env.log_lines(), ["fixture-simple"], "{what}: ran again");
        assert_eq!(built(dir), "built\n");
    }
}

#[test]
fn a_build_is_published_when_a_later_workspace_script_fails() {
    if skip("a_build_is_published_when_a_later_workspace_script_fails") {
        return;
    }
    for fast_path in [true, false] {
        let what = if fast_path { "Fast-Path" } else { "npm's path" };
        let simple = simple_pkg("fixture-simple", "postinstall");
        let env = Env::new(&[&simple]);
        let project = TempDir::new().unwrap();
        let dir = project.path();
        let workspace = json!({
            "name": "fixture-workspace",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -e \"process.exit(3)\"" },
        });
        env.write_project(
            dir,
            &[&simple],
            &[&simple],
            json!({
                "workspaces": ["workspace"],
                "lock": {
                    "node_modules/fixture-workspace": { "resolved": "workspace", "link": true },
                    "workspace": {
                        "name": "fixture-workspace",
                        "version": "1.0.0",
                        "hasInstallScript": true,
                    },
                },
            }),
        );
        fs::create_dir(dir.join("workspace")).unwrap();
        fs::write(dir.join("workspace/package.json"), workspace.to_string()).unwrap();

        let mut cmd = if fast_path {
            env.quiet_cmd(dir)
        } else {
            env.quiet_npm_path_cmd(dir)
        };
        let out = cmd.env(STALL, "project-read:1000").output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{what}: {}", stderr_str(&out));
        assert_eq!(env.built_entries(), 1, "{what}");
    }
}

#[test]
fn a_build_is_read_before_a_failed_optional_dependency_is_removed() {
    if skip("a_build_is_read_before_a_failed_optional_dependency_is_removed") {
        return;
    }
    let mut fail = failing_pkg();
    fail.lock["optional"] = json!(true);
    let plugin = pkg(
        "fixture-plugin",
        "1.0.0",
        json!({ "dependencies": { "fixture-fail": "^1.0.0" } }),
        &[("index.js", b"module.exports = 1;\n", 0o644)],
        json!({ "optional": true, "dependencies": { "fixture-fail": "^1.0.0" } }),
    );
    let host = pkg(
        "fixture-host",
        "1.0.0",
        json!({
            "optionalDependencies": { "fixture-plugin": "^1.0.0" },
            "scripts": { "postinstall": "node build.js" }
        }),
        &[(
            "build.js",
            b"require('node:fs').writeFileSync('built.txt', 'built');\n",
            0o644,
        )],
        json!({
            "hasInstallScript": true,
            "optionalDependencies": { "fixture-plugin": "^1.0.0" }
        }),
    );
    let env = Env::new(&[&fail, &plugin, &host]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&host], &[&host, &plugin, &fail], json!({}));

    let out = env
        .quiet_cmd(dir)
        .env(STALL, "reading-project:1000")
        .output()
        .unwrap();
    assert_installed(&out, "npm ci with a failing optional dependency");
    assert!(dir.join("node_modules/fixture-host/built.txt").exists());
    assert!(!dir.join("node_modules/fixture-plugin").exists());
    assert_eq!(env.built_entries(), 1, "the save lost a dependency's files");
}

#[test]
fn a_build_is_read_before_npm_removes_an_optional_package_below_it() {
    if skip("a_build_is_read_before_npm_removes_an_optional_package_below_it") {
        return;
    }
    let too_new = pkg(
        "fixture-too-new",
        "1.0.0",
        json!({ "engines": { "node": ">=99" } }),
        &[("index.js", b"module.exports = 1;\n", 0o644)],
        json!({ "optional": true, "engines": { "node": ">=99" } }),
    );
    let plugin = pkg(
        "fixture-plugin",
        "1.0.0",
        json!({ "dependencies": { "fixture-too-new": "^1.0.0" } }),
        &[("index.js", b"module.exports = 1;\n", 0o644)],
        json!({ "optional": true, "dependencies": { "fixture-too-new": "^1.0.0" } }),
    );
    let host = pkg(
        "fixture-host",
        "1.0.0",
        json!({
            "optionalDependencies": { "fixture-plugin": "^1.0.0" },
            "scripts": { "postinstall": "node build.js" }
        }),
        &[(
            "build.js",
            b"require('node:fs').writeFileSync('built.txt', 'built');\n",
            0o644,
        )],
        json!({
            "hasInstallScript": true,
            "optionalDependencies": { "fixture-plugin": "^1.0.0" }
        }),
    );
    let env = Env::new(&[&too_new, &plugin, &host]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let below_host = "node_modules/fixture-host/node_modules";
    let nested = json!({
        format!("{below_host}/fixture-plugin"): env.lock_entry(&plugin),
        format!("{below_host}/fixture-too-new"): env.lock_entry(&too_new),
    });
    env.write_project(dir, &[&host], &[&host], json!({ "lock": nested }));

    for (name, value, saved) in [
        (STALL, "reading-project", 0),
        ("NPM_REFLINK_TEST_FAULT", "ingest-staged", 0),
        ("NPM_REFLINK_TEST_FAULT", "ingest-staged=ENOSPC", 0),
        (STALL, "reading-project:1000", 1),
    ] {
        let out = output_of_group(
            env.quiet_npm_path_cmd(dir)
                .env(name, value)
                .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "3000"),
        );
        assert_installed(&out, value);
        assert!(dir.join("node_modules/fixture-host/built.txt").exists());
        assert!(!dir.join(below_host).join("fixture-plugin").exists());
        assert_eq!(env.built_entries(), saved, "{value}");
    }
}

#[test]
fn a_build_inside_an_optional_package_that_npm_removes_is_not_saved() {
    if skip("a_build_inside_an_optional_package_that_npm_removes_is_not_saved") {
        return;
    }
    let too_new = pkg(
        "fixture-too-new",
        "1.0.0",
        json!({ "engines": { "node": ">=99" } }),
        &[("index.js", b"module.exports = 1;\n", 0o644)],
        json!({ "optional": true, "engines": { "node": ">=99" } }),
    );
    let unneeded = pkg(
        "fixture-unneeded",
        "1.0.0",
        json!({ "scripts": { "postinstall": "node build.js" } }),
        &[(
            "build.js",
            b"require('node:fs').writeFileSync(`${process.env.INIT_CWD}/ran.txt`, 'ran');\n",
            0o644,
        )],
        json!({ "extraneous": true, "hasInstallScript": true }),
    );
    let env = Env::new(&[&too_new, &unneeded]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let nested = json!({
        "node_modules/fixture-too-new/node_modules/fixture-unneeded": env.lock_entry(&unneeded),
    });
    env.write_project(
        dir,
        &[],
        &[&too_new],
        json!({
            "lock": nested,
            "optionalDependencies": { "fixture-too-new": "^1.0.0" }
        }),
    );

    let out = env.npm_path_cmd(dir).output().unwrap();
    assert_ok(&out, "npm ci with an optional package that doesn't fit");
    let log = String::from_utf8_lossy(&out.stderr);
    let ran = dir.join("ran.txt").exists();
    assert_eq!(ran, log.contains("build miss (not-recorded)"), "{log}");
    assert!(!dir.join("node_modules/fixture-too-new").exists());
    assert!(!log.contains("worker build-ingest"), "{log}");
    assert_eq!(env.built_entries(), 0);
}

#[test]
fn a_save_that_hangs_or_dies_changes_nothing_for_npm() {
    if skip("a_save_that_hangs_or_dies_changes_nothing_for_npm") {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&simple], &[&simple], json!({}));
    let out = env.vanilla(dir);
    assert_installed(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let ignoring = env
        .hooked_cmd(dir)
        .arg("--ignore-scripts")
        .output()
        .unwrap();
    assert_ok(&ignoring, "npm ci --ignore-scripts");

    for (name, value) in [
        (STALL, "reading-project"),
        ("NPM_REFLINK_TEST_FAULT", "ingest-staged"),
        ("NPM_REFLINK_TEST_FAULT", "ingest-staged=ENOSPC"),
    ] {
        let out = output_of_group(
            env.quiet_cmd(dir)
                .env(name, value)
                .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "3000"),
        );
        assert_installed(&out, value);
        env.parity(&vanilla, dir);
        assert_eq!(env.built_entries(), 0, "{value}");
    }

    assert!(env.staging_folders() > 0);
    assert_installed(&env.hooked(dir), "npm ci");
    assert_eq!(env.built_entries(), 1);
}
