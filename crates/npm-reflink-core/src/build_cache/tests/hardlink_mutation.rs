use std::os::unix::fs::PermissionsExt as _;

use npm_reflink_testing::TempDir;

use super::*;
use crate::fast_path::{PackageMaterializer, SwapHandle};

struct PlainMaterializer;

impl PackageMaterializer for PlainMaterializer {
    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        _mutable: bool,
        _npm_umask: Umask,
    ) -> io::Result<()> {
        copy_dir(entry.path(), dst)
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        copy_dir(src, dst)
    }

    fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
        unreachable!()
    }

    fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
        unreachable!()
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

fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

#[test]
fn in_place_mutation_of_hardlinked_dependency_is_rejected_on_save_and_restore() {
    for (case, filed, mutate_contents) in [
        ("unfiled record, chmod only", false, false),
        ("filed record, chmod only", true, false),
        ("unfiled record, chmod and overwrite", false, true),
        ("filed record, chmod and overwrite", true, true),
    ] {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        let dep_integrity = Integrity::from_sha512_bytes([0x42; 64]);
        let dep_entry = store
            .ingest_with(&dep_integrity, |dst| {
                fs::create_dir_all(dst.join("bin"))?;
                fs::write(dst.join("package.json"), r#"{"name":"native"}"#)?;
                fs::write(dst.join("bin/tool"), b"original")?;
                fs::set_permissions(dst.join("bin/tool"), fs::Permissions::from_mode(0o444))?;
                Ok(())
            })
            .unwrap();
        if filed {
            store.file_new_records().unwrap();
        }

        let proj = tmp.path().join("project");
        let pkg_dir = proj.join("node_modules/writer");
        let dep_dir = proj.join("node_modules/native");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(pkg_dir.join("package.json"), r#"{"name":"writer"}"#).unwrap();
        fs::write(pkg_dir.join("built.txt"), "ok").unwrap();
        fs::create_dir_all(dep_dir.join("bin")).unwrap();
        fs::hard_link(
            dep_entry.path().join("package.json"),
            dep_dir.join("package.json"),
        )
        .unwrap();
        fs::hard_link(dep_entry.path().join("bin/tool"), dep_dir.join("bin/tool")).unwrap();

        let key = inputs().prepare().unwrap();
        let dep = InstalledDependency {
            name: "native".to_owned(),
            dir: dep_dir.clone(),
            integrity: dep_integrity,
            bundle_path: PathBuf::new(),
            linked_bins: BTreeSet::new(),
            kept: true,
        };

        let saved_clean = ingest_built(
            &store,
            &PlainMaterializer,
            &BuildSave {
                key: &key,
                src: &pkg_dir,
                node_modules: &[],
                dependencies: std::slice::from_ref(&dep),
                kept_dependencies: &[],
                npm_umask: Umask::new(0o022),
            },
            &|| {},
        )
        .unwrap();
        assert_eq!(saved_clean, BuildIngestOutcome::Saved, "{case}");

        let tool = dep_dir.join("bin/tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        if mutate_contents {
            fs::write(&tool, b"corrupted").unwrap();
        }

        let saved_mutated = ingest_built(
            &store,
            &PlainMaterializer,
            &BuildSave {
                key: &key,
                src: &pkg_dir,
                node_modules: &[],
                dependencies: std::slice::from_ref(&dep),
                kept_dependencies: &[],
                npm_umask: Umask::new(0o022),
            },
            &|| {},
        )
        .unwrap();
        assert!(
            matches!(saved_mutated, BuildIngestOutcome::Skipped(_)),
            "{case}: mutated hardlinked dependency must not be saved: {saved_mutated:?}"
        );

        let restore_dir = proj.join("node_modules/writer-restore");
        fs::create_dir_all(&restore_dir).unwrap();
        fs::write(restore_dir.join("package.json"), r#"{"name":"writer"}"#).unwrap();
        let restored = extract_built(
            &store,
            &PlainMaterializer,
            &BuildRestore {
                key: &key,
                dependencies: std::slice::from_ref(&dep),
                kept_dependencies: &[],
                linked_bins: &[],
                dest: &restore_dir,
                staging: &proj.join("node_modules/.stage-restore"),
                npm_umask: Umask::new(0o022),
            },
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            restored,
            BuildExtractOutcome::DependencyChanged,
            "{case}: mutated hardlinked dependency must reject restore"
        );
        assert!(store.owes_check(), "{case}: mutated entry must be queued");
    }
}
