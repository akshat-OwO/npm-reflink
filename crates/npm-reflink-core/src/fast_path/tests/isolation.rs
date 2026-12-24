use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    eligibility::{InstallCommand, Plan, PlannedNode, PlannedNodeKind, Platform},
    fast_path::{
        in_place::mount::mountinfo_has_mount_point,
        isolation::{isolate_hardlinked_packages, isolate_hardlinked_tree_in_cwd},
        materializer::{PackageMaterializer, SwapHandle},
    },
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};

#[test]
fn mountinfo_detects_same_device_bind_mounts_and_escaped_paths() {
    let mut mountinfo = b"\
22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
94 22 8:1 /srv/raw /mnt/\xff/unrelated rw,relatime - ext4 /dev/sda1 rw
95 22 8:1 /srv/nm /workspace/app/node_modules rw,relatime - ext4 /dev/sda1 rw
96 22 8:1 /srv/nm2 /workspace/my\\040app/node_modules rw,relatime - ext4 /dev/sda1 rw
97 22 8:1 /srv/other /workspace/app/node_modules_other rw,relatime - ext4 /dev/sda1 rw
"
    .to_vec();
    mountinfo.extend_from_slice(
        b"98 22 8:1 /srv/raw2 /workspace/\xfe/node_modules rw,relatime - ext4 /dev/sda1 rw\n",
    );
    assert!(mountinfo_has_mount_point(
        &mountinfo,
        Path::new("/workspace/app/node_modules")
    ));
    assert!(mountinfo_has_mount_point(
        &mountinfo,
        Path::new("/workspace/my app/node_modules")
    ));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        assert!(mountinfo_has_mount_point(
            &mountinfo,
            Path::new(std::ffi::OsStr::from_bytes(b"/workspace/\xfe/node_modules"))
        ));
    }
    assert!(!mountinfo_has_mount_point(
        &mountinfo,
        Path::new("/workspace/app")
    ));
    assert!(!mountinfo_has_mount_point(
        &mountinfo,
        Path::new("/workspace/other/node_modules")
    ));
}

#[cfg(unix)]
#[test]
fn isolate_hardlinked_packages_handles_gc_git_symlinks_and_intentional_readonly() {
    use std::{
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
        sync::Mutex,
    };

    struct CopyIsolator {
        marked: Mutex<BTreeSet<PathBuf>>,
    }

    impl PackageMaterializer for CopyIsolator {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            _dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> io::Result<()> {
            unreachable!()
        }
        fn isolate_hardlinked_file(&self, path: &Path, contents_umask: Umask) -> io::Result<()> {
            let meta = fs::symlink_metadata(path)?;
            let bytes = fs::read(path)?;
            let tmp = path.with_extension("iso-tmp");
            fs::write(&tmp, bytes)?;
            let mode = contents_umask.file_mode(meta.permissions().mode());
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
            fs::rename(&tmp, path)
        }
        fn has_hardlink_marker(&self, dir: &Path) -> bool {
            self.marked.lock().unwrap().contains(dir)
        }
        fn clear_hardlink_marker(&self, dir: &Path) {
            self.marked.lock().unwrap().remove(dir);
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
            Ok(Box::new(()))
        }
        fn stage_swap(
            &self,
            _staging: &Path,
            _target: &Path,
            _preserve_dot_entries: bool,
            _touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            unreachable!()
        }
        fn stage_remove(
            &self,
            _target: &Path,
            _preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            unreachable!()
        }
        fn commit_swap(&self, _handle: SwapHandle) -> io::Result<()> {
            unreachable!()
        }
        fn rollback_swap(&self, _handle: SwapHandle) -> io::Result<()> {
            unreachable!()
        }
        fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
            unreachable!()
        }
        fn umask(&self) -> Umask {
            Umask::new(0o022)
        }
    }

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path().join("project");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&nm).unwrap();

    let evicted = nm.join("evicted-pkg");
    fs::create_dir(&evicted).unwrap();
    fs::write(evicted.join("package.json"), r#"{"name":"evicted-pkg"}"#).unwrap();
    fs::write(evicted.join("index.js"), "orig\n").unwrap();
    fs::set_permissions(
        evicted.join("package.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    fs::set_permissions(evicted.join("index.js"), fs::Permissions::from_mode(0o444)).unwrap();

    let vanilla_ro = nm.join("vanilla-ro-pkg");
    fs::create_dir(&vanilla_ro).unwrap();
    fs::write(
        vanilla_ro.join("package.json"),
        r#"{"name":"vanilla-ro-pkg"}"#,
    )
    .unwrap();
    fs::write(vanilla_ro.join("index.js"), "keep-444\n").unwrap();
    fs::write(vanilla_ro.join("secret.key"), "keep-400\n").unwrap();
    fs::set_permissions(
        vanilla_ro.join("package.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    fs::set_permissions(
        vanilla_ro.join("index.js"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    fs::set_permissions(
        vanilla_ro.join("secret.key"),
        fs::Permissions::from_mode(0o400),
    )
    .unwrap();
    let vanilla_pkg_ino_before = fs::symlink_metadata(vanilla_ro.join("package.json"))
        .unwrap()
        .ino();
    let vanilla_idx_ino_before = fs::symlink_metadata(vanilla_ro.join("index.js"))
        .unwrap()
        .ino();

    let git_witness = tmp.path().join("git-store-index.js");
    fs::write(&git_witness, "git-orig\n").unwrap();
    fs::set_permissions(&git_witness, fs::Permissions::from_mode(0o444)).unwrap();
    let git_pkg = nm.join("git-pkg");
    fs::create_dir(&git_pkg).unwrap();
    fs::hard_link(&git_witness, git_pkg.join("index.js")).unwrap();

    let sibling = tmp.path().join("sibling-checkout");
    let sibling_witness = tmp.path().join("sibling-witness.js");
    fs::create_dir(&sibling).unwrap();
    fs::write(&sibling_witness, "sibling\n").unwrap();
    fs::set_permissions(&sibling_witness, fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(&sibling_witness, sibling.join("index.js")).unwrap();
    let sibling_ino_before = fs::symlink_metadata(sibling.join("index.js"))
        .unwrap()
        .ino();
    std::os::unix::fs::symlink(&sibling, nm.join("linked-pkg")).unwrap();

    let store_root = tmp.path().join("store");
    let store = Store::new(&store_root);
    let cp_integrity = Integrity::from_sha512_bytes([0xAB; 64]);
    let store_entry_dir = store.entry_path(&cp_integrity);
    fs::create_dir_all(&store_entry_dir).unwrap();
    let store_pkg_json = store_entry_dir.join("package.json");
    fs::write(&store_pkg_json, r#"{"name":"cp-lr-pkg"}"#).unwrap();
    let cp_lr_pkg = nm.join("cp-lr-pkg");
    fs::create_dir(&cp_lr_pkg).unwrap();
    fs::hard_link(&store_pkg_json, cp_lr_pkg.join("package.json")).unwrap();
    fs::set_permissions(
        cp_lr_pkg.join("package.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let store_pkg_ino = fs::symlink_metadata(&store_pkg_json).unwrap().ino();

    let vanilla_ro_alias = tmp.path().join("vanilla-ro-alias.json");
    fs::hard_link(vanilla_ro.join("package.json"), &vanilla_ro_alias).unwrap();

    let git_memo_integrity = Integrity::from_sha512_bytes([0xCD; 64]);
    crate::integrity_lookup::write_record(
        &store_root.join(crate::store::STORE_VERSION_DIR).join("git"),
        "memo-key",
        &git_memo_integrity.to_sri(),
    )
    .unwrap();
    let git_memo_entry = store.entry_path(&git_memo_integrity);
    fs::create_dir_all(git_memo_entry.join("lib")).unwrap();
    let git_memo_file = git_memo_entry.join("lib/index.js");
    fs::write(&git_memo_file, "git-memo\n").unwrap();
    fs::set_permissions(&git_memo_file, fs::Permissions::from_mode(0o444)).unwrap();
    let unmarked_git = nm.join("unmarked-git-pkg");
    fs::create_dir_all(unmarked_git.join("lib")).unwrap();
    fs::hard_link(&git_memo_file, unmarked_git.join("lib/index.js")).unwrap();
    let git_memo_ino = fs::symlink_metadata(&git_memo_file).unwrap().ino();

    let git_user_alias = tmp.path().join("git-user-alias.js");
    fs::write(&git_user_alias, "user\n").unwrap();
    fs::set_permissions(&git_user_alias, fs::Permissions::from_mode(0o444)).unwrap();
    let user_git = nm.join("user-git-pkg");
    fs::create_dir(&user_git).unwrap();
    fs::hard_link(&git_user_alias, user_git.join("index.js")).unwrap();
    let git_user_ino = fs::symlink_metadata(&git_user_alias).unwrap().ino();

    let make_pkg = |path: &str, integrity: &str| PlannedNode {
        path: path.to_owned(),
        name: path.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity: integrity.to_owned(),
            resolved: None,
            derived: None,
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: BTreeMap::new(),
    };
    let make_git = |path: &str| PlannedNode {
        path: path.to_owned(),
        name: path.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Git {
            resolved: "git+file:///repo#0123456789abcdef0123456789abcdef01234567".to_owned(),
            integrity: None,
            root_dependency: true,
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: BTreeMap::new(),
    };

    let plan = Plan {
        command: InstallCommand::Install,
        lockfile_version: 3,
        install_strategy: crate::eligibility::InstallStrategy::Hoisted,
        ignore_scripts: false,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        npm_umask: 0,
        legacy_peer_deps: false,
        color: true,
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        omit: BTreeSet::new(),
        platform: Platform::new("linux", "x64", None::<String>),
        nodes: vec![
            make_pkg("node_modules/evicted-pkg", "sha512-dummy"),
            make_pkg("node_modules/vanilla-ro-pkg", "sha512-dummy"),
            make_pkg("node_modules/linked-pkg", "sha512-dummy"),
            make_pkg("node_modules/cp-lr-pkg", &cp_integrity.to_sri()),
            make_git("node_modules/git-pkg"),
            make_git("node_modules/unmarked-git-pkg"),
            make_git("node_modules/user-git-pkg"),
        ],
        linked: None,
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        omitted: Default::default(),
        unlisted: Default::default(),
        skipped_parent_dirs: Default::default(),
        missing_from_bundles: Default::default(),
        skipped_bundlers: Default::default(),
        left_out_in_tree: Default::default(),
        inert: Default::default(),
        listed_skips: Default::default(),
        marks_bundled_skips: false,
        unpack_skips: Default::default(),
        deprecations: BTreeMap::new(),
        funding: crate::eligibility::FundingCount::default(),
        engine_warnings: Vec::new(),
        config_warnings: Vec::new(),
        lockfile_save: None,
        noop_lockfile_save: None,
        has_unnormalized_bins: false,
        node_constructor_normalizes_bin: false,
        raw_bin_diff_checks: Box::default(),
        orphaned_extraneous: Vec::new(),
        materialize_bin_edits: BTreeMap::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        saves_lockfile: false,
        recomputed: Default::default(),
        top_entries: BTreeMap::new(),
        workspace_entry_text: Default::default(),
    };

    let isolator = CopyIsolator {
        marked: Mutex::new(BTreeSet::from([evicted.clone(), git_pkg.clone()])),
    };
    isolate_hardlinked_packages(&cwd, &plan, Some(&store), &isolator, true).unwrap();

    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&evicted.join("package.json")), 0o644);
    assert_eq!(mode(&evicted.join("index.js")), 0o644);
    assert!(!isolator.has_hardlink_marker(&evicted));
    let vanilla_pkg_meta = fs::symlink_metadata(vanilla_ro.join("package.json")).unwrap();
    assert_eq!(vanilla_pkg_meta.ino(), vanilla_pkg_ino_before);
    assert_eq!(vanilla_pkg_meta.nlink(), 2);
    assert_eq!(
        fs::symlink_metadata(&vanilla_ro_alias).unwrap().ino(),
        vanilla_pkg_ino_before
    );
    assert_eq!(
        fs::symlink_metadata(vanilla_ro.join("index.js"))
            .unwrap()
            .ino(),
        vanilla_idx_ino_before
    );
    assert_eq!(mode(&vanilla_ro.join("package.json")), 0o444);
    assert_eq!(mode(&vanilla_ro.join("index.js")), 0o444);
    assert_eq!(mode(&vanilla_ro.join("secret.key")), 0o400);
    assert_eq!(
        fs::symlink_metadata(git_pkg.join("index.js"))
            .unwrap()
            .nlink(),
        1
    );
    assert_eq!(mode(&git_pkg.join("index.js")), 0o644);
    assert_eq!(fs::symlink_metadata(&git_witness).unwrap().nlink(), 1);
    assert_eq!(mode(&git_witness), 0o444);
    let sibling_meta = fs::symlink_metadata(sibling.join("index.js")).unwrap();
    assert_eq!(sibling_meta.ino(), sibling_ino_before);
    assert_eq!(sibling_meta.nlink(), 2);
    assert_eq!(sibling_meta.permissions().mode() & 0o777, 0o444);
    let cp_lr_meta = fs::symlink_metadata(cp_lr_pkg.join("package.json")).unwrap();
    assert_eq!(cp_lr_meta.nlink(), 1);
    assert_ne!(cp_lr_meta.ino(), store_pkg_ino);
    assert_eq!(fs::symlink_metadata(&store_pkg_json).unwrap().nlink(), 1);
    let unmarked_git_meta = fs::symlink_metadata(unmarked_git.join("lib/index.js")).unwrap();
    assert_eq!(unmarked_git_meta.nlink(), 1);
    assert_ne!(unmarked_git_meta.ino(), git_memo_ino);
    assert_eq!(mode(&unmarked_git.join("lib/index.js")), 0o644);
    assert_eq!(fs::read_to_string(&git_memo_file).unwrap(), "git-memo\n");
    assert_eq!(mode(&git_memo_file), 0o444);
    let user_git_meta = fs::symlink_metadata(user_git.join("index.js")).unwrap();
    assert_eq!(user_git_meta.ino(), git_user_ino);
    assert_eq!(user_git_meta.nlink(), 2);
    assert_eq!(user_git_meta.permissions().mode() & 0o777, 0o444);

    fs::remove_file(unmarked_git.join("lib/index.js")).unwrap();
    fs::hard_link(&git_memo_file, unmarked_git.join("lib/index.js")).unwrap();

    let mismatch_git = nm.join("mismatch-git-pkg");
    fs::create_dir_all(mismatch_git.join("lib")).unwrap();
    fs::hard_link(&git_memo_file, mismatch_git.join("lib/index.js")).unwrap();
    fs::write(
        cwd.join("package-lock.json"),
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "node_modules/stale-root-pkg": {
                    "resolved": "https://registry.npmjs.org/stale-root-pkg/-/stale-root-pkg-1.0.0.tgz",
                    "integrity": Integrity::from_sha512_bytes([0xEF; 64]).to_sri(),
                },
                "node_modules/mismatch-git-pkg": {
                    "resolved": "git+ssh://git@github.com/fixture/mismatch.git#0123456789abcdef0123456789abcdef01234567",
                    "integrity": Integrity::from_sha512_bytes([0xEE; 64]).to_sri(),
                },
            },
        })
        .to_string(),
    )
    .unwrap();

    let stale_root = nm.join("stale-root-pkg");
    fs::create_dir_all(stale_root.join("lib")).unwrap();
    fs::hard_link(&git_memo_file, stale_root.join("lib/index.js")).unwrap();

    let many_links = nm.join("many-links-pkg");
    fs::create_dir(&many_links).unwrap();
    let unrelated_dir = tmp.path().join("unrelated-aliases");
    fs::create_dir(&unrelated_dir).unwrap();
    for n in 0..41 {
        let name = format!("a{n}.js");
        let alias = unrelated_dir.join(&name);
        fs::write(&alias, format!("u{n}\n")).unwrap();
        fs::hard_link(&alias, many_links.join(&name)).unwrap();
    }
    let last_name = fs::read_dir(&many_links)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .last()
        .unwrap();
    let late_store_file = git_memo_entry.join(&last_name);
    fs::rename(unrelated_dir.join(&last_name), &late_store_file).unwrap();
    fs::write(&late_store_file, "late\n").unwrap();
    fs::set_permissions(&late_store_file, fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(
        fs::read_dir(&many_links)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .last()
            .as_ref(),
        Some(&last_name),
        "the Store alias must stay last in traversal order"
    );
    let late_store_ino = fs::symlink_metadata(&late_store_file).unwrap().ino();
    let first_unrelated = if last_name == "a0.js" {
        "a1.js"
    } else {
        "a0.js"
    };
    let unrelated_ino = fs::symlink_metadata(many_links.join(first_unrelated))
        .unwrap()
        .ino();
    isolate_hardlinked_tree_in_cwd(&cwd, &store, &isolator, Umask::new(0)).unwrap();
    let tree_meta = fs::symlink_metadata(unmarked_git.join("lib/index.js")).unwrap();
    assert_eq!(tree_meta.nlink(), 1);
    assert_ne!(tree_meta.ino(), git_memo_ino);
    let user_git_meta = fs::symlink_metadata(user_git.join("index.js")).unwrap();
    assert_eq!(user_git_meta.ino(), git_user_ino);
    assert_eq!(user_git_meta.nlink(), 2);
    let mismatch_meta = fs::symlink_metadata(mismatch_git.join("lib/index.js")).unwrap();
    assert_eq!(mismatch_meta.nlink(), 1);
    assert_ne!(mismatch_meta.ino(), git_memo_ino);
    let stale_meta = fs::symlink_metadata(stale_root.join("lib/index.js")).unwrap();
    assert_eq!(stale_meta.nlink(), 1);
    assert_ne!(stale_meta.ino(), git_memo_ino);
    let many_meta = fs::symlink_metadata(many_links.join(&last_name)).unwrap();
    assert_eq!(many_meta.nlink(), 1);
    assert_ne!(many_meta.ino(), late_store_ino);
    assert_eq!(fs::read_to_string(&late_store_file).unwrap(), "late\n");
    let a0_meta = fs::symlink_metadata(many_links.join(first_unrelated)).unwrap();
    assert_eq!(a0_meta.ino(), unrelated_ino);
    assert_eq!(a0_meta.nlink(), 2);
    assert_eq!(fs::read_to_string(&git_memo_file).unwrap(), "git-memo\n");
}
