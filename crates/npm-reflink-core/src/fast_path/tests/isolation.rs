use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    fast_path::{
        in_place::mount::mountinfo_has_mount_point,
        isolation::isolate_hardlinked_package_in_cwd,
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
struct CopyIsolator {
    marked: std::sync::Mutex<BTreeSet<PathBuf>>,
}

#[cfg(unix)]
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
        use std::os::unix::fs::PermissionsExt as _;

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

#[cfg(unix)]
#[test]
fn a_package_gets_private_files_only_where_it_shares_them_with_the_store() {
    use std::{
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
        sync::Mutex,
    };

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

    let isolator = CopyIsolator {
        marked: Mutex::new(BTreeSet::from([evicted.clone(), git_pkg.clone()])),
    };
    let isolate = |names: &[&str]| {
        for name in names {
            isolate_hardlinked_package_in_cwd(
                &cwd,
                &nm.join(name),
                &store,
                &isolator,
                Umask::new(0),
            )
            .unwrap();
        }
    };
    let lock = |packages: serde_json::Value| {
        let lockfile = serde_json::json!({ "lockfileVersion": 3, "packages": packages });
        fs::write(cwd.join("package-lock.json"), lockfile.to_string()).unwrap();
    };
    lock(serde_json::json!({
        "node_modules/cp-lr-pkg": { "integrity": cp_integrity.to_sri() },
    }));
    isolate(&[
        "evicted-pkg",
        "vanilla-ro-pkg",
        "linked-pkg",
        "cp-lr-pkg",
        "git-pkg",
        "unmarked-git-pkg",
        "user-git-pkg",
    ]);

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
    lock(serde_json::json!({
        "node_modules/stale-root-pkg": {
            "resolved": "https://registry.npmjs.org/stale-root-pkg/-/stale-root-pkg-1.0.0.tgz",
            "integrity": Integrity::from_sha512_bytes([0xEF; 64]).to_sri(),
        },
        "node_modules/mismatch-git-pkg": {
            "resolved": "git+ssh://git@github.com/fixture/mismatch.git#0123456789abcdef0123456789abcdef01234567",
            "integrity": Integrity::from_sha512_bytes([0xEE; 64]).to_sri(),
        },
    }));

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
    isolate(&[
        "unmarked-git-pkg",
        "user-git-pkg",
        "mismatch-git-pkg",
        "stale-root-pkg",
        "many-links-pkg",
    ]);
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

#[cfg(unix)]
#[test]
fn isolation_descends_into_shipped_nested_node_modules_but_not_direct_dependencies() {
    use std::{
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
        sync::Mutex,
    };

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path().join("project");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&nm).unwrap();

    let store_root = tmp.path().join("store");
    let store = Store::new(&store_root);

    let nested_dep_store = tmp.path().join("nested-dep-store.js");
    fs::write(&nested_dep_store, "nested-dep\n").unwrap();
    fs::set_permissions(&nested_dep_store, fs::Permissions::from_mode(0o444)).unwrap();
    let nested_dep_ino = fs::symlink_metadata(&nested_dep_store).unwrap().ino();

    let marked_store = tmp.path().join("marked-vendor-store.js");
    fs::write(&marked_store, "marked-vendor\n").unwrap();
    fs::set_permissions(&marked_store, fs::Permissions::from_mode(0o444)).unwrap();
    let marked_store_ino = fs::symlink_metadata(&marked_store).unwrap().ino();

    let marked_pkg = nm.join("marked-pkg");
    fs::create_dir_all(marked_pkg.join("vendor/node_modules/inner/node_modules/deep")).unwrap();
    fs::create_dir_all(marked_pkg.join("node_modules/child-dep")).unwrap();
    fs::hard_link(
        &marked_store,
        marked_pkg.join("vendor/node_modules/inner/index.js"),
    )
    .unwrap();
    fs::hard_link(
        &marked_store,
        marked_pkg.join("vendor/node_modules/inner/node_modules/deep/index.js"),
    )
    .unwrap();
    fs::hard_link(
        &nested_dep_store,
        marked_pkg.join("node_modules/child-dep/index.js"),
    )
    .unwrap();

    let evicted_pkg = nm.join("evicted-pkg");
    fs::create_dir_all(evicted_pkg.join("vendor/node_modules/inner")).unwrap();
    fs::create_dir_all(evicted_pkg.join("node_modules/child-dep")).unwrap();
    let evicted_vendor = evicted_pkg.join("vendor/node_modules/inner/index.js");
    fs::write(&evicted_vendor, "evicted\n").unwrap();
    fs::set_permissions(&evicted_vendor, fs::Permissions::from_mode(0o444)).unwrap();
    let evicted_child = evicted_pkg.join("node_modules/child-dep/index.js");
    fs::write(&evicted_child, "child-evicted\n").unwrap();
    fs::set_permissions(&evicted_child, fs::Permissions::from_mode(0o444)).unwrap();

    let aliased_integrity = Integrity::from_sha512_bytes([0x42; 64]);
    let aliased_entry = store.entry_path(&aliased_integrity);
    fs::create_dir_all(aliased_entry.join("vendor/node_modules/inner")).unwrap();
    let aliased_store_file = aliased_entry.join("vendor/node_modules/inner/index.js");
    fs::write(&aliased_store_file, "aliased-vendor\n").unwrap();
    fs::set_permissions(&aliased_store_file, fs::Permissions::from_mode(0o444)).unwrap();
    let aliased_store_ino = fs::symlink_metadata(&aliased_store_file).unwrap().ino();

    let unmarked_pkg = nm.join("unmarked-pkg");
    fs::create_dir_all(unmarked_pkg.join("vendor/node_modules/inner")).unwrap();
    fs::create_dir_all(unmarked_pkg.join("node_modules/child-dep")).unwrap();
    fs::write(
        unmarked_pkg.join("package.json"),
        r#"{"name":"unmarked-pkg"}"#,
    )
    .unwrap();
    fs::hard_link(
        &aliased_store_file,
        unmarked_pkg.join("vendor/node_modules/inner/index.js"),
    )
    .unwrap();
    fs::hard_link(
        &nested_dep_store,
        unmarked_pkg.join("node_modules/child-dep/index.js"),
    )
    .unwrap();

    let git_integrity = Integrity::from_sha512_bytes([0x43; 64]);
    crate::integrity_lookup::write_record(
        &store_root.join(crate::store::STORE_VERSION_DIR).join("git"),
        "nested-nm-git-key",
        &git_integrity.to_sri(),
    )
    .unwrap();
    let git_entry = store.entry_path(&git_integrity);
    fs::create_dir_all(git_entry.join("vendor/node_modules/inner")).unwrap();
    let git_store_file = git_entry.join("vendor/node_modules/inner/index.js");
    fs::write(&git_store_file, "git-vendor\n").unwrap();
    fs::set_permissions(&git_store_file, fs::Permissions::from_mode(0o444)).unwrap();
    let git_store_ino = fs::symlink_metadata(&git_store_file).unwrap().ino();

    let unmarked_git = nm.join("unmarked-git-vendor");
    fs::create_dir_all(unmarked_git.join("vendor/node_modules/inner")).unwrap();
    fs::create_dir_all(unmarked_git.join("node_modules/child-dep")).unwrap();
    fs::write(
        unmarked_git.join("package.json"),
        r#"{"name":"unmarked-git-vendor"}"#,
    )
    .unwrap();
    fs::hard_link(
        &git_store_file,
        unmarked_git.join("vendor/node_modules/inner/index.js"),
    )
    .unwrap();
    fs::hard_link(
        &nested_dep_store,
        unmarked_git.join("node_modules/child-dep/index.js"),
    )
    .unwrap();

    fs::write(
        cwd.join("package-lock.json"),
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "node_modules/unmarked-pkg": { "integrity": aliased_integrity.to_sri() },
            }
        })
        .to_string(),
    )
    .unwrap();

    let isolator = CopyIsolator {
        marked: Mutex::new(BTreeSet::from([marked_pkg.clone(), evicted_pkg.clone()])),
    };
    for name in [
        "marked-pkg",
        "evicted-pkg",
        "unmarked-pkg",
        "unmarked-git-vendor",
    ] {
        assert!(
            isolate_hardlinked_package_in_cwd(
                &cwd,
                &nm.join(name),
                &store,
                &isolator,
                Umask::new(0)
            )
            .unwrap(),
            "{name} should be isolated"
        );
    }

    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    for rel in [
        "vendor/node_modules/inner/index.js",
        "vendor/node_modules/inner/node_modules/deep/index.js",
    ] {
        let meta = fs::symlink_metadata(marked_pkg.join(rel)).unwrap();
        assert_eq!(meta.nlink(), 1, "marked-pkg {rel} nlink");
        assert_ne!(meta.ino(), marked_store_ino, "marked-pkg {rel} inode");
        assert_eq!(mode(&marked_pkg.join(rel)), 0o644, "marked-pkg {rel} mode");
    }
    assert_eq!(mode(&evicted_vendor), 0o644, "evicted-pkg vendor mode");
    assert_eq!(mode(&evicted_child), 0o444, "evicted-pkg child mode");

    let unmarked_meta =
        fs::symlink_metadata(unmarked_pkg.join("vendor/node_modules/inner/index.js")).unwrap();
    assert_eq!(unmarked_meta.nlink(), 1);
    assert_ne!(unmarked_meta.ino(), aliased_store_ino);
    assert_eq!(
        mode(&unmarked_pkg.join("vendor/node_modules/inner/index.js")),
        0o644
    );

    let git_meta =
        fs::symlink_metadata(unmarked_git.join("vendor/node_modules/inner/index.js")).unwrap();
    assert_eq!(git_meta.nlink(), 1);
    assert_ne!(git_meta.ino(), git_store_ino);
    assert_eq!(
        mode(&unmarked_git.join("vendor/node_modules/inner/index.js")),
        0o644
    );

    for pkg in [&marked_pkg, &unmarked_pkg, &unmarked_git] {
        let child = pkg.join("node_modules/child-dep/index.js");
        let child_meta = fs::symlink_metadata(&child).unwrap();
        assert_eq!(
            child_meta.ino(),
            nested_dep_ino,
            "direct child dep untouched"
        );
        assert_eq!(mode(&child), 0o444, "direct child dep mode untouched");
    }
    assert_eq!(fs::symlink_metadata(&nested_dep_store).unwrap().nlink(), 4);
}
