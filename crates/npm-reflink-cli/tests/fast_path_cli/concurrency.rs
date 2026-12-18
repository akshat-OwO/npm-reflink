use super::*;

#[test]
fn overlapping_runs_with_different_plans_end_in_one_consistent_plan() {
    use std::{
        sync::{Arc, Barrier, mpsc},
        thread,
    };

    struct SynchronizedMaterializer {
        inner: Materializer,
        root_nm: PathBuf,
        on_staged: Option<mpsc::Sender<()>>,
        before_lock: Arc<Barrier>,
        pause_after_ws_swap: Duration,
    }

    impl Hooks for SynchronizedMaterializer {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            let staged = self.inner.create_staging(target)?;
            if target == self.root_nm
                && let Some(tx) = &self.on_staged
            {
                let _ = tx.send(());
            }
            Ok(staged)
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            self.before_lock.wait();
            self.inner.acquire_project_lock(root_target)
        }

        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            preserve_dot_entries: bool,
            touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            let handle = self.inner.stage_swap(
                staging,
                target,
                preserve_dot_entries,
                touch_after_preserve,
            )?;
            if target != self.root_nm && !self.pause_after_ws_swap.is_zero() {
                thread::sleep(self.pause_after_ws_swap);
            }
            Ok(handle)
        }

        fn stage_remove(
            &self,
            target: &Path,
            preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            let handle = self.inner.stage_remove(target, preserve_dot_entries)?;
            if target != self.root_nm && !self.pause_after_ws_swap.is_zero() {
                thread::sleep(self.pause_after_ws_swap);
            }
            Ok(handle)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'alpha';\n", 0o644),
    ]);
    let (beta_tgz, beta_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"beta","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'beta';\n", 0o644),
    ]);
    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '2.0.0';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &alpha_int, &alpha_tgz);
    write_cacache_blob(cache_dir.path(), &beta_int, &beta_tgz);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);

    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();

    let write_plan_a = || {
        fs::write(
            project.path().join("package.json"),
            r#"{"name":"race-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"alpha":"1.0.0"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("packages/pkg-b/package.json"),
            r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"1.3.0"}}"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "race-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "race-root",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "alpha": "1.0.0" }
                },
                "node_modules/@demo/pkg-b": { "resolved": "packages/pkg-b", "link": true },
                "node_modules/alpha": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/alpha/-/alpha-1.0.0.tgz",
                    "integrity": alpha_int.to_sri()
                },
                "packages/pkg-b": {
                    "name": "@demo/pkg-b",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "1.3.0" }
                },
                "packages/pkg-b/node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": lp1_int.to_sri()
                }
            }
        });
        fs::write(
            project.path().join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let write_plan_b = || {
        fs::write(
            project.path().join("package.json"),
            r#"{"name":"race-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"beta":"1.0.0"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("packages/pkg-b/package.json"),
            r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"2.0.0"}}"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "race-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "race-root",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "beta": "1.0.0" }
                },
                "node_modules/@demo/pkg-b": { "resolved": "packages/pkg-b", "link": true },
                "node_modules/beta": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/beta/-/beta-1.0.0.tgz",
                    "integrity": beta_int.to_sri()
                },
                "packages/pkg-b": {
                    "name": "@demo/pkg-b",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "2.0.0" }
                },
                "packages/pkg-b/node_modules/left-pad": {
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }
            }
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

    for _round in 0..4 {
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        write_plan_a();
        let opts_a = make_opts();
        let mat_a = Hooked(SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: Some(tx),
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        });
        let handle_a = thread::spawn(move || run_fast_path(&opts_a, &mat_a).unwrap());

        rx.recv().unwrap();

        write_plan_b();
        let opts_b = make_opts();
        let mat_b = Hooked(SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: None,
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        });
        let handle_b = thread::spawn(move || run_fast_path(&opts_b, &mat_b).unwrap());

        assert_eq!(handle_a.join().unwrap().status, FastPathStatus::Done);
        assert_eq!(handle_b.join().unwrap().status, FastPathStatus::Done);

        let has_alpha = project.path().join("node_modules/alpha").is_dir();
        let has_beta = project.path().join("node_modules/beta").is_dir();
        assert_ne!(
            has_alpha, has_beta,
            "root node_modules must contain exactly one of alpha or beta"
        );
        let ws_lp = fs::read_to_string(
            project
                .path()
                .join("packages/pkg-b/node_modules/left-pad/index.js"),
        )
        .unwrap();
        let hidden: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(project.path().join("node_modules/.package-lock.json")).unwrap(),
        )
        .unwrap();
        let hidden_pkgs = hidden["packages"].as_object().unwrap();

        if has_alpha {
            assert_eq!(
                ws_lp, "module.exports = '1.3.0';\n",
                "mixed Plan A root with Plan B workspace!"
            );
            assert!(hidden_pkgs.contains_key("node_modules/alpha"));
            assert!(!hidden_pkgs.contains_key("node_modules/beta"));
            assert_eq!(
                hidden_pkgs["packages/pkg-b/node_modules/left-pad"]["version"],
                "1.3.0"
            );
        } else {
            assert_eq!(
                ws_lp, "module.exports = '2.0.0';\n",
                "mixed Plan B root with Plan A workspace!"
            );
            assert!(hidden_pkgs.contains_key("node_modules/beta"));
            assert!(!hidden_pkgs.contains_key("node_modules/alpha"));
            assert_eq!(
                hidden_pkgs["packages/pkg-b/node_modules/left-pad"]["version"],
                "2.0.0"
            );
        }
    }
}

#[test]
fn gc_cannot_evict_entries_an_install_is_materializing() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use npm_reflink_core::maintenance::{GcOptions, MaintenanceError, collect_garbage};

    struct GcDuringMaterialize {
        inner: Materializer,
        store: Store,
        gc_attempts: AtomicUsize,
    }

    impl GcDuringMaterialize {
        fn gc(&self) -> Result<npm_reflink_core::maintenance::GcReport, MaintenanceError> {
            collect_garbage(
                &self.store,
                &GcOptions {
                    older_than: Duration::ZERO,
                    now: SystemTime::now() + Duration::from_secs(86_400),
                    dry_run: false,
                },
            )
        }
    }

    impl Hooks for GcDuringMaterialize {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn materialize_package(
            &self,
            entry: &StoreEntry,
            dst: &Path,
            mutable: bool,
            npm_umask: npm_reflink_core::umask::Umask,
        ) -> io::Result<()> {
            let err = self.gc().unwrap_err();
            assert!(matches!(err, MaintenanceError::Busy { .. }), "{err}");
            self.gc_attempts.fetch_add(1, Ordering::SeqCst);
            assert!(
                entry.path().join("index.js").is_file(),
                "gc evicted the source"
            );
            self.inner
                .materialize_package(entry, dst, mutable, npm_umask)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let store_root = store_dir.path().join("new-store");
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (tgz, integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &integrity, &tgz);
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"gc-race","version":"1.0.0","private":true,"dependencies":{"left-pad":"1.3.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "gc-race",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "gc-race",
                "version": "1.0.0",
                "dependencies": { "left-pad": "1.3.0" }
            },
            "node_modules/left-pad": {
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": integrity.to_sri()
            }
        }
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
        &store_root,
        cache_dir.path(),
        &["ci", "--no-audit"],
    );
    let materializer = Hooked(GcDuringMaterialize {
        inner: Materializer::new(),
        store: Store::new(&store_root),
        gc_attempts: AtomicUsize::new(0),
    });

    let result = run_fast_path(&opts, &materializer).unwrap();
    assert_eq!(result.status, FastPathStatus::Done, "{:?}", result.reason);
    assert_eq!(materializer.gc_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        fs::read_to_string(project.path().join("node_modules/left-pad/index.js")).unwrap(),
        "module.exports = 1;\n"
    );

    let extract = npm_reflink_core::extract::ExtractService::new(
        npm_reflink_core::cacache::CacacheBridge::new(
            Store::new(&store_root),
            cache_dir.path().join("_cacache"),
        ),
        Hooked(GcDuringMaterialize {
            inner: Materializer::new(),
            store: Store::new(&store_root),
            gc_attempts: AtomicUsize::new(0),
        }),
    );
    let dest = scratch.path().join("extract/node_modules/left-pad");
    let outcome = extract
        .extract(
            &integrity,
            &dest,
            npm_reflink_core::extract::PrivateFiles::WhenEntryNeedsThem,
            None,
            "t1",
            Default::default(),
        )
        .unwrap();
    assert!(
        matches!(
            outcome,
            npm_reflink_core::extract::ExtractOutcome::Hit { .. }
        ),
        "{outcome:?}"
    );
    assert!(dest.join("index.js").is_file());

    let mut attempts = 0;
    let report = loop {
        match materializer.gc() {
            Err(MaintenanceError::Busy { .. }) if attempts < 100 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other.unwrap(),
        }
    };
    assert_eq!(report.removed.len(), 1);
    assert!(materializer.store.lookup(&integrity).is_none());
}
