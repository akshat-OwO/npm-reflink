use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    fast_path::{FileReplacement, Given, OwnFiles, PackageMaterializer, SwapHandle},
    store::StoreEntry,
    umask::Umask,
};

use super::own_files::{Project, meta};

type OnMove<'a> = dyn Fn(&Path) -> io::Result<()> + Send + Sync + 'a;
type OnCopy<'a> = dyn Fn(usize, &Path, &Path) -> io::Result<()> + Send + Sync + 'a;

pub(super) struct WatchedCopies<'a> {
    project: &'a Project,
    copies: AtomicUsize,
    on_copy: Box<OnCopy<'a>>,
    on_move: Box<OnMove<'a>>,
}

impl<'a> WatchedCopies<'a> {
    fn new(
        project: &'a Project,
        on_copy: impl Fn(usize, &Path, &Path) -> io::Result<()> + Send + Sync + 'a,
    ) -> Self {
        Self {
            project,
            copies: AtomicUsize::new(0),
            on_copy: Box::new(on_copy),
            on_move: Box::new(|_| Ok(())),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn moving(
        project: &'a Project,
        on_move: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'a,
    ) -> Self {
        Self {
            on_move: Box::new(on_move),
            ..Self::new(project, |_, _, _| Ok(()))
        }
    }

    fn give(&self) -> Result<Given, String> {
        OwnFiles::new(&self.project.cwd, BTreeSet::new(), self, Umask::new(0o022))
            .give_before_scripts()
    }

    fn real(&self) -> &dyn PackageMaterializer {
        &self.project.materializer
    }
}

impl PackageMaterializer for WatchedCopies<'_> {
    fn copy_private(&self, src: &Path, dst: &Path, contents_umask: Umask) -> io::Result<()> {
        let copy = self.copies.fetch_add(1, Ordering::SeqCst) + 1;
        (self.on_copy)(copy, src, dst)?;
        self.real().copy_private(src, dst, contents_umask)
    }

    fn replace_file(
        &self,
        copy: &Path,
        target: &Path,
        replacement: FileReplacement,
    ) -> io::Result<()> {
        (self.on_move)(copy)?;
        self.real().replace_file(copy, target, replacement)
    }

    fn exchange_folders(&self, one: &Path, other: &Path) -> io::Result<()> {
        (self.on_move)(one)?;
        self.real().exchange_folders(one, other)
    }

    fn has_only_our_attributes(&self, dir: &Path) -> bool {
        self.real().has_only_our_attributes(dir)
    }

    fn has_hardlink_marker(&self, dir: &Path) -> bool {
        self.real().has_hardlink_marker(dir)
    }

    fn clear_hardlink_marker(&self, dir: &Path) {
        self.real().clear_hardlink_marker(dir);
    }

    fn own_files_record(&self, node_modules: &Path) -> Option<Vec<u8>> {
        self.real().own_files_record(node_modules)
    }

    fn write_own_files_record(&self, node_modules: &Path, record: &[u8]) {
        self.real().write_own_files_record(node_modules, record);
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        self.real().create_staging(target)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        self.real().acquire_project_lock(root_target)
    }

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        self.real().abort_staging(staging)
    }

    fn umask(&self) -> Umask {
        self.real().umask()
    }

    fn materialize_package(&self, _: &StoreEntry, _: &Path, _: bool, _: Umask) -> io::Result<()> {
        unreachable!()
    }

    fn copy_for_ingestion(&self, _: &Path, _: &Path) -> io::Result<()> {
        unreachable!()
    }

    fn stage_swap(&self, _: &Path, _: &Path, _: bool, _: Option<&str>) -> io::Result<SwapHandle> {
        unreachable!()
    }

    fn stage_remove(&self, _: &Path, _: bool) -> io::Result<Option<SwapHandle>> {
        unreachable!()
    }

    fn commit_swap(&self, _: SwapHandle) -> io::Result<()> {
        unreachable!()
    }

    fn rollback_swap(&self, _: SwapHandle) -> io::Result<()> {
        unreachable!()
    }

    fn sweep_stale_siblings(&self, _: &Path) -> io::Result<usize> {
        unreachable!()
    }
}

const SHARED: [(&str, u32, &str, u32); 5] = [
    ("code", 0o444, "node_modules/plain/index.js", 0o644),
    ("a command", 0o555, "node_modules/plain/cli.js", 0o755),
    ("deeper", 0o444, "node_modules/plain/lib/deep.js", 0o644),
    ("loose", 0o444, "node_modules/loose", 0o644),
    (
        "a workspace's",
        0o444,
        "packages/one/node_modules/below/index.js",
        0o644,
    ),
];

const FOLDERS: [&str; 6] = [
    "node_modules",
    "node_modules/plain",
    "node_modules/plain/lib",
    "packages/one",
    "packages/one/node_modules",
    "packages/one/node_modules/below",
];

fn project_with_shared_files() -> Project {
    let project = Project::new();
    for (name, mode, rel, _) in SHARED {
        project.link(name, mode, rel);
    }
    for folder in FOLDERS {
        fs::File::open(project.path(folder))
            .unwrap()
            .set_modified(old())
            .unwrap();
    }
    project
}

fn old() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn folders_with_new_times(project: &Project) -> Vec<&'static str> {
    FOLDERS
        .into_iter()
        .filter(|folder| meta(&project.path(folder)).modified().unwrap() != old())
        .collect()
}

fn own_files_of(project: &Project) -> BTreeMap<&'static str, u64> {
    let mut own = BTreeMap::new();
    for (name, store_mode, rel, own_mode) in SHARED {
        let file = project.path(rel);
        let found = meta(&file);
        let store = project.store_file(name, store_mode);
        let mode = if found.ino() == meta(&store).ino() {
            store_mode
        } else {
            own.insert(rel, found.ino());
            own_mode
        };
        assert_eq!(found.mode() & 0o7777, mode, "{name}");
        assert_eq!(found.mtime(), 499_162_500, "{name}");
        assert_eq!(fs::read(&file).unwrap(), fs::read(&store).unwrap());
    }
    own
}

#[test]
fn copying_that_stops_leaves_whole_files_and_the_next_install_copies_the_rest() {
    for full_at in 1..=SHARED.len() {
        let project = project_with_shared_files();
        let stops = WatchedCopies::new(&project, |copy, _, dst| {
            if copy < full_at {
                return Ok(());
            }
            fs::write(dst, "half a f")?;
            Err(io::ErrorKind::StorageFull.into())
        });

        let why = stops.give().unwrap_err();

        assert!(why.contains("no storage space"), "{why}");
        assert_eq!(project.record(), None);
        assert_eq!(folders_with_new_times(&project), Vec::<&str>::new());
        assert_eq!(
            project.root_entries(),
            ["node_modules", "package.json", "packages"]
        );
        let finished = own_files_of(&project);
        assert_eq!(finished.len(), full_at - 1);

        let given = WatchedCopies::new(&project, |_, _, _| Ok(())).give();

        assert_eq!(given.unwrap().files, SHARED.len() - finished.len());
        let own = own_files_of(&project);
        assert_eq!(own.len(), SHARED.len());
        for (rel, inode) in finished {
            assert_eq!(own[rel], inode, "{rel} was copied twice");
        }
        assert_eq!(folders_with_new_times(&project), Vec::<&str>::new());
        assert!(project.record().is_some());
    }
}

#[test]
fn a_file_something_else_changes_before_its_copy_stays_as_that_left_it() {
    let project = project_with_shared_files();
    let replaced = project.path("node_modules/plain/index.js");
    let removed = project.path("node_modules/plain/cli.js");
    let races = WatchedCopies::new(&project, |_, src, _| {
        if src == replaced {
            let new = project.path("new.js");
            fs::write(&new, "new contents\n")?;
            fs::set_permissions(&new, fs::Permissions::from_mode(0o644))?;
            fs::rename(new, src)?;
        } else if src == removed {
            fs::remove_file(src)?;
        }
        Ok(())
    });

    let why = races.give().unwrap_err();

    assert!(why.contains("cli.js"), "{why}");
    assert_eq!(project.record(), None);
    assert_eq!(fs::read_to_string(&replaced).unwrap(), "new contents\n");
    assert!(!removed.exists());
    for (_, _, rel, _) in SHARED {
        let file = project.path(rel);
        assert!(file == removed || meta(&file).nlink() == 1, "{rel}");
    }
}
