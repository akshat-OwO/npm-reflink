use super::*;

pub(super) struct LinkedHarness {
    pub(super) tmp: npm_reflink_testing::TempDir,
    registry: LocalTarballRegistry,
    pub(super) hook: PathBuf,
    pub(super) store: PathBuf,
}

impl LinkedHarness {
    pub(super) fn new() -> Self {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let registry = start_linked_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let store = tmp.path().join("store");
        Self {
            tmp,
            registry,
            hook,
            store,
        }
    }

    pub(super) fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    pub(super) fn write_npmrc_at(&self, dir: &Path, extra: &str) {
        fs::create_dir_all(dir).unwrap();
        self.write_npmrc(dir, extra);
    }

    pub(super) fn write_npmrc(&self, dir: &Path, extra: &str) {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{extra}", self.registry.url("")),
        )
        .unwrap();
    }

    pub(super) fn vanilla_output(&self, dir: &Path, args: &[&str]) -> Output {
        let cache = dir.with_extension("vanilla-cache");
        isolated_npm_cmd(dir, self.tmp.path(), &cache)
            .args(args)
            .output()
            .unwrap()
    }

    pub(super) fn vanilla(&self, dir: &Path, args: &[&str]) -> Output {
        let out = self.vanilla_output(dir, args);
        assert_ok(&out, &format!("vanilla npm {args:?}"));
        out
    }

    pub(super) fn vanilla_unless_npm_fails(
        &self,
        dir: &Path,
        args: &[&str],
        old_npm_error: &str,
    ) -> Option<Output> {
        let hooked = dir.with_extension("hooked-copy");
        copy_dir_recursive(dir, &hooked);
        let out = self.vanilla_output(dir, args);
        if out.status.success() || active_npm_supports_modern_linked_layout() {
            fs::remove_dir_all(&hooked).unwrap();
            assert_ok(&out, &format!("vanilla npm {args:?}"));
            return Some(out);
        }
        let v_err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            npm_error_lines(&v_err).iter().any(|l| l == old_npm_error),
            "vanilla npm {args:?} failed without `{old_npm_error}`:\n{v_err}"
        );
        let hooked_out = self.hooked_output(&hooked, args);
        let h_err = String::from_utf8_lossy(&hooked_out.stderr);
        assert_eq!(
            hooked_out.status.code(),
            out.status.code(),
            "npm {args:?} exit code:\nvanilla: {v_err}\nhooked: {h_err}"
        );
        assert_eq!(
            npm_error_lines(&h_err),
            npm_error_lines(&v_err),
            "npm {args:?} errors"
        );
        assert!(
            !h_err.contains("fast-path status=done"),
            "npm {args:?}: the Fast-Path must leave this install to npm:\n{h_err}"
        );
        let node_modules = |root: &Path| {
            let path = root.join("node_modules");
            path.exists().then(|| snapshot_tree(&path))
        };
        assert_eq!(
            node_modules(&hooked),
            node_modules(dir),
            "npm {args:?}: node_modules"
        );
        assert_eq!(
            fs::read(hooked.join("package-lock.json")).ok(),
            fs::read(dir.join("package-lock.json")).ok(),
            "npm {args:?}: package-lock.json"
        );
        None
    }

    pub(super) fn hooked_output(&self, dir: &Path, args: &[&str]) -> Output {
        self.hooked_output_with_env(dir, args, &[])
    }

    fn hooked_output_with_env(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let cache = self.path("shared-hook-cache");
        hooked_npm_cmd(dir, self.tmp.path(), &cache, &self.store, &self.hook, true)
            .args(args)
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    pub(super) fn hooked(&self, dir: &Path, args: &[&str]) -> Output {
        self.hooked_with_env(dir, args, &[])
    }

    pub(super) fn hooked_with_env(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Output {
        let out = self.hooked_output_with_env(dir, args, env);
        assert_ok(&out, &format!("hooked npm {args:?}"));
        out
    }
}

pub(super) fn assert_dir_parity(vanilla: &Path, hooked: &Path, label: &str) {
    let v_nm = vanilla.join("node_modules");
    let h_nm = hooked.join("node_modules");
    assert_eq!(
        v_nm.exists(),
        h_nm.exists(),
        "{label}: node_modules existence"
    );
    if v_nm.exists() {
        assert_trees_match_npm(&snapshot_tree(&v_nm), &snapshot_tree(&h_nm), false);
    }
    let v_lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
    let h_lock = fs::read_to_string(hooked.join("package-lock.json")).unwrap();
    assert_eq!(v_lock, h_lock, "{label}: package-lock.json");
}

pub(super) fn assert_ws_nm_parity(vanilla: &Path, hooked: &Path, ws_rel: &str, label: &str) {
    let v_nm = vanilla.join(ws_rel).join("node_modules");
    let h_nm = hooked.join(ws_rel).join("node_modules");
    assert_eq!(
        v_nm.exists(),
        h_nm.exists(),
        "{label}: {ws_rel}/node_modules existence"
    );
    if v_nm.exists() {
        assert_trees_match_npm(&snapshot_tree(&v_nm), &snapshot_tree(&h_nm), false);
    }
}
