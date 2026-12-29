use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use npm_reflink_core::{
    fast_path::{Checked, OwnFiles},
    umask::Umask,
};
use npm_reflink_testing::TempDir;

use crate::{Materializer, sys};

pub(super) struct Project {
    dir: TempDir,
    pub(super) cwd: PathBuf,
    pub(super) materializer: Materializer,
}

impl Project {
    pub(super) fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let project = Self {
            cwd: dir.path().join("app"),
            dir,
            materializer: Materializer::with_umask(Umask::new(0o022)).with_hardlinks(false),
        };
        project.write(
            "package.json",
            r#"{"name":"app","version":"1.0.0","workspaces":["packages/*"]}"#,
        );
        project.write(
            "packages/one/package.json",
            r#"{"name":"one","version":"1.0.0"}"#,
        );
        project.write(
            "node_modules/.package-lock.json",
            r#"{"name":"app","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{
                "linked/node_modules/below":{"version":"1.0.0"}}}"#,
        );
        project
    }

    pub(super) fn path(&self, rel: &str) -> PathBuf {
        self.cwd.join(rel)
    }

    pub(super) fn write(&self, rel: &str, contents: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    pub(super) fn store_file(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.dir.path().join("store").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            fs::write(&path, format!("contents of {name}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(499_162_500))
                .unwrap();
        }
        path
    }

    pub(super) fn link(&self, name: &str, mode: u32, rel: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::hard_link(self.store_file(name, mode), path).unwrap();
    }

    pub(super) fn own_files(&self) -> OwnFiles<'_> {
        OwnFiles::new(
            &self.cwd,
            BTreeSet::new(),
            &self.materializer,
            Umask::new(0o022),
        )
    }

    fn check(&self) -> Checked {
        self.own_files().check().unwrap()
    }

    pub(super) fn root_entries(&self) -> Vec<OsString> {
        let mut entries: Vec<_> = fs::read_dir(&self.cwd)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        entries
    }

    pub(super) fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn record(&self) -> Option<Vec<u8>> {
        sys::own_files_record(&self.path("node_modules"))
    }
}

pub(super) fn meta(path: &Path) -> fs::Metadata {
    fs::symlink_metadata(path).unwrap()
}

#[test]
fn every_shared_file_gets_its_own_copy_wherever_it_is() {
    let project = Project::new();
    let cases = [
        ("a package", 0o444, "node_modules/plain/index.js", 0o644),
        ("a command", 0o555, "node_modules/plain/cli.js", 0o755),
        (
            "a deeper node_modules",
            0o444,
            "node_modules/plain/dist/node_modules/deep.js",
            0o644,
        ),
        ("a scope", 0o444, "node_modules/@scope/pkg/index.js", 0o644),
        (
            "the linked layout",
            0o444,
            "node_modules/.store/dep@1.0.0/node_modules/dep/index.js",
            0o644,
        ),
        ("a dot folder", 0o444, "node_modules/.cache/file", 0o644),
        ("node_modules itself", 0o444, "node_modules/file", 0o644),
        (
            "a workspace",
            0o444,
            "packages/one/node_modules/below/index.js",
            0o644,
        ),
        (
            "a linked folder",
            0o444,
            "linked/node_modules/below/index.js",
            0o644,
        ),
        ("a mode of its own", 0o640, "node_modules/plain/own", 0o640),
    ];
    for (case, mode, rel, _) in cases {
        project.link(case, mode, rel);
    }
    project.link("one version, two places", 0o444, "node_modules/plain/tool");
    project.link("one version, two places", 0o444, "node_modules/other/tool");
    project.write("node_modules/plain/edited.js", "edited\n");
    fs::hard_link(
        project.path("node_modules/plain/edited.js"),
        project.path("node_modules/other/edited.js"),
    )
    .unwrap();
    sys::set_hardlink_marker(&project.path("node_modules/plain"));
    let folders = [
        "node_modules",
        "node_modules/plain",
        "packages/one",
        "packages/one/node_modules",
    ];
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for folder in folders {
        fs::File::open(project.path(folder))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let edited = meta(&project.path("node_modules/plain/edited.js")).ino();

    assert_eq!(project.check().shared, cases.len() + 2);
    assert_eq!(project.record(), None);
    assert_eq!(project.own_files().give(), Ok(cases.len() + 2));

    for (case, store_mode, rel, mode) in cases {
        let file = project.path(rel);
        let store = project.store_file(case, store_mode);
        assert_eq!(meta(&file).nlink(), 1, "{case}");
        assert_eq!(meta(&file).mode() & 0o7777, mode, "{case}");
        assert_eq!(meta(&file).mtime(), 499_162_500, "{case}");
        assert_eq!(
            fs::read(&file).unwrap(),
            fs::read(&store).unwrap(),
            "{case}"
        );
        assert_eq!(meta(&store).nlink(), 1, "{case}");
        assert_eq!(meta(&store).mode() & 0o7777, store_mode, "{case}");
    }
    for tool in ["node_modules/plain/tool", "node_modules/other/tool"] {
        assert_eq!(meta(&project.path(tool)).nlink(), 1, "{tool}");
    }
    assert_eq!(
        meta(&project.path("node_modules/plain/edited.js")).ino(),
        edited
    );
    for folder in folders {
        assert_eq!(
            meta(&project.path(folder)).modified().unwrap(),
            old,
            "{folder}"
        );
    }
    assert_eq!(
        project.root_entries(),
        ["linked", "node_modules", "package.json", "packages"]
    );

    assert!(project.record().is_some());
    assert!(project.check().is_done());
}

#[test]
fn the_record_stops_counting_when_something_else_may_have_written() {
    let project = Project::new();
    project.write("node_modules/plain/index.js", "plain\n");
    let modules = project.path("node_modules");
    let before = meta(&modules).modified().unwrap();
    assert!(project.check().is_done());
    let recorded = project.record().expect("a checked tree is recorded");
    assert_eq!(meta(&modules).modified().unwrap(), before);

    project.link("shared", 0o444, "node_modules/plain/shared.js");
    assert!(project.check().is_done(), "a recorded tree isn't searched");

    sys::set_hardlink_marker(&project.path("node_modules/plain"));
    assert_eq!(
        project.check().shared,
        1,
        "an unfinished install left a marker"
    );
    sys::clear_hardlink_marker(&project.path("node_modules/plain"));
    assert!(project.check().is_done());

    let lockfile = project.path("node_modules/.package-lock.json");
    let contents = fs::read(&lockfile).unwrap();
    fs::write(&lockfile, contents).unwrap();
    assert_eq!(
        project.check().shared,
        1,
        "an install wrote the Hidden Lockfile"
    );
    assert_eq!(project.record(), Some(recorded));

    fs::remove_file(project.path("node_modules/plain/shared.js")).unwrap();
    assert!(project.check().is_done());
    project.link("shared", 0o444, "packages/one/node_modules/new/shared.js");
    assert_eq!(project.check().shared, 1, "a node_modules it didn't cover");
}

#[test]
fn an_install_renews_the_record_only_for_trees_it_checked() {
    let project = Project::new();
    let checked = project.check().trees;
    let rewrite = || {
        project.write(
            "node_modules/.package-lock.json",
            r#"{"packages":{"linked/node_modules/a":{},"late/node_modules/b":{}}}"#,
        );
    };
    rewrite();
    let stale = project.record();
    project.link("late", 0o444, "late/node_modules/b/index.js");
    project.own_files().renew(&checked);
    assert_eq!(
        project.record(),
        stale,
        "late/node_modules was never checked"
    );

    fs::remove_dir_all(project.path("late")).unwrap();
    project.write("linked/node_modules/a/index.js", "new\n");
    project.own_files().renew(&checked);
    assert_ne!(project.record(), stale);
    assert!(project.check().is_done());
}

#[test]
fn a_folder_that_takes_no_attribute_is_searched_each_time() {
    let project = Project::new();
    project.write("node_modules/plain/index.js", "plain\n");
    let modules = project.path("node_modules");
    fs::set_permissions(&modules, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(modules.join("probe"), "").is_ok() {
        return;
    }

    let checks = [project.check(), project.check()];
    project.own_files().renew(&checks[1].trees);
    let recorded = project.record();
    fs::set_permissions(&modules, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        checks
            .iter()
            .all(|check| check.is_done() && !check.recorded)
    );
    assert_eq!(recorded, None);
}

#[test]
fn before_scripts_whatever_can_be_read_gets_its_own_copy() {
    let project = Project::new();
    project.link("plain", 0o444, "node_modules/plain/index.js");
    project.link("hidden", 0o444, "node_modules/.cache/hidden/file");
    project.link("half hidden", 0o444, "node_modules/.cache/hidden/linked");
    project.link("half hidden", 0o444, "node_modules/plain/linked");
    let hidden = project.path("node_modules/.cache/hidden");
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&hidden).is_ok() {
        return;
    }

    let strict = project.own_files().give();
    let copied_by_strict = meta(&project.path("node_modules/plain/index.js")).nlink() == 1;
    let given = project.own_files().give_before_scripts();
    let recorded = project.record();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(strict.is_err());
    assert!(!copied_by_strict);
    assert!(given.unwrap_err().contains(".cache/hidden"));
    assert_eq!(recorded, None);
    for file in ["index.js", "linked"] {
        let file = project.path("node_modules/plain").join(file);
        assert_eq!(meta(&file).nlink(), 1, "{}", file.display());
    }

    let given = project.own_files().give_before_scripts().unwrap();
    assert_eq!((given.files, given.recorded), (2, false));
    let given = project.own_files().give_before_scripts().unwrap();
    assert_eq!((given.files, given.recorded), (0, true));
}

#[test]
fn only_a_package_with_an_unread_folder_stays_marked_for_the_next_install() {
    let project = Project::new();
    let read_only = |rel: &str| {
        project.write(rel, "contents\n");
        fs::set_permissions(project.path(rel), fs::Permissions::from_mode(0o444)).unwrap();
    };
    let [whole, partly] =
        ["node_modules/whole", "node_modules/partly"].map(|rel| project.path(rel));
    project.link("whole", 0o444, "node_modules/whole/index.js");
    project.link("partly", 0o444, "node_modules/partly/index.js");
    read_only("node_modules/partly/lib/only_link.js");
    for package in [&whole, &partly] {
        sys::set_hardlink_marker(package);
    }
    let hidden = partly.join("lib");
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&hidden).is_ok() {
        return;
    }

    let given = project.own_files().give_before_scripts();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o755)).unwrap();
    read_only("node_modules/whole/made_by_a_script.js");

    assert!(given.unwrap_err().contains("partly/lib"));
    assert!(!sys::has_hardlink_marker(&whole));
    assert!(sys::has_hardlink_marker(&partly));

    project.own_files().give_before_scripts().unwrap();

    let mode = |file: PathBuf| meta(&file).mode() & 0o7777;
    assert_eq!(mode(hidden.join("only_link.js")), 0o644);
    assert_eq!(mode(partly.join("index.js")), 0o644);
    assert_eq!(mode(whole.join("made_by_a_script.js")), 0o444);
    assert!(!sys::has_hardlink_marker(&partly));
    assert!(project.record().is_some());
}
