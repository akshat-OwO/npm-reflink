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

fn write_clean_writer(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    for (file, body) in [
        ("package.json", r#"{"name":"writer"}"#),
        ("built.txt", "ok"),
    ] {
        let path = dir.join(file);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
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
        write_clean_writer(&pkg_dir);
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

#[test]
fn bin_or_permission_change_on_private_dependency_is_rejected_on_save_and_restore() {
    for (case, linked_bin, rel, mutated_mode) in [
        (
            "private data file chmod 0600",
            false,
            "data.txt",
            Some(0o600),
        ),
        (
            "private linked bin chmod 0700",
            true,
            "bin/tool",
            Some(0o700),
        ),
        ("linked bin chmod 0744", true, "bin/tool", Some(0o744)),
        ("linked bin reverted to CRLF", true, "bin/tool", None),
    ] {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("store"));
        let dep_integrity = Integrity::from_sha512_bytes([0x53; 64]);
        let dep_entry = store
            .ingest_with(&dep_integrity, |dst| {
                fs::create_dir_all(dst.join("bin"))?;
                fs::write(dst.join("package.json"), r#"{"name":"native"}"#)?;
                fs::write(dst.join("data.txt"), b"foo")?;
                fs::write(dst.join("bin/tool"), b"#!/usr/bin/env node\r\n")?;
                Ok(())
            })
            .unwrap();

        let proj = tmp.path().join("project");
        let pkg_dir = proj.join("node_modules/writer");
        let dep_dir = proj.join("node_modules/native");
        write_clean_writer(&pkg_dir);
        copy_dir(dep_entry.path(), &dep_dir).unwrap();
        for (file, mode) in [
            ("package.json", 0o644),
            ("data.txt", 0o644),
            ("bin/tool", if linked_bin { 0o755 } else { 0o644 }),
        ] {
            fs::set_permissions(dep_dir.join(file), fs::Permissions::from_mode(mode)).unwrap();
        }
        if linked_bin {
            fs::write(dep_dir.join(rel), b"#!/usr/bin/env node\n").unwrap();
        }

        let key = inputs().prepare().unwrap();
        let mut linked_bins = BTreeSet::new();
        if linked_bin {
            linked_bins.insert(PathBuf::from(rel));
        }
        let dep = InstalledDependency {
            name: "native".to_owned(),
            dir: dep_dir.clone(),
            integrity: dep_integrity,
            bundle_path: PathBuf::new(),
            linked_bins,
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

        if let Some(mode) = mutated_mode {
            fs::set_permissions(dep_dir.join(rel), fs::Permissions::from_mode(mode)).unwrap();
        } else {
            fs::copy(dep_entry.path().join(rel), dep_dir.join(rel)).unwrap();
            fs::set_permissions(dep_dir.join(rel), fs::Permissions::from_mode(0o755)).unwrap();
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
            "{case}: edited private dependency must skip save: {saved_mutated:?}"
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
            "{case}: edited private dependency must reject restore"
        );
    }
}
