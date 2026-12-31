use super::*;

#[test]
fn publication_failure_after_workspace_swaps_rolls_back_all_trees() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailOnRootSwap {
        inner: Materializer,
        root_nm: PathBuf,
        workspace_swapped: AtomicBool,
    }

    impl Hooks for FailOnRootSwap {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            preserve_dot_entries: bool,
            touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            if target == self.root_nm {
                assert!(
                    self.workspace_swapped.load(Ordering::SeqCst),
                    "workspace swap must have completed before root swap failure is injected"
                );
                return Err(io::Error::other("injected failure after workspace swaps"));
            }
            let handle = self.inner.stage_swap(
                staging,
                target,
                preserve_dot_entries,
                touch_after_preserve,
            )?;
            self.workspace_swapped.store(true, Ordering::SeqCst);
            Ok(handle)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v1';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v2';\n", 0o644),
    ]);
    let (lp3_tgz, lp3_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"3.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v3';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);
    write_cacache_blob(cache_dir.path(), &lp3_int, &lp3_tgz);

    fs::create_dir_all(project.path().join("packages/pkg-a")).unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"atomic-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"left-pad":"^1.3.0"}}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{"name":"@demo/pkg-a","version":"1.0.0","dependencies":{"left-pad":"^2.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"^2.0.0"}}"#,
    )
    .unwrap();

    let write_lock = |pkg_a_has_nested: bool,
                      pkg_b_ver: &str,
                      pkg_b_int: &npm_reflink_core::store::Integrity| {
        let mut pkgs = serde_json::Map::new();
        pkgs.insert(
            "".to_owned(),
            serde_json::json!({
                "name": "atomic-root",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "left-pad": "^1.3.0" }
            }),
        );
        pkgs.insert(
            "node_modules/@demo/pkg-a".to_owned(),
            serde_json::json!({ "resolved": "packages/pkg-a", "link": true }),
        );
        pkgs.insert(
            "node_modules/@demo/pkg-b".to_owned(),
            serde_json::json!({ "resolved": "packages/pkg-b", "link": true }),
        );
        pkgs.insert(
            "node_modules/left-pad".to_owned(),
            serde_json::json!({
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": lp1_int.to_sri()
            }),
        );
        pkgs.insert(
            "packages/pkg-a".to_owned(),
            serde_json::json!({
                "name": "@demo/pkg-a",
                "version": "1.0.0",
                "dependencies": if pkg_a_has_nested {
                    serde_json::json!({ "left-pad": "^2.0.0" })
                } else {
                    serde_json::json!({})
                }
            }),
        );
        if pkg_a_has_nested {
            pkgs.insert(
                "packages/pkg-a/node_modules/left-pad".to_owned(),
                serde_json::json!({
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }),
            );
        }
        pkgs.insert(
            "packages/pkg-b".to_owned(),
            serde_json::json!({
                "name": "@demo/pkg-b",
                "version": "1.0.0",
                "dependencies": { "left-pad": format!("^{pkg_b_ver}") }
            }),
        );
        pkgs.insert(
            "packages/pkg-b/node_modules/left-pad".to_owned(),
            serde_json::json!({
                "version": pkg_b_ver,
                "resolved": format!("https://registry.npmjs.org/left-pad/-/left-pad-{pkg_b_ver}.tgz"),
                "integrity": pkg_b_int.to_sri()
            }),
        );
        let lock = serde_json::json!({
            "name": "atomic-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": pkgs
        });
        fs::write(
            project.path().join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let make_opts = || {
        test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--ignore-scripts"],
        )
    };

    write_lock(true, "2.0.0", &lp2_int);
    let real_mat = Materializer::new();
    let res1 = run_fast_path(&make_opts(), &real_mat).unwrap();
    assert_eq!(res1.status, FastPathStatus::Done);

    let before_root = snapshot_tree(&project.path().join("node_modules"));
    let before_ws_a = snapshot_tree(&project.path().join("packages/pkg-a/node_modules"));
    let before_ws_b = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));

    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{"name":"@demo/pkg-a","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"^3.0.0"}}"#,
    )
    .unwrap();
    write_lock(false, "3.0.0", &lp3_int);

    let failing_mat = Hooked(FailOnRootSwap {
        inner: Materializer::new(),
        root_nm: project.path().join("node_modules"),
        workspace_swapped: AtomicBool::new(false),
    });
    let err = run_fast_path(&make_opts(), &failing_mat)
        .expect_err("injected failure on root swap must return Err");
    assert!(
        err.to_string().contains("injected failure"),
        "unexpected error: {err}"
    );
    assert!(failing_mat.workspace_swapped.load(Ordering::SeqCst));

    assert_eq!(
        snapshot_tree(&project.path().join("node_modules")),
        before_root
    );
    assert_eq!(
        snapshot_tree(&project.path().join("packages/pkg-a/node_modules")),
        before_ws_a
    );
    assert_eq!(
        snapshot_tree(&project.path().join("packages/pkg-b/node_modules")),
        before_ws_b
    );

    for dir in [
        project.path().to_path_buf(),
        project.path().join("packages/pkg-a"),
        project.path().join("packages/pkg-b"),
    ] {
        let leftovers = staged_siblings(&dir);
        assert!(leftovers.is_empty(), "leftovers in {dir:?}: {leftovers:?}");
    }
}

#[test]
fn failed_parallel_links_leave_no_staged_tree() {
    use std::sync::Mutex;

    struct TakenLinks {
        inner: Materializer,
        staged: Mutex<Vec<PathBuf>>,
    }

    impl Hooks for TakenLinks {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            let staged = self.inner.create_staging(target)?;
            fs::create_dir(staged.join("@ws"))?;
            fs::write(staged.join("@ws/w10"), "")?;
            fs::write(staged.join("@ws/w50"), "")?;
            self.staged.lock().unwrap().push(staged.clone());
            Ok(staged)
        }

        fn directory_entry_workers(&self, _dir: &Path) -> usize {
            4
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let root = serde_json::json!({
        "name": "many-workspaces",
        "version": "1.0.0",
        "private": true,
        "workspaces": ["packages/*"]
    });
    fs::write(project.path().join("package.json"), root.to_string()).unwrap();
    let mut pkgs = serde_json::Map::new();
    pkgs.insert(
        String::new(),
        serde_json::json!({
            "name": "many-workspaces",
            "version": "1.0.0",
            "workspaces": ["packages/*"]
        }),
    );
    for i in 0..70 {
        let name = format!("@ws/w{i:02}");
        let rel = format!("packages/w{i:02}");
        let manifest = serde_json::json!({ "name": name, "version": "1.0.0" });
        let dir = project.path().join(&rel);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        let link = serde_json::json!({ "resolved": rel, "link": true });
        pkgs.insert(format!("node_modules/{name}"), link);
        pkgs.insert(rel, manifest);
    }
    let lock = serde_json::json!({
        "name": "many-workspaces",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": pkgs
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["ci", "--ignore-scripts"],
    );
    let m = Hooked(TakenLinks {
        inner: Materializer::new(),
        staged: Mutex::default(),
    });
    let err = run_fast_path(&opts, &m).expect_err("a taken link path must fail the run");
    let message = err.to_string();
    assert!(
        message.contains("`symlink`") && message.contains("@ws/w10`"),
        "unexpected error: {message}"
    );
    let staged = m.0.staged.into_inner().unwrap();
    assert_eq!(staged.len(), 1, "{staged:?}");
    assert!(!staged[0].exists(), "{staged:?}");
    let nm = project.path().join("node_modules");
    assert!(fs::symlink_metadata(&nm).is_err(), "{nm:?}");
    let leftovers = staged_siblings(project.path());
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn install_revalidates_tree_published_while_staging() {
    use std::sync::Mutex;

    type Hook = Box<dyn FnOnce() + Send>;

    struct BeforeLockMaterializer {
        inner: Materializer,
        before_lock: Mutex<Option<Hook>>,
    }

    impl Hooks for BeforeLockMaterializer {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            let hook = self.before_lock.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            self.inner.acquire_project_lock(root_target)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder-dep","version":"1.0.0","scripts":{"install":"node build.js"}}"#,
            0o644,
        ),
        (
            "index.js",
            b"module.exports = require('./generated.js');\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache_dir.path(), &builder_int, &builder_tgz);

    fs::write(
        project.path().join("package.json"),
        r#"{"name":"revalidate-under-lock","version":"1.0.0","private":true,"dependencies":{"builder-dep":"1.0.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "revalidate-under-lock",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "revalidate-under-lock",
                "version": "1.0.0",
                "dependencies": { "builder-dep": "1.0.0" }
            },
            "node_modules/builder-dep": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/builder-dep/-/builder-dep-1.0.0.tgz",
                "integrity": builder_int.to_sri(),
                "hasInstallScript": true
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let make_opts = || {
        test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["install", "--no-audit"],
        )
    };

    let generated = project.path().join("node_modules/builder-dep/generated.js");
    let other_opts = make_opts();
    let other_generated = generated.clone();
    let first = Hooked(BeforeLockMaterializer {
        inner: Materializer::new(),
        before_lock: Mutex::new(Some(Box::new(move || {
            let other = run_fast_path(&other_opts, &Materializer::new()).unwrap();
            assert_eq!(other.status, FastPathStatus::Done);
            fs::write(&other_generated, "module.exports = 'compiled-artifact';\n").unwrap();
        }))),
    });

    let result = run_fast_path(&make_opts(), &first).unwrap();
    assert!(
        first.before_lock.lock().unwrap().is_none(),
        "the overlapping install must have run before the first run took the lock"
    );
    assert_ne!(
        result.status,
        FastPathStatus::Done,
        "the first run must not replace a tree published after its pre-staging checks"
    );
    if result.status == FastPathStatus::Fallback {
        assert_eq!(
            result.reason.as_deref(),
            Some("existing-tree: node_modules isn't the tree this install was planned for")
        );
    } else {
        assert_eq!(result.status, FastPathStatus::Noop);
    }
    assert_eq!(
        fs::read_to_string(&generated).unwrap(),
        "module.exports = 'compiled-artifact';\n",
        "the first run must keep build output written by the overlapping install"
    );

    let leftovers = staged_siblings(project.path());
    assert!(
        leftovers.is_empty(),
        "leftover staging or lock files: {leftovers:?}"
    );
}

#[test]
fn a_staging_tree_another_process_took_is_never_published() {
    use std::sync::Mutex;

    struct TakenStaging {
        inner: Materializer,
        staging: Mutex<Option<PathBuf>>,
    }

    impl Hooks for TakenStaging {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            let staging = self.inner.create_staging(target)?;
            *self.staging.lock().unwrap() = Some(staging.clone());
            Ok(staging)
        }

        fn materialize_package(
            &self,
            entry: &StoreEntry,
            dst: &Path,
            mutable: bool,
            npm_umask: Umask,
        ) -> io::Result<()> {
            self.inner
                .materialize_package(entry, dst, mutable, npm_umask)?;
            if let Some(staging) = self.staging.lock().unwrap().take() {
                let taken = staging.with_file_name("taken");
                fs::rename(&staging, &taken)?;
                fs::remove_dir_all(&taken)?;
            }
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let [project, cache] = ["project", "cache"].map(|name| tmp.path().join(name));
    fs::create_dir_all(&project).unwrap();
    let mut packages = serde_json::Map::new();
    let root = serde_json::json!({
        "name": "taken", "version": "1.0.0", "dependencies": { "outer": "1.0.0" }
    });
    packages.insert(String::new(), root.clone());
    for (location, name, deps) in [
        (
            "node_modules/outer",
            "outer",
            serde_json::json!({ "inner": "1.0.0" }),
        ),
        (
            "node_modules/outer/node_modules/inner",
            "inner",
            serde_json::json!({}),
        ),
    ] {
        let manifest =
            serde_json::json!({ "name": name, "version": "1.0.0", "dependencies": deps });
        let (tgz, integrity) =
            build_tgz(&[("package.json", manifest.to_string().as_bytes(), 0o644)]);
        write_cacache_blob(&cache, &integrity, &tgz);
        packages.insert(
            location.to_owned(),
            serde_json::json!({
                "version": "1.0.0",
                "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
                "integrity": integrity.to_sri(),
                "dependencies": deps
            }),
        );
    }
    write_json_file(&project.join("package.json"), &root);
    write_json_file(
        &project.join("package-lock.json"),
        &serde_json::json!({
            "name": "taken", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": packages
        }),
    );
    let opts = test_fast_path_opts(
        &project,
        tmp.path(),
        &tmp.path().join("install"),
        &tmp.path().join("store"),
        &cache,
        &["ci", "--ignore-scripts"],
    );
    let materializer = Hooked(TakenStaging {
        inner: Materializer::new(),
        staging: Mutex::default(),
    });
    let err = run_fast_path(&opts, &materializer)
        .expect_err("the run must not publish the folder it recreated");
    assert!(err.to_string().contains("`publish`"), "{err}");
    assert!(fs::symlink_metadata(project.join("node_modules")).is_err());
    assert_eq!(staged_siblings(&project), Vec::<String>::new());
}
