use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    sync::Mutex,
};

use npm_reflink_testing::TempDir;

use crate::{
    fast_path::{
        ScriptIsolationScope, isolate_before_dependency_scripts,
        isolate_before_dependency_scripts_with_scope,
        materializer::{PackageMaterializer, SwapHandle},
    },
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};

struct TestIsolator {
    marked: Mutex<BTreeSet<PathBuf>>,
    hardlinks_enabled: bool,
}

impl TestIsolator {
    fn new(marked: BTreeSet<PathBuf>) -> Self {
        Self {
            marked: Mutex::new(marked),
            hardlinks_enabled: true,
        }
    }
}

impl PackageMaterializer for TestIsolator {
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

    fn copy_private(&self, src: &Path, dst: &Path, contents_umask: Umask) -> io::Result<()> {
        let meta = fs::symlink_metadata(src)?;
        fs::copy(src, dst)?;
        let mode = contents_umask.file_mode(meta.permissions().mode());
        fs::set_permissions(dst, fs::Permissions::from_mode(mode))
    }

    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        self.marked.lock().unwrap().contains(dir)
    }

    fn clear_hardlink_marker(&self, dir: &Path) {
        self.marked.lock().unwrap().remove(dir);
    }

    fn hardlinks_enabled(&self) -> bool {
        self.hardlinks_enabled
    }

    fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
        unreachable!()
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        let parent = target.parent().unwrap();
        let name = format!(".stage-{}", target.file_name().unwrap().to_string_lossy());
        let staging = parent.join(name);
        fs::create_dir(&staging)?;
        Ok(staging)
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

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        fs::remove_dir_all(staging)
    }

    fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
        unreachable!()
    }

    fn umask(&self) -> Umask {
        Umask::new(0o022)
    }
}

fn write_ro(path: &Path, body: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn cap_eff_parser_detects_cap_dac_override() {
    use crate::store::parse_cap_eff_dac_override;

    for (case, status, expected) in [
        (
            "ordinary user",
            "Name:\tnpm\nCapEff:\t0000000000000000\n",
            Some(false),
        ),
        ("root", "CapEff:\t000001ffffffffff\n", Some(true)),
        (
            "only dac override",
            "CapEff:\t0000000000000002\n",
            Some(true),
        ),
        ("only cap chown", "CapEff:\t0000000000000001\n", Some(false)),
        ("missing field", "Name:\tnpm\nUid:\t1000\n", None),
        ("invalid hex", "CapEff:\tnot-hex\n", None),
    ] {
        assert_eq!(parse_cap_eff_dac_override(status), expected, "{case}");
    }
}

#[test]
fn direct_dependency_isolation_covers_declared_deps_and_linked_store_entries() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("project");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    let store = Store::new(tmp.path().join("store"));

    let make_store_pkg = |seed: u8, file: &str, body: &str, mode: u32| -> (Integrity, PathBuf) {
        let integrity = Integrity::from_sha512_bytes([seed; 64]);
        let entry = store
            .ingest_with(&integrity, |dst| {
                fs::create_dir_all(dst.join(Path::new(file).parent().unwrap()))?;
                fs::write(dst.join("package.json"), r#"{"name":"p"}"#)?;
                fs::write(dst.join(file), body)?;
                fs::set_permissions(dst.join(file), fs::Permissions::from_mode(mode))?;
                Ok(())
            })
            .unwrap();
        (integrity, entry.path().to_path_buf())
    };

    let (opt_int, opt_store) = make_store_pkg(1, "bin/tool", "orig-opt", 0o555);
    let (scoped_int, scoped_store) = make_store_pkg(2, "lib/a.js", "orig-scoped", 0o444);
    let (linked_int, linked_store) = make_store_pkg(3, "bin/native", "orig-linked", 0o555);
    let (unrelated_int, unrelated_store) = make_store_pkg(4, "index.js", "orig-unrelated", 0o444);

    let writer = nm.join("writer");
    fs::create_dir_all(&writer).unwrap();
    fs::write(
        writer.join("package.json"),
        serde_json::json!({
            "name": "writer",
            "optionalDependencies": { "opt-bin": "1.0.0" },
            "dependencies": { "@scope/dep": "1.0.0", "linked-dep": "1.0.0", "ws-pkg": "1.0.0" },
        })
        .to_string(),
    )
    .unwrap();

    let opt_dir = nm.join("opt-bin");
    fs::create_dir_all(opt_dir.join("bin")).unwrap();
    fs::hard_link(opt_store.join("bin/tool"), opt_dir.join("bin/tool")).unwrap();

    let scoped_dir = nm.join("@scope/dep");
    fs::create_dir_all(scoped_dir.join("lib")).unwrap();
    fs::hard_link(scoped_store.join("lib/a.js"), scoped_dir.join("lib/a.js")).unwrap();

    let linked_real = nm.join(".store/linked-dep@1.0.0/node_modules/linked-dep");
    fs::create_dir_all(linked_real.join("bin")).unwrap();
    fs::hard_link(
        linked_store.join("bin/native"),
        linked_real.join("bin/native"),
    )
    .unwrap();
    symlink(&linked_real, nm.join("linked-dep")).unwrap();

    let ws_target = cwd.join("packages/ws-pkg");
    let ws_witness = tmp.path().join("ws-witness.js");
    write_ro(&ws_witness, "ws", 0o444);
    fs::create_dir_all(&ws_target).unwrap();
    fs::hard_link(&ws_witness, ws_target.join("index.js")).unwrap();
    symlink(&ws_target, nm.join("ws-pkg")).unwrap();

    let unrelated_dir = nm.join("unrelated");
    fs::create_dir_all(&unrelated_dir).unwrap();
    fs::hard_link(
        unrelated_store.join("index.js"),
        unrelated_dir.join("index.js"),
    )
    .unwrap();

    fs::write(
        nm.join(".package-lock.json"),
        serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "node_modules/opt-bin": { "integrity": opt_int.to_sri() },
                "node_modules/@scope/dep": { "integrity": scoped_int.to_sri() },
                "node_modules/unrelated": { "integrity": unrelated_int.to_sri() },
            }
        })
        .to_string(),
    )
    .unwrap();

    let known = BTreeMap::from([(linked_real.clone(), linked_int)]);
    let isolator = TestIsolator::new(BTreeSet::from([opt_dir.clone()]));
    let iso = isolate_before_dependency_scripts_with_scope(
        &cwd,
        &[writer],
        &known,
        &store,
        &isolator,
        Umask::new(0),
        ScriptIsolationScope::DirectDependencies,
    )
    .unwrap();

    assert_eq!(iso.scope, ScriptIsolationScope::DirectDependencies);
    assert_eq!(iso.isolated_dirs, 3);
    assert_eq!(iso.isolated_files, 3);
    assert!(store.owes_check());

    assert_eq!(
        fs::symlink_metadata(opt_dir.join("bin/tool"))
            .unwrap()
            .nlink(),
        1
    );
    assert_eq!(
        fs::symlink_metadata(scoped_dir.join("lib/a.js"))
            .unwrap()
            .nlink(),
        1
    );
    assert_eq!(
        fs::symlink_metadata(linked_real.join("bin/native"))
            .unwrap()
            .nlink(),
        1
    );
    assert_eq!(
        fs::symlink_metadata(unrelated_dir.join("index.js"))
            .unwrap()
            .nlink(),
        2,
        "unrelated sibling stays hardlinked in direct-dep scope"
    );
    assert_eq!(
        fs::symlink_metadata(ws_target.join("index.js"))
            .unwrap()
            .nlink(),
        2,
        "workspace symlink outside node_modules is untouched"
    );
}

#[test]
fn whole_tree_scope_isolates_unrelated_siblings_too() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("project");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    let store = Store::new(tmp.path().join("store"));

    let witness = tmp.path().join("store-tool");
    write_ro(&witness, "orig", 0o444);
    let sibling = nm.join("undeclared-sibling");
    fs::create_dir_all(&sibling).unwrap();
    fs::hard_link(&witness, sibling.join("tool")).unwrap();
    fs::write(nm.join(".package-lock.json"), "{}").unwrap();

    let isolator = TestIsolator::new(BTreeSet::new());
    let iso = isolate_before_dependency_scripts_with_scope(
        &cwd,
        &[nm.join("writer")],
        &BTreeMap::new(),
        &store,
        &isolator,
        Umask::new(0),
        ScriptIsolationScope::WholeTree,
    )
    .unwrap();

    assert_eq!(iso.scope, ScriptIsolationScope::WholeTree);
    assert_eq!(iso.isolated_files, 1);
    assert_eq!(
        fs::symlink_metadata(sibling.join("tool")).unwrap().nlink(),
        1
    );
    assert_eq!(
        fs::symlink_metadata(sibling.join("tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
}

#[test]
fn hardlinks_disabled_isolates_whole_tree_on_existing_hardlinked_install() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("project");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    let store = Store::new(tmp.path().join("store"));

    let witness = tmp.path().join("store-tool");
    write_ro(&witness, "orig", 0o444);
    let sibling = nm.join("undeclared-sibling");
    fs::create_dir_all(&sibling).unwrap();
    fs::hard_link(&witness, sibling.join("tool")).unwrap();
    fs::write(nm.join(".package-lock.json"), "{}").unwrap();

    let mut isolator = TestIsolator::new(BTreeSet::new());
    isolator.hardlinks_enabled = false;
    let iso = isolate_before_dependency_scripts(
        &cwd,
        &[nm.join("writer")],
        &BTreeMap::new(),
        &store,
        &isolator,
        Umask::new(0),
    )
    .unwrap();

    assert_eq!(iso.scope, ScriptIsolationScope::WholeTree);
    assert_eq!(iso.isolated_files, 1);
    assert_eq!(
        fs::symlink_metadata(sibling.join("tool")).unwrap().nlink(),
        1
    );
    assert_eq!(
        fs::symlink_metadata(sibling.join("tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
}
