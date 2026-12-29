use std::{
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    time::{Duration, UNIX_EPOCH},
};

use npm_reflink_testing::TempDir;

use super::{
    bulk::{is_surely_unchanged, list_folder},
    bulk_entries::{Entry, FileFacts},
    *,
};
use crate::store::is_apfs;

const MORE_THAN_ONE_BUFFER: usize = 2000;
const PUBLISHED_AT: Duration = Duration::new(1_700_000_000, 123_456_789);

fn write(path: &Path, text: &str, mode: u32, mtime: Duration) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    let file = fs::File::options().append(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + mtime).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn list_one_by_one(dir: &Path) -> Vec<Entry> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            let file = meta.is_file().then(|| FileFacts {
                size: i64::try_from(meta.len()).unwrap(),
                seconds: meta.mtime(),
                nanos: meta.mtime_nsec(),
                mode: meta.mode() & 0o7777,
            });
            Entry {
                name: entry.file_name(),
                file,
            }
        })
        .collect();
    entries.sort_unstable();
    entries
}

#[test]
fn a_folder_listed_in_bulk_has_the_same_facts_as_one_by_one() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    write(&dir.join("package.json"), "{}", 0o644, PUBLISHED_AT);
    write(&dir.join("empty.js"), "", 0o444, Duration::from_secs(1));
    write(&dir.join("run.sh"), "#!/bin/sh\n", 0o755, PUBLISHED_AT);
    write(&dir.join("grüße-日本-🚀.txt"), "1", 0o600, PUBLISHED_AT);
    write(&dir.join("é".repeat(120)), "1", 0o644, PUBLISHED_AT);
    write(&dir.join("n".repeat(255)), "1", 0o644, PUBLISHED_AT);
    fs::create_dir(dir.join("empty")).unwrap();
    for n in 0..MORE_THAN_ONE_BUFFER {
        let path = dir.join(format!("file-with-a-long-name-{n}.js"));
        write(&path, &"x".repeat(n), 0o644, PUBLISHED_AT);
    }
    let before = list_folder(dir).unwrap();
    assert_eq!(before.len(), MORE_THAN_ONE_BUFFER + 7);
    assert_eq!(before, list_one_by_one(dir));

    fs::write(dir.join("package.json"), "[]").unwrap();
    let after = list_folder(dir).unwrap();
    assert_ne!(after, before);
    assert_eq!(after, list_one_by_one(dir));
}

#[test]
fn only_a_folder_on_apfs_with_plain_files_and_folders_is_listed_in_bulk() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let on_apfs = |path: &Path| is_apfs(&fs::File::open(path).unwrap());
    assert!(on_apfs(dir));
    assert!(!on_apfs(Path::new("/dev")));

    fs::write(dir.join("a.js"), "1").unwrap();
    assert!(list_folder(dir).is_some());
    assert!(list_folder(Path::new("/dev")).is_none());
    assert!(list_folder(&dir.join("missing")).is_none());
    assert!(list_folder(dir).is_some());

    symlink("a.js", dir.join("link")).unwrap();
    assert!(list_folder(dir).is_none());
}

#[test]
fn only_a_package_with_the_published_files_is_surely_unchanged() {
    type Edit = fn(&Path);
    let cases: [(&str, bool, Edit); 13] = [
        ("nothing", true, |_| {}),
        ("file in node_modules", true, |dir| {
            write(&dir.join("node_modules/b/c.js"), "1", 0o644, PUBLISHED_AT);
        }),
        ("same size", false, |dir| {
            fs::write(dir.join("lib/deep/a.js"), "2").unwrap();
        }),
        ("other size, same mtime", false, |dir| {
            write(&dir.join("lib/deep/a.js"), "22", 0o644, PUBLISHED_AT);
        }),
        ("execute bit", false, |dir| {
            write(&dir.join("lib/deep/a.js"), "1", 0o755, PUBLISHED_AT);
        }),
        ("permission bits", false, |dir| {
            write(&dir.join("lib/deep/a.js"), "1", 0o600, PUBLISHED_AT);
        }),
        ("bin reverted to published CRLF", false, |dir| {
            write(&dir.join("cli.js"), "#!/bin/sh\r\n", 0o755, PUBLISHED_AT);
            write(
                &dir.join("../published/cli.js"),
                "#!/bin/sh\r\n",
                0o644,
                PUBLISHED_AT,
            );
        }),
        ("bin without its execute bit", false, |dir| {
            write(&dir.join("cli.js"), "1", 0o644, PUBLISHED_AT);
        }),
        ("new file", false, |dir| {
            write(&dir.join("lib/deep/b.js"), "1", 0o644, PUBLISHED_AT);
        }),
        ("removed file", false, |dir| {
            fs::remove_file(dir.join("lib/deep/a.js")).unwrap();
        }),
        ("folder instead of a file", false, |dir| {
            fs::remove_file(dir.join("lib/deep/a.js")).unwrap();
            fs::create_dir(dir.join("lib/deep/a.js")).unwrap();
        }),
        ("symlink", false, |dir| {
            symlink("a.js", dir.join("lib/deep/link")).unwrap();
        }),
        ("whole-second mtime", false, |dir| {
            let whole = Duration::from_secs(1_700_000_000);
            write(&dir.join("lib/deep/a.js"), "1", 0o644, whole);
            write(&dir.join("../published/lib/deep/a.js"), "1", 0o644, whole);
        }),
    ];
    for (case, unchanged, edit) in cases {
        let dir = TempDir::new().unwrap();
        let published = dir.path().join("published");
        let installed = dir.path().join("installed");
        for (root, bin_mode) in [(&published, 0o644), (&installed, 0o755)] {
            write(&root.join("cli.js"), "1", bin_mode, PUBLISHED_AT);
            write(&root.join("lib/deep/a.js"), "1", 0o644, PUBLISHED_AT);
        }
        edit(&installed);
        let dependency = InstalledDependency {
            name: "a".into(),
            dir: installed,
            integrity: Integrity::parse(&format!("sha512-{}==", "A".repeat(86))).unwrap(),
            bundle_path: PathBuf::new(),
            linked_bins: BTreeSet::from(["cli.js".into()]),
            kept: true,
        };
        let found = is_surely_unchanged(&published, Path::new(""), &dependency, Umask::new(0o022));
        assert_eq!(found, unchanged, "{case}");
    }
}
