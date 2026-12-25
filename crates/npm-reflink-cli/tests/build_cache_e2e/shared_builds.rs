use super::*;

pub(super) fn assert_npm_path(out: &Output, what: &str) {
    let err = stderr_str(out);
    assert!(
        err.contains("extract hook installed") && !err.contains("fast-path status=done"),
        "{what} must take npm's path:\n{err}"
    );
}

pub(super) fn allow_scripts(dir: &Path, names: &[&str]) {
    let p = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    for name in names {
        manifest["allowScripts"][*name] = json!(true);
    }
    fs::write(&p, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

pub(super) fn hidden_lockfile(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("node_modules/.package-lock.json")).unwrap()).unwrap()
}

#[test]
fn fast_path_and_npm_path_share_builds() {
    let test = "fast_path_and_npm_path_share_builds";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let simple = simple_pkg("fixture-simple", "postinstall");
    let mut dev = simple_pkg("fixture-dev", "postinstall");
    dev.lock["dev"] = json!(true);
    let early = bin_pkg("fixture-early-bin", "early-bin", true);
    let late = bin_pkg("fixture-late-bin", "late-bin", false);
    let cached = [
        "fixture-download",
        "fixture-simple",
        "fixture-dev",
        "fixture-early-bin",
    ];
    let write = |env: &Env, dir: &Path, pkgs: &[&Pkg]| {
        let deps: Vec<&Pkg> = pkgs
            .iter()
            .copied()
            .filter(|p| p.name != dev.name)
            .collect();
        env.write_project(dir, &deps, pkgs, json!({}));
        for (file, root) in [("package.json", None), ("package-lock.json", Some(""))] {
            let p = dir.join(file);
            let mut doc: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
            let target = match root {
                Some(key) => &mut doc["packages"][key],
                None => &mut doc,
            };
            target["devDependencies"] = json!({ "fixture-dev": "^1.0.0" });
            write_json_file(&p, &doc);
        }
    };
    let assert_hits = |out: &Output| {
        let err = stderr_str(out);
        for hit in cached {
            assert!(
                err.contains(&format!("build hit node_modules/{hit}\n")),
                "{test}: {hit} must hit:\n{err}"
            );
        }
        assert!(!err.contains("without its scripts"), "{err}");
    };

    let all = [&download, &simple, &dev, &early, &late];
    let env = Env::new(&all);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    write(&env, dir, &all);
    let bin = |name: &str| fs::symlink_metadata(dir.join("node_modules/.bin").join(name)).is_ok();
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let vanilla_summary = npm_summary(&out);
    assert_eq!(env.log_lines().len(), 5);
    assert!(bin("early-bin") && !bin("late-bin"));
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path npm ci");
    assert_fast_path(&out, "Fast-Path npm ci");
    let err = stderr_str(&out);
    for saved in cached {
        assert!(
            err.contains(&format!("build save saved node_modules/{saved}\n")),
            "{test}: {saved} must be saved:\n{err}"
        );
    }
    assert!(
        !err.contains("build save saved node_modules/fixture-late-bin"),
        "a package whose bin target a script creates is never cached:\n{err}"
    );
    assert_eq!(env.built_entries(), 4, "{err}");
    assert_eq!(
        env.log_lines().len(),
        10,
        "the cold install runs every script"
    );
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path npm ci");
    assert_npm_path(&out, "npm-path npm ci");
    assert_hits(&out);
    assert_eq!(
        env.log_lines()[10..],
        ["fixture-late-bin"],
        "only the uncached package runs its scripts"
    );
    assert_eq!(
        env.downloads.load(Ordering::SeqCst),
        2,
        "a hit downloads nothing"
    );
    assert_eq!(env.built_entries(), 4, "npm's path saves no other key");
    assert!(bin("early-bin") && !bin("late-bin"));
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(npm_summary(&out), vanilla_summary);

    let all = [&download, &simple, &dev, &early];
    let env = Env::new(&all);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    write(&env, dir, &all);
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let vanilla_summary = npm_summary(&out);
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path npm ci");
    assert_npm_path(&out, "npm-path npm ci");
    assert_eq!(env.built_entries(), 4, "{}", stderr_str(&out));
    assert_eq!(env.log_lines().len(), 8);
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path npm ci");
    assert_fast_path(&out, "Fast-Path npm ci");
    assert_hits(&out);
    if !active_npm_has_script_policy() {
        assert!(
            stderr_str(&out).contains("hook npm load skipped: the build cache served every script"),
            "{}",
            stderr_str(&out)
        );
    }
    assert_eq!(env.log_lines().len(), 8, "a hit runs no install script");
    assert_eq!(env.downloads.load(Ordering::SeqCst), 2);
    assert_eq!(env.built_entries(), 4, "the Fast-Path saves no other key");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(npm_summary(&out), vanilla_summary);
}

#[test]
fn fast_path_runs_the_scripts_of_missed_builds_without_npm() {
    let test = "fast_path_runs_the_scripts_of_missed_builds_without_npm";
    if skip(test) {
        return;
    }
    let first = simple_pkg("fixture-first", "postinstall");
    let second = simple_pkg("fixture-second", "install");
    let both = [&first, &second];
    let env = Env::new(&both);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &both, &both, json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let vanilla_summary = npm_summary(&out);
    assert_eq!(env.log_lines().len(), 2);

    let single = TempDir::new().unwrap();
    env.write_project(single.path(), &[&first], &[&first], json!({}));
    let out = env.hooked(single.path());
    assert_ok(&out, "hooked npm ci of the first package");
    assert_fast_path(&out, "hooked npm ci of the first package");
    let err = stderr_str(&out);
    assert!(
        err.contains("hook npm load skipped: 1 of 1 scripts run natively"),
        "{err}"
    );
    assert!(
        err.contains("build save saved node_modules/fixture-first"),
        "{err}"
    );
    assert_eq!(env.log_lines()[2..], ["fixture-first"]);

    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with one hit and one miss");
    assert_fast_path(&out, "hooked npm ci with one hit and one miss");
    let err = stderr_str(&out);
    assert!(
        err.contains("build hit node_modules/fixture-first"),
        "{err}"
    );
    assert!(
        err.contains("build miss (not-recorded) node_modules/fixture-second"),
        "{err}"
    );
    assert!(
        err.contains("hook npm load skipped: 1 of 2 scripts run natively"),
        "{err}"
    );
    assert!(
        err.contains("build save saved node_modules/fixture-second"),
        "{err}"
    );
    assert!(!err.contains("npm loaded another config"), "{err}");
    assert_eq!(env.log_lines()[3..], ["fixture-second"]);
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(npm_summary(&out), vanilla_summary);
    assert_eq!(env.built_entries(), 2);

    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with every build a hit");
    assert_fast_path(&out, "hooked npm ci with every build a hit");
    let err = stderr_str(&out);
    assert!(
        err.contains("hook npm load skipped: the build cache served every script"),
        "{err}"
    );
    assert!(
        err.contains("build cache: hits=2 misses=0 saved=0 skipped=0"),
        "{err}"
    );
    assert_eq!(env.log_lines().len(), 4, "a hit runs no script");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(npm_summary(&out), vanilla_summary);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(dir.join("node_modules/fixture-second/out/built.txt")).unwrap(),
        "built\n"
    );

    let timing_files = || {
        fs::read_dir(env.cache.path().join("_logs"))
            .map(|dir| {
                dir.filter(|e| {
                    e.as_ref()
                        .is_ok_and(|e| e.file_name().to_string_lossy().ends_with("-timing.json"))
                })
                .count()
            })
            .unwrap_or(0)
    };
    let npmrc = fs::read_to_string(dir.join(".npmrc")).unwrap();
    fs::write(dir.join(".npmrc"), format!("{npmrc}timing=true\n")).unwrap();
    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with timing=true");
    assert!(
        stderr_str(&out).contains("hook npm load: 2 of 2 scripts still run (timing)"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.log_lines().len(), 6);
    let before = timing_files();
    let out = env.hooked(dir);
    fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    assert_ok(&out, "hooked npm ci with timing=true and every build a hit");
    assert_fast_path(&out, "hooked npm ci with timing=true and every build a hit");
    let err = stderr_str(&out);
    assert!(
        err.contains("hook npm load: 0 of 2 scripts still run (timing)"),
        "{err}"
    );
    assert!(
        err.contains("build cache: hits=2 misses=0 saved=0 skipped=0"),
        "{err}"
    );
    assert_eq!(timing_files(), before + 1, "{err}");
    assert_eq!(env.log_lines().len(), 6, "a hit runs no script");
    env.parity(&vanilla, dir);
    assert_eq!(npm_summary(&out), vanilla_summary);
    assert_eq!(out.status.code(), Some(0));

    let install = hooked_npm_cmd(
        dir,
        env.scratch.path(),
        env.cache.path(),
        env.store.path(),
        &env.hook,
        true,
    );
    let out = env
        .fixture_env(install)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm install after the hits");
    assert!(
        stderr_str(&out).contains("fast-path status=noop"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.log_lines().len(), 6);

    if active_npm_has_script_policy() {
        let p = dir.join("package.json");
        let mut manifest: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("allowScripts");
        fs::write(&p, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        let vanilla_out = env.vanilla(dir);
        assert_ok(&vanilla_out, "vanilla npm ci without allowScripts");
        let vanilla = snapshot_tree(&dir.join("node_modules"));
        let out = env.hooked(dir);
        assert_ok(&out, "hooked npm ci without allowScripts");
        assert_fast_path(&out, "hooked npm ci without allowScripts");
        let err = stderr_str(&out);
        assert!(err.contains("hook npm load skipped"), "{err}");
        let warnings = |out: &Output| -> Vec<String> {
            stderr_str(out)
                .lines()
                .filter(|line| line.starts_with("npm warn install-scripts"))
                .map(str::to_owned)
                .collect()
        };
        assert!(!warnings(&vanilla_out).is_empty());
        assert_eq!(warnings(&out), warnings(&vanilla_out));
        env.parity(&vanilla, dir);
    }
}

#[test]
fn a_build_made_from_a_damaged_store_entry_is_not_reused() {
    if skip("a_build_made_from_a_damaged_store_entry_is_not_reused") {
        return;
    }
    let scripted = pkg(
        "fixture-scripted",
        "1.0.0",
        json!({ "scripts": { "postinstall": "node build.js" } }),
        &[
            (
                "build.js",
                b"require('node:fs').writeFileSync('built.txt', 'built');\n",
                0o644,
            ),
            ("index.js", b"module.exports = 1;\n", 0o644),
        ],
        json!({ "hasInstallScript": true }),
    );
    let env = Env::new(&[&scripted]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&scripted], &[&scripted], json!({}));
    let index = || fs::read_to_string(dir.join("node_modules/fixture-scripted/index.js")).unwrap();

    let mut warm = env.hooked_cmd(dir);
    warm.env("NPM_REFLINK_BUILD_CACHE", "0");
    assert_ok(&warm.output().unwrap(), "npm ci that warms the store");
    assert_eq!(
        empty_stored_file(env.store.path(), "fixture-scripted", "index.js"),
        1
    );

    let mut damaged = env.hooked_cmd(dir);
    damaged
        .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
        .env(ENTRY_CHECK_IDLE_ENV, "1");
    let out = damaged.output().unwrap();
    assert_ok(&out, "npm ci that builds from the damaged entry");
    let log = stderr_str(&out);
    assert!(
        log.contains("build save saved node_modules/fixture-scripted"),
        "{log}"
    );
    assert_eq!(index(), "");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !env.store.path().join("v2/repairs").exists() {
        assert!(std::time::Instant::now() < deadline, "no repair: {log}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let check = fs::File::open(env.store.path().join("v2/check.lock")).unwrap();
    check.lock().unwrap();
    drop(check);

    let out = env.hooked(dir);
    assert_ok(&out, "npm ci after the repair");
    assert_eq!(index(), "module.exports = 1;\n", "{}", stderr_str(&out));
}
