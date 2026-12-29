use std::{
    ffi::OsString,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    sync::atomic::AtomicBool,
    time::{Duration, SystemTime},
};

use npm_reflink_core::{fast_path::CopiedAhead, store::Store, umask::Umask};

use super::own_files::{Project, meta};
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
    let store = Store::new(project.dir().join("package-store"));
    (project, store)
}

fn copy_ahead<'a>(
    project: &'a Project,
    store: &'a Store,
    npm_ended: bool,
) -> Result<Option<CopiedAhead<'a>>, String> {
    CopiedAhead::copy(
        &project.cwd,
        store,
        &project.materializer,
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
