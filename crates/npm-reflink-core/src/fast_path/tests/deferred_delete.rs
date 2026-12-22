use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    fast_path::{
        materializer::{PackageMaterializer, SwapHandle, SwapHandleKind},
        publish::transaction::PublishTransaction,
    },
    store::{Store, StoreEntry},
    umask::Umask,
};

struct RemovesDisplaced;

impl PackageMaterializer for RemovesDisplaced {
    fn materialize_package(
        &self,
        _entry: &StoreEntry,
        _dst: &Path,
        _mutable: bool,
        _npm_umask: Umask,
    ) -> io::Result<()> {
        unreachable!()
    }
    fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
        unreachable!()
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
    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
        let Some(displaced) = handle.displaced_path() else {
            return Ok(());
        };
        if fs::symlink_metadata(displaced)?.is_dir() {
            fs::remove_dir_all(displaced)
        } else {
            fs::remove_file(displaced)
        }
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

enum Displaced {
    Package(usize),
    StoreWrapper(usize),
    SymlinkToPackage(usize),
}

struct Case {
    label: &'static str,
    displaced: &'static [Displaced],
    defer_delete: bool,
    trash_is_symlink: bool,
    parked: Option<usize>,
}

fn write_entries(dir: &Path, count: usize) {
    fs::create_dir_all(dir).unwrap();
    for i in 0..count {
        fs::write(dir.join(format!("file-{i}.js")), "x").unwrap();
    }
}

#[test]
fn commit_parks_displaced_dirs_as_one_batch_once_their_total_reaches_the_threshold() {
    use Displaced::*;
    let cases = [
        Case {
            label: "small package dirs add up",
            displaced: &[Package(4), Package(4), Package(4), Package(4)],
            defer_delete: true,
            trash_is_symlink: false,
            parked: Some(4),
        },
        Case {
            label: "store wrappers count the packages under node_modules",
            displaced: &[StoreWrapper(8), StoreWrapper(8)],
            defer_delete: true,
            trash_is_symlink: false,
            parked: Some(2),
        },
        Case {
            label: "under the threshold stays inline",
            displaced: &[Package(5), Package(5)],
            defer_delete: true,
            trash_is_symlink: false,
            parked: None,
        },
        Case {
            label: "symlinked targets neither count nor get parked",
            displaced: &[SymlinkToPackage(20), Package(3)],
            defer_delete: true,
            trash_is_symlink: false,
            parked: None,
        },
        Case {
            label: "sync delete never parks",
            displaced: &[Package(4), Package(4), Package(4), Package(4)],
            defer_delete: false,
            trash_is_symlink: false,
            parked: None,
        },
        Case {
            label: "unsafe trash layout falls back to inline",
            displaced: &[Package(4), Package(4), Package(4), Package(4)],
            defer_delete: true,
            trash_is_symlink: true,
            parked: None,
        },
    ];

    for case in cases {
        let label = case.label;
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        fs::create_dir_all(&nm).unwrap();
        let outside = tmp.path().join("outside");
        let store = Store::new(tmp.path().join("store"));
        if case.trash_is_symlink {
            fs::create_dir_all(store.trash_dir().parent().unwrap()).unwrap();
            fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, store.trash_dir()).unwrap();
        }

        let m = RemovesDisplaced;
        let mut tx = PublishTransaction::new(&m, tmp.path());
        let mut displaced_paths = Vec::new();
        let mut link_targets = Vec::new();
        for (i, kind) in case.displaced.iter().enumerate() {
            let displaced = nm.join(format!(".pkg-{i}-old"));
            match *kind {
                Package(entries) => write_entries(&displaced, entries),
                StoreWrapper(entries) => write_entries(&displaced.join("node_modules"), entries),
                SymlinkToPackage(entries) => {
                    let target = tmp.path().join(format!("target-{i}"));
                    write_entries(&target, entries);
                    std::os::unix::fs::symlink(&target, &displaced).unwrap();
                    link_targets.push(target);
                }
            }
            tx.push(SwapHandle {
                target: nm.join(format!("pkg-{i}")),
                kind: SwapHandleKind::DisplacedForRemoval {
                    displaced: displaced.clone(),
                },
            });
            displaced_paths.push(displaced);
        }

        let parked = tx.commit(Some(&store), case.defer_delete);

        for displaced in &displaced_paths {
            assert!(
                fs::symlink_metadata(displaced).is_err(),
                "{label}: `{}` must be gone after commit",
                displaced.display()
            );
        }
        for target in &link_targets {
            assert_eq!(
                fs::read_dir(target).unwrap().count(),
                20,
                "{label}: a displaced symlink's target must stay intact"
            );
        }
        match case.parked {
            Some(dirs) => {
                assert_eq!(parked.len(), 1, "{label}: one trash entry per transaction");
                let batch = store.trash_dir().join(&parked[0]);
                assert_eq!(fs::read_dir(&batch).unwrap().count(), dirs, "{label}");
                store.remove_trash_entry(&parked[0]).unwrap();
                assert!(!batch.exists(), "{label}: reaping removes the whole batch");
            }
            None => {
                assert!(parked.is_empty(), "{label}: nothing is parked");
                let trash_entries = fs::read_dir(store.trash_dir())
                    .map(|entries| entries.count())
                    .unwrap_or(0);
                assert_eq!(trash_entries, 0, "{label}: no trash entry is left behind");
            }
        }
    }
}
