use super::*;

#[cfg(debug_assertions)]
fn nested_project(env: &Env, dir: &Path, inner: &Pkg, inner_next: &Pkg, outer: &Pkg) {
    let mut nested = env.lock_entry(inner_next);
    nested["hasInstallScript"] = json!(true);
    env.write_project(
        dir,
        &[outer, inner],
        &[inner, outer],
        json!({ "lock": { "node_modules/fixture-outer/node_modules/fixture-inner": nested } }),
    );
}

#[cfg(debug_assertions)]
fn position(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found in:\n{haystack}"))
}

#[cfg(debug_assertions)]
#[test]
fn nested_restore_orders_hits_and_recovers_from_interrupted_swaps() {
    let test = "nested_restore_orders_hits_and_recovers_from_interrupted_swaps";
    if skip(test) {
        return;
    }
    let inner = built_pkg("fixture-inner", "1.0.0", json!({}));
    let inner_next = built_pkg("fixture-inner", "2.0.0", json!({}));
    let outer = built_pkg(
        "fixture-outer",
        "1.0.0",
        json!({ "fixture-inner": "^2.0.0" }),
    );
    let env = Env::new(&[&inner, &inner_next, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    nested_project(&env, dir, &inner, &inner_next, &outer);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 3, "{}", stderr_str(&out));

    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", "nested-moved:700");
    let out = cmd.output().unwrap();
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr_str(&out);
    for location in [
        "node_modules/fixture-inner",
        "node_modules/fixture-outer",
        "node_modules/fixture-outer/node_modules/fixture-inner",
    ] {
        assert!(err.contains(&format!("build hit {location}\n")), "{err}");
    }
    let outer_hit = position(&err, "build hit node_modules/fixture-outer\n");
    assert!(
        position(
            &err,
            "build restore start node_modules/fixture-outer/node_modules/fixture-inner"
        ) > outer_hit,
        "a nested restore starts only after its ancestor's finished:\n{err}"
    );
    assert!(
        position(&err, "build restore start node_modules/fixture-inner\n") < outer_hit,
        "restores in disjoint trees run in parallel:\n{err}"
    );
    assert_eq!(env.log_lines().len(), 6, "a hit runs no install script");
    env.parity(&vanilla, dir);

    let interrupted = |step: &str| {
        let mut cmd = env.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", step)
            .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "3000");
        cmd.output().unwrap()
    };

    let out = interrupted("nested-moved");
    assert_ok(&out, "hooked npm ci killed before the swap");
    let err = stderr_str(&out);
    assert!(
        err.contains("build restore interrupted before the swap"),
        "{err}"
    );
    assert!(
        err.contains("build hit node_modules/fixture-inner\n"),
        "{err}"
    );
    assert!(
        err.contains("build miss (worker unavailable) node_modules/fixture-outer\n"),
        "{err}"
    );
    let mut rebuilt = env.log_lines()[6..].to_vec();
    rebuilt.sort();
    assert_eq!(
        rebuilt,
        ["fixture-inner", "fixture-outer"],
        "the outer and the nested package build again, in one phase and in either order"
    );
    env.parity(&vanilla, dir);

    let out = interrupted("swapped");
    assert_ok(&out, "hooked npm ci killed after the swap");
    let err = stderr_str(&out);
    assert!(
        err.contains("build restore interrupted after the swap"),
        "{err}"
    );
    assert!(
        err.contains("build hit node_modules/fixture-outer\n"),
        "{err}"
    );
    assert_eq!(
        env.log_lines()[8..],
        ["fixture-inner"],
        "only the nested package, whose restore never started, builds again"
    );
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert_eq!(env.log_lines().len(), 9, "{}", stderr_str(&out));
    env.parity(&vanilla, dir);
}

#[cfg(debug_assertions)]
#[test]
fn recovery_never_claims_another_installs_tree() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };

    let test = "recovery_never_claims_another_installs_tree";
    if skip(test) {
        return;
    }
    let inner = built_pkg("fixture-inner", "2.0.0", json!({}));
    let outer = built_pkg(
        "fixture-outer",
        "1.0.0",
        json!({ "fixture-inner": "^2.0.0" }),
    );
    let env = Env::new(&[&inner, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let nested = env.lock_entry(&inner);
    env.write_project(
        dir,
        &[&outer],
        &[&outer],
        json!({ "lock": { "node_modules/fixture-outer/node_modules/fixture-inner": nested } }),
    );
    let manifest_path = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["allowScripts"]["fixture-inner"] = json!(true);
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 2, "{}", stderr_str(&out));
    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    assert_eq!(env.built_entries(), 2, "{}", stderr_str(&out));
    assert_eq!(env.log_lines().len(), 4);

    let a_stderr = env.scratch.path().join("install-a.stderr");
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", "nested-moved")
        .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "120000")
        .stdout(Stdio::null())
        .stderr(fs::File::create(&a_stderr).unwrap());
    let mut install_a = KillOnDrop {
        child: Some(cmd.spawn().unwrap()),
        pid: None,
    };
    let staging_prefix = ".npm-reflink-stage.npm-reflink-tmp-";
    let deadline = Instant::now() + Duration::from_secs(60);
    let worker_pid = loop {
        let staged = fs::read_dir(dir.join("node_modules"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .find(|name| {
                name.starts_with(staging_prefix)
                    && dir
                        .join("node_modules")
                        .join(name)
                        .join("node_modules")
                        .is_dir()
            });
        if let Some(name) = staged {
            let tag = &name[staging_prefix.len()..];
            break tag.split_once('-').unwrap().0.parse::<u32>().unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "install A never reached the stall:\n{}",
            fs::read_to_string(&a_stderr).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut worker = KillOnDrop {
        child: None,
        pid: Some(worker_pid),
    };

    let mut cmd = env.hooked_cmd(dir);
    cmd.arg("--ignore-scripts");
    let out = cmd.output().unwrap();
    assert_ok(&out, "install B");
    assert_fast_path(&out, "install B");
    assert!(
        !dir.join("node_modules/fixture-outer/out").exists(),
        "install B leaves the package unbuilt"
    );

    worker.kill();
    let status = install_a.wait();
    let err = fs::read_to_string(&a_stderr).unwrap();
    assert!(status.success(), "install A failed ({status:?}):\n{err}");
    assert!(
        err.contains("build restore interrupted; another install replaced"),
        "{err}"
    );
    assert!(
        err.contains("build miss (worker unavailable) node_modules/fixture-outer\n"),
        "{err}"
    );
    assert!(
        !err.contains("build hit node_modules/fixture-outer\n"),
        "{err}"
    );
    let mut ran = env.log_lines()[4..].to_vec();
    ran.sort();
    assert_eq!(
        ran,
        ["fixture-inner", "fixture-outer"],
        "A runs the scripts B skipped"
    );
    env.parity(&vanilla, dir);
}

#[cfg(debug_assertions)]
struct KillOnDrop {
    child: Option<std::process::Child>,
    pid: Option<u32>,
}

#[cfg(debug_assertions)]
impl KillOnDrop {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = self.pid.take() {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        self.child.take().unwrap().wait().unwrap()
    }
}

#[cfg(debug_assertions)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Env {
    pub(super) fn npm_path_cmd(&self, dir: &Path) -> Command {
        let mut cmd = self.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_FAST_PATH", "0");
        cmd
    }

    pub(super) fn npm_path(&self, dir: &Path) -> Output {
        self.npm_path_cmd(dir).output().unwrap()
    }
}
