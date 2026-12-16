use super::*;

#[test]
fn linked_install_strategy_uses_the_build_cache() {
    let test = "linked_install_strategy_uses_the_build_cache";
    if !assert_npm_available() {
        return;
    }
    let modern_linked = common::active_npm_supports_modern_linked_layout();
    let inner = simple_pkg("fixture-inner", "postinstall");
    let outer = pkg(
        "fixture-outer",
        "1.0.0",
        json!({
            "dependencies": { "fixture-inner": "^1.0.0" },
            "scripts": { "install": "node build.js" },
        }),
        &[(
            "build.js",
            format!("{LOG_JS}require('node:fs').writeFileSync('outer.txt', 'outer\\n');\n")
                .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-inner": "^1.0.0" } }),
    );
    let early = bin_pkg("fixture-early-bin", "early-bin", true);
    let env = Env::new(&[&inner, &outer, &early]);
    let linked = |dir: &Path| {
        env.write_project(dir, &[&outer, &early], &[&outer, &inner, &early], json!({}));
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\ninstall-strategy=linked\n",
                env.server.url("")
            ),
        )
        .unwrap();
    };
    let project = TempDir::new().unwrap();
    let dir = project.path();
    linked(dir);
    let saved = |err: &str| err.matches("build save saved ").count();
    let hits = |err: &str| err.matches("build hit ").count();

    let out = env.vanilla(dir);
    if !out.status.success() && !modern_linked {
        let first = linked_rerun_left(dir, &out);
        if dir.join("node_modules").exists() {
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
        }
        let hooked = env.hooked(dir);
        assert!(
            stderr_str(&hooked).contains("install-strategy")
                && !stderr_str(&hooked).contains("fast-path status=done"),
            "{test}: must fall back on npm without modern linked layout:\n{}",
            stderr_str(&hooked)
        );
        assert_eq!(hooked.status.code(), out.status.code(), "{test}: exit code");
        assert_eq!(linked_rerun_left(dir, &hooked), first, "{test}");
        return;
    }
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    assert_eq!(env.log_lines().len(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    let err = stderr_str(&out);
    if modern_linked {
        assert!(
            err.contains("fast-path status=done"),
            "{test}: expected Fast-Path Install on modern linked npm:\n{err}"
        );
    } else {
        assert!(
            err.contains("install-strategy"),
            "{test}: must fall back on npm without modern linked layout:\n{err}"
        );
    }
    assert_eq!(saved(&err), 3, "{test}: every build is saved:\n{err}");
    assert_eq!(
        env.log_lines().len(),
        6,
        "the cold install runs every script"
    );
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(env.built_entries(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr_str(&out);
    if modern_linked {
        assert!(
            err.contains("fast-path status=done"),
            "{test}: expected Fast-Path Install on warm linked npm ci:\n{err}"
        );
    }
    assert_eq!(hits(&err), 3, "{test}: every build hits:\n{err}");
    assert!(!err.contains("without its scripts"), "{err}");
    assert_eq!(env.log_lines().len(), 6, "a hit runs no install script");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);

    let other = TempDir::new().unwrap();
    linked(other.path());
    let out = env.hooked(other.path());
    assert_ok(&out, "hooked npm ci in another worktree");
    assert_eq!(hits(&stderr_str(&out)), 3, "{}", stderr_str(&out));
    assert_eq!(env.log_lines().len(), 6);
    env.parity(&vanilla, other.path());

    if modern_linked {
        let extract_only = TempDir::new().unwrap();
        linked(extract_only.path());
        let out = env
            .hooked_cmd(extract_only.path())
            .env("NPM_REFLINK_FAST_PATH", "0")
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_ok(&out, "extract-hook linked npm ci sharing fast-path builds");
        let err = stderr_str(&out);
        assert_eq!(
            hits(&err),
            3,
            "{test}: Extract Hook must hit all 3 Built Store Entries saved by Fast-Path:\n{err}"
        );
        assert_eq!(env.log_lines().len(), 6, "shared build hits run no scripts");
        env.parity(&vanilla, extract_only.path());
        assert_eq!(hidden_lockfile(extract_only.path()), vanilla_lock);
    }
}
