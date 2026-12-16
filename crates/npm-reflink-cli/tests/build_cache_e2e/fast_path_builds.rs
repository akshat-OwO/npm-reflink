use super::*;

#[test]
fn native_addon_build_is_saved_and_served_with_npm_parity() {
    let test = "native_addon_build_is_saved_and_served_with_npm_parity";
    if skip(test) {
        return;
    }
    let header = header_pkg("1.0.0", 42);
    let native = native_pkg();
    let env = Env::new(&[&header, &native]);
    if !require_native(&env, test) {
        return;
    }
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&native], &[&header, &native], json!({}));

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");
    assert_eq!(env.log_lines(), ["fixture-native"]);
    fs::remove_dir_all(dir.join("node_modules")).unwrap();

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    if !native_build_saveable() {
        assert!(
            stderr_str(&out).contains("build save skipped")
                && stderr_str(&out).contains("gyp-mac-tool` has mode 0o755"),
            "{}",
            stderr_str(&out)
        );
        env.parity(&vanilla, dir);
        assert_eq!(env.built_entries(), 0);
        let out = env.hooked(dir);
        assert_ok(&out, "second hooked npm ci");
        assert!(
            stderr_str(&out).contains("build miss"),
            "{}",
            stderr_str(&out)
        );
        assert_eq!(env.log_lines().len(), 3);
        env.parity(&vanilla, dir);
        return;
    }
    assert!(
        stderr_str(&out).contains("build save saved node_modules/fixture-native"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(
        env.log_lines().len(),
        2,
        "the cold install runs the scripts"
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 1);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert_fast_path(&out, "warm hooked npm ci");
    assert!(
        stderr_str(&out).contains("build hit node_modules/fixture-native"),
        "{}",
        stderr_str(&out)
    );
    assert!(
        !stderr_str(&out).contains("gyp info"),
        "node-gyp must not run on a hit"
    );
    assert_eq!(env.log_lines().len(), 2, "a hit runs no install script");
    env.parity(&vanilla, dir);
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");

    let other = TempDir::new().unwrap();
    env.write_project(other.path(), &[&native], &[&header, &native], json!({}));
    let out = env.hooked(other.path());
    assert_ok(&out, "hooked npm ci in another worktree");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.log_lines().len(), 2);
    assert_eq!(node_eval(other.path(), "require('fixture-native')()"), "42");
}

#[test]
fn downloaded_binary_is_saved_served_and_keyed_on_node_version() {
    let test = "downloaded_binary_is_saved_served_and_keyed_on_node_version";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let env = Env::new(&[&download]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&download], &[&download], json!({}));

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(
        fs::read(dir.join("node_modules/fixture-download/bin/tool")).unwrap(),
        BINARY_BODY
    );

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    assert_eq!(env.downloads.load(Ordering::SeqCst), 2);
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(
        env.downloads.load(Ordering::SeqCst),
        2,
        "a hit downloads nothing"
    );
    assert_eq!(env.log_lines().len(), 2);
    env.parity(&vanilla, dir);

    let fake = env.scratch.path().join("fake-node-version.cjs");
    fs::write(
        &fake,
        "const v = { ...process.versions, node: '99.1.2' };\n\
Object.defineProperty(process, 'versions', { value: v, configurable: true, enumerable: true });\n\
Object.defineProperty(process, 'version', { value: 'v99.1.2', configurable: true, enumerable: true });\n",
    )
    .unwrap();
    let node_options = format!(
        "--require {} {}",
        fake.display(),
        node_options_for_hook(&env.hook)
    );
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NODE_OPTIONS", &node_options);
    let out = cmd.output().unwrap();
    assert_ok(&out, "hooked npm ci under another Node version");
    assert!(
        stderr_str(&out).contains("build miss"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.downloads.load(Ordering::SeqCst), 3);
    assert_eq!(env.log_lines().len(), 3);
    env.parity(&vanilla, dir);
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NODE_OPTIONS", &node_options);
    let out = cmd.output().unwrap();
    assert_ok(&out, "warm hooked npm ci under another Node version");
    assert!(
        stderr_str(&out).contains("build hit"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(env.downloads.load(Ordering::SeqCst), 3);
    assert_eq!(env.built_entries(), 2);
    let writable = assert_store_entries_published(env.store.path());
    let clone_supported = cfg!(target_os = "macos")
        && npm_reflink_fs::probe(env.store.path(), env.store.path())
            .is_ok_and(|c| c.clone_supported);
    if clone_supported {
        assert!(
            writable >= 3,
            "clonefile store should publish both regular and built Store Entries as writable (got {writable})"
        );
    } else {
        assert_eq!(writable, 0);
    }
}

#[test]
fn opt_out_runs_every_script_and_writes_nothing() {
    let test = "opt_out_runs_every_script_and_writes_nothing";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let env = Env::new(&[&download]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&download], &[&download], json!({}));

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));

    for run in 1..=2 {
        let mut cmd = env.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
        let out = cmd.output().unwrap();
        assert_ok(&out, "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert_fast_path(&out, "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert!(!stderr_str(&out).contains("build "), "{}", stderr_str(&out));
        assert_eq!(env.downloads.load(Ordering::SeqCst), 1 + run);
        env.parity(&vanilla, dir);
    }
    let mut cmd = env.npm_path_cmd(dir);
    cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
    let out = cmd.output().unwrap();
    assert_ok(&out, "npm-path npm ci with NPM_REFLINK_BUILD_CACHE=0");
    assert_npm_path(&out, "npm-path npm ci with NPM_REFLINK_BUILD_CACHE=0");
    assert!(!stderr_str(&out).contains("build "), "{}", stderr_str(&out));
    assert_eq!(env.downloads.load(Ordering::SeqCst), 4);
    env.parity(&vanilla, dir);
    assert_eq!(env.log_lines().len(), 4);

    let out = env.vanilla_with(dir, &["--ignore-scripts"]);
    assert_ok(&out, "vanilla npm ci --ignore-scripts");
    let vanilla_ignored = snapshot_tree(&dir.join("node_modules"));
    for npm_path in [false, true] {
        let mut cmd = if npm_path {
            env.npm_path_cmd(dir)
        } else {
            env.hooked_cmd(dir)
        };
        let out = cmd.arg("--ignore-scripts").output().unwrap();
        assert_ok(&out, "hooked npm ci --ignore-scripts");
        assert!(!stderr_str(&out).contains("build "), "{}", stderr_str(&out));
        env.parity(&vanilla_ignored, dir);
    }
    assert_eq!(env.downloads.load(Ordering::SeqCst), 4);
    assert_eq!(env.log_lines().len(), 4);
    assert_eq!(env.built_entries(), 0);
    assert!(
        !env.secret_exists(),
        "the opt-out must not create the key secret"
    );

    assert_ok(&env.hooked(dir), "hooked npm ci");
    assert_eq!(env.built_entries(), 1);
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
    let out = cmd.output().unwrap();
    assert_ok(
        &out,
        "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0 after a save",
    );
    assert_eq!(
        env.log_lines().len(),
        6,
        "the opt-out runs scripts even when a build is saved"
    );
}

#[test]
fn failing_script_saves_nothing() {
    let test = "failing_script_saves_nothing";
    if skip(test) {
        return;
    }
    let simple = simple_pkg("fixture-early", "install");
    let fail = failing_pkg();
    let env = Env::new(&[&simple, &fail]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&simple, &fail], &[&simple, &fail], json!({}));

    for attempt in 1..=2 {
        let out = env.hooked(dir);
        assert_eq!(out.status.code(), Some(3), "{}", stderr_str(&out));
        assert_fast_path(&out, "hooked npm ci with a failing script");
        assert_eq!(
            env.log_lines().len(),
            attempt,
            "every attempt runs the scripts"
        );
    }
    assert_eq!(env.built_entries(), 0);
    assert!(
        !env.secret_exists(),
        "a failed install must not create the key secret"
    );
}
