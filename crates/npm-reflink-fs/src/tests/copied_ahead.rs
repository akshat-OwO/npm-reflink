use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    fast_path::{CopiedAhead, OwnFiles, PackageMaterializer},
    store::Store,
    umask::Umask,
};

use super::{
    own_files::{Project, meta},
    own_files_stopped::WatchedCopies,
};
use crate::sys;

const ROOT_ENTRIES: [&str; 5] = [
    "node_modules",
    "package-lock.json",
    "package.json",
    "packages",
    "plain-folder",
];

fn project_with_prepare(prepare: &str) -> (Project, Store) {
    let project = Project::new();
    project.write(
        "package-lock.json",
        r#"{"packages":{"node_modules/one":{"resolved":"packages/one","link":true}}}"#,
    );
    project.write(
        "packages/one/package.json",
        &format!(r#"{{"name":"one","version":"1.0.0","scripts":{{"{prepare}":"true"}}}}"#),
    );
    project.write("plain-folder/file", "");
    let store = Store::new(project.cwd.with_file_name("package-store"));
    (project, store)
}

fn copy_ahead<'a>(
    project: &'a Project,
    store: &'a Store,
    npm_ended: bool,
) -> Result<Option<CopiedAhead<'a>>, String> {
    copy_ahead_with(&project.materializer, project, store, npm_ended)
}

fn copy_ahead_with<'a>(
    materializer: &'a dyn PackageMaterializer,
    project: &Project,
    store: &'a Store,
    npm_ended: bool,
) -> Result<Option<CopiedAhead<'a>>, String> {
    CopiedAhead::copy(
        &project.cwd,
        store,
        materializer,
        Umask::new(0o022),
        &AtomicBool::new(npm_ended),
    )
}

fn trash(store: &Store) -> Vec<OsString> {
    fs::read_dir(store.trash_dir())
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name())
        .collect()
}

#[test]
fn copies_made_ahead_take_the_place_of_what_is_still_the_same() {
    let (project, store) = project_with_prepare("prepare");
    let files = [
        ("whole", 0o444, "node_modules/whole/index.js", 0o644),
        ("command", 0o555, "node_modules/whole/bin/cli.js", 0o755),
        ("scoped", 0o444, "node_modules/@scope/pkg/index.js", 0o644),
        ("mixed", 0o444, "node_modules/mixed/index.js", 0o644),
        ("below", 0o444, "node_modules/mixed/lib/below.js", 0o644),
        ("edited", 0o644, "node_modules/edited/index.js", 0o644),
        ("grown", 0o444, "node_modules/grown/index.js", 0o644),
        ("nested", 0o444, "packages/one/node_modules/a/a.js", 0o644),
        ("group", 0o444, "node_modules/group/index.js", 0o644),
        ("loose", 0o444, "node_modules/loose", 0o644),
    ];
    for (name, mode, rel, _) in files {
        project.link(name, mode, rel);
    }
    project.write("node_modules/mixed/own.js", "its own\n");
    let inode = |rel: &str| meta(&project.path(rel)).ino();
    let own = inode("node_modules/mixed/own.js");
    sys::set_hardlink_marker(&project.path("node_modules/whole"));
    let mode_of = |rel: &str| meta(&project.path(rel)).mode() & 0o7777;
    for (folder, mode) in [("whole/bin", 0o750), ("group", 0o2755)] {
        let folder = project.path("node_modules").join(folder);
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    }
    let folders = [
        "node_modules/whole/bin",
        "node_modules/whole",
        "node_modules/@scope/pkg",
        "node_modules/@scope",
        "node_modules/mixed/lib",
        "node_modules/mixed",
        "node_modules/group",
        "node_modules",
        "packages/one/node_modules",
        "packages/one",
    ];
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let set_old = |rel: &str| {
        let folder = fs::File::open(project.path(rel)).unwrap();
        folder.set_modified(old).unwrap();
    };
    folders.into_iter().for_each(set_old);
    let before = folders.map(inode);

    let ahead = copy_ahead(&project, &store, false).unwrap().unwrap();

    assert_eq!(folders.map(inode), before);
    assert_eq!(project.root_entries(), ROOT_ENTRIES);
    for (name, _, rel, _) in files {
        assert_eq!(meta(&project.path(rel)).nlink(), 2, "{name}");
    }
    let edited = project.store_file("edited", 0o644);
    fs::write(&edited, "edited since\n").unwrap();
    project.write("node_modules/grown/new.js", "new\n");

    let given = project.own_files().give_copies_made_ahead(&ahead).unwrap();

    assert_eq!(given.files, files.len());
    for (name, store_mode, rel, mode) in files {
        let store = project.store_file(name, store_mode);
        assert_eq!(meta(&project.path(rel)).nlink(), 1, "{name}");
        assert_eq!(mode_of(rel), mode, "{name}");
        assert_eq!(meta(&store).mode() & 0o7777, store_mode, "{name}");
        assert_eq!(
            fs::read(project.path(rel)).unwrap(),
            fs::read(&store).unwrap(),
            "{name}"
        );
    }
    assert_eq!(inode("node_modules/mixed/own.js"), own);
    let new = fs::read_to_string(project.path("node_modules/grown/new.js"));
    assert_eq!(new.unwrap(), "new\n");
    let moved: Vec<_> = folders
        .into_iter()
        .zip(before)
        .filter(|(folder, before)| inode(folder) != *before)
        .map(|(folder, _)| folder)
        .collect();
    assert_eq!(
        moved,
        [
            "node_modules/whole/bin",
            "node_modules/whole",
            "node_modules/@scope/pkg",
            "node_modules/mixed/lib",
        ]
    );
    for folder in folders {
        let modified = meta(&project.path(folder)).modified().unwrap();
        assert_eq!(modified, old, "{folder}");
    }
    assert_eq!(mode_of("node_modules/whole/bin"), 0o750);
    assert_eq!(mode_of("node_modules/group"), 0o2755);
    assert!(!sys::has_hardlink_marker(
        &project.path("node_modules/whole")
    ));
    assert_eq!(project.root_entries(), ROOT_ENTRIES);
    assert!(project.record().is_some());

    let left = ahead.leave_for_deletion();
    assert_eq!(left.store_root, store.root());
    assert_eq!(left.entries, trash(&store));
    store.remove_trash_entry(&left.entries[0]).unwrap();
    assert!(project.own_files().check().unwrap().is_done());
}

#[test]
fn copies_npm_never_asks_for_leave_nothing_behind() {
    for (case, prepare, shared, npm_ended) in [
        ("unused", "prepare", true, false),
        ("npm ended first", "prepare", true, true),
        ("no prepare", "test", true, false),
        ("nothing shared", "prepare", false, false),
    ] {
        let (project, store) = project_with_prepare(prepare);
        project.write("node_modules/plain/own.js", "its own\n");
        if shared {
            project.link("plain", 0o444, "node_modules/plain/index.js");
        }

        let ahead = copy_ahead(&project, &store, npm_ended);

        match case {
            "unused" => assert_eq!(ahead.as_ref().unwrap().as_ref().unwrap().len(), 1),
            "npm ended first" => assert!(ahead.is_err(), "{case}"),
            _ => assert!(ahead.as_ref().is_ok_and(Option::is_none), "{case}"),
        }
        drop(ahead);
        assert_eq!(trash(&store), Vec::<OsString>::new(), "{case}");
        assert_eq!(project.root_entries(), ROOT_ENTRIES, "{case}");
        if shared {
            let file = project.path("node_modules/plain/index.js");
            assert_eq!(meta(&file).nlink(), 2, "{case}");
        }
    }
}

#[test]
fn an_exchange_that_fails_or_meets_a_change_keeps_every_file_and_shares_none() {
    let added = "node_modules/whole/added.js";
    let edited = "node_modules/whole/lib/index.js";
    let folders = ["node_modules/whole", "node_modules/whole/lib"];
    for case in [
        "another mount",
        "file added",
        "file edited",
        "folder closed",
        "inner folder closed",
    ] {
        let (project, store) = project_with_prepare("prepare");
        project.link("whole", 0o444, "node_modules/whole/index.js");
        project.link("deeper", 0o644, edited);
        let shared = project.store_file("deeper", 0o644);
        let set_mode = |rel: &str, mode| {
            fs::set_permissions(project.path(rel), fs::Permissions::from_mode(mode))
        };
        for folder in folders {
            set_mode(folder, 0o755).unwrap();
        }
        let changes = AtomicBool::new(case != "another mount");
        let moves = WatchedCopies::moving(&project, |from| {
            if case == "another mount" && from.starts_with(store.root()) {
                return Err(io::ErrorKind::CrossesDevices.into());
            }
            if changes.swap(false, Ordering::SeqCst) {
                match case {
                    "file added" => project.write(added, "added\n"),
                    "folder closed" => set_mode(folders[0], 0o700)?,
                    "inner folder closed" => set_mode(folders[1], 0o700)?,
                    _ => fs::write(project.path(edited), "edited\n")?,
                }
            }
            Ok(())
        });
        let ahead = copy_ahead_with(&moves, &project, &store, false)
            .unwrap()
            .unwrap();
        assert_eq!(ahead.len(), 2, "{case}");

        OwnFiles::new(&project.cwd, BTreeSet::new(), &moves, Umask::new(0o022))
            .give_copies_made_ahead(&ahead)
            .unwrap();
        drop(ahead);

        for rel in ["node_modules/whole/index.js", edited] {
            assert_eq!(meta(&project.path(rel)).nlink(), 1, "{case}: {rel}");
        }
        assert_eq!(project.path(added).exists(), case == "file added");
        for (folder, closed) in folders
            .into_iter()
            .zip(["folder closed", "inner folder closed"])
        {
            let mode = if case == closed { 0o700 } else { 0o755 };
            let now = meta(&project.path(folder)).mode() & 0o7777;
            assert_eq!(now, mode, "{case}: {folder}");
        }
        assert_eq!(
            fs::read(project.path(edited)).unwrap(),
            fs::read(&shared).unwrap(),
            "{case}"
        );
        assert_eq!(trash(&store), Vec::<OsString>::new(), "{case}");
    }
}

#[test]
fn a_changed_folder_that_cannot_be_put_back_is_not_deleted() {
    for is_in_trash in [false, true] {
        let (project, store) = project_with_prepare("prepare");
        let folder = project.path("node_modules/whole");
        project.link("whole", 0o444, "node_modules/whole/index.js");
        let exchanges = AtomicUsize::new(0);
        let moves = WatchedCopies::moving(&project, |from| {
            if exchanges.fetch_add(1, Ordering::SeqCst) == 0 {
                project.write("node_modules/whole/added.js", "added\n");
                return Ok(());
            }
            fs::set_permissions(from, fs::Permissions::from_mode(0o555))?;
            Err(io::ErrorKind::PermissionDenied.into())
        });
        let ahead = copy_ahead_with(&moves, &project, &store, false)
            .unwrap()
            .unwrap();
        if is_in_trash {
            fs::write(store.trash_dir().with_file_name("kept"), "").unwrap();
        }

        OwnFiles::new(&project.cwd, BTreeSet::new(), &moves, Umask::new(0o022))
            .give_copies_made_ahead(&ahead)
            .unwrap();
        let [kept] = ahead.kept_originals().try_into().unwrap();
        let to_delete = ahead.leave_for_deletion().entries;

        assert_eq!(exchanges.load(Ordering::SeqCst), 2);
        assert_eq!((&kept.folder, kept.is_in_trash), (&folder, is_in_trash));
        assert_eq!(kept.place.starts_with(store.trash_dir()), is_in_trash);
        assert_eq!(to_delete.is_empty(), is_in_trash);
        assert_eq!(meta(&kept.place).mode() & 0o7777, 0o555);
        let added = fs::read_to_string(kept.place.join("added.js"));
        assert_eq!(added.unwrap(), "added\n");
        fs::set_permissions(&kept.place, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(meta(&folder.join("index.js")).nlink(), 1);
    }
}
