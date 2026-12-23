use std::{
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
    let edit = "node -e \"require('node:fs').appendFileSync('node_modules/fixture-simple/out/built.txt', 'root\\n')\"";
    env.write_project(
        editing.path(),
        &[&simple],
        &[&simple],
        json!({ "scripts": { "postinstall": edit } }),
    );
    env.write_project(plain.path(), &[&simple], &[&simple], json!({}));

    let out = env
        .quiet_cmd(editing.path())
        .env(STALL, "reading-project:1000")
        .output()
        .unwrap();
    assert_installed(&out, "npm ci with a root script");
    assert_eq!(built(editing.path()), "built\nroot\n");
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
fn npm_exits_while_a_saved_build_is_published() {
    if skip("npm_exits_while_a_saved_build_is_published") {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&simple], &[&simple], json!({}));

    let out = env
        .quiet_cmd(dir)
        .env(STALL, "project-read:5000")
        .output()
        .unwrap();
    assert_installed(&out, "npm ci");
    assert_eq!(env.built_entries(), 0, "npm waited for the save");
    fs::remove_dir_all(dir.join("node_modules")).unwrap();
    env.wait_for_a_built_entry();

    let out = env.hooked(dir);
    assert_installed(&out, "npm ci with a saved build");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(built(dir), "built\n");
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
        let out = env
            .quiet_cmd(dir)
            .env(name, value)
            .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "3000")
            .output()
            .unwrap();
        assert_installed(&out, value);
        env.parity(&vanilla, dir);
        assert_eq!(env.built_entries(), 0, "{value}");
    }

    assert!(env.staging_folders() > 0);
    assert_installed(&env.hooked(dir), "npm ci");
    assert_eq!(env.built_entries(), 1);
}
