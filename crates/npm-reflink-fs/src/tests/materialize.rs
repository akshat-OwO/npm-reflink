use std::collections::BTreeSet;

use super::*;
#[cfg(target_os = "macos")]
use crate::materializer::clone_has_npm_modes;
#[cfg(unix)]
use crate::materializer::{Masks, Source, WalkStrategy};

#[test]
fn materialize_local_default_tempdir() {
    let temp = TempDir::new().unwrap();
    verify_materialization_suite(temp.path(), None);
}

#[test]
fn materialize_rejects_missing_src_and_existing_dst_without_deleting_dst() {
    let temp = TempDir::new().unwrap();
    let mat = Materializer::new();

    let missing = temp.path().join("does-not-exist");
    let dst = temp.path().join("out");
    assert!(matches!(
        mat.materialize(&missing, &dst, Mode::Shared).unwrap_err(),
        FsError::SourceNotDirectory { .. }
    ));

    let file_src = temp.path().join("file.txt");
    fs::write(&file_src, "not a dir").unwrap();
    assert!(matches!(
        mat.materialize(&file_src, &dst, Mode::Shared).unwrap_err(),
        FsError::SourceNotDirectory { .. }
    ));

    let valid_src = temp.path().join("src");
    create_sample_package(&valid_src, "pkg");
    let existing_dst = temp.path().join("existing");
    fs::create_dir_all(&existing_dst).unwrap();
    fs::write(existing_dst.join("keep.txt"), "do-not-delete").unwrap();

    assert!(matches!(
        mat.materialize(&valid_src, &existing_dst, Mode::Shared)
            .unwrap_err(),
        FsError::DestinationExists { .. }
    ));
    assert_eq!(
        fs::read_to_string(existing_dst.join("keep.txt")).unwrap(),
        "do-not-delete",
        "pre-existing destination must never be modified or deleted"
    );
}

#[cfg(unix)]
#[test]
fn materialize_rejects_escaping_chained_and_dangling_symlinks_without_leftovers() {
    let temp = TempDir::new().unwrap();
    let mat = Materializer::new();

    let bad_rel = temp.path().join("bad-rel");
    fs::create_dir_all(bad_rel.join("sub")).unwrap();
    std::os::unix::fs::symlink("../../outside", bad_rel.join("sub/escape")).unwrap();
    let dst_rel = temp.path().join("dst-rel");
    assert!(matches!(
        mat.materialize(&bad_rel, &dst_rel, Mode::Shared)
            .unwrap_err(),
        FsError::UnsafeSymlink { .. }
    ));
    assert!(!dst_rel.exists());

    let bad_abs = temp.path().join("bad-abs");
    fs::create_dir_all(&bad_abs).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", bad_abs.join("abs")).unwrap();
    let dst_abs = temp.path().join("dst-abs");
    assert!(matches!(
        mat.materialize(&bad_abs, &dst_abs, Mode::Mutable)
            .unwrap_err(),
        FsError::UnsafeSymlink { .. }
    ));
    assert!(!dst_abs.exists());

    let chained = temp.path().join("chained");
    fs::create_dir_all(chained.join("sub")).unwrap();
    std::os::unix::fs::symlink("..", chained.join("sub/back")).unwrap();
    std::os::unix::fs::symlink("sub/back/..", chained.join("escape")).unwrap();
    let dst_chained = temp.path().join("dst-chained");
    assert!(matches!(
        mat.materialize(&chained, &dst_chained, Mode::Shared)
            .unwrap_err(),
        FsError::UnsafeSymlink { .. }
    ));
    assert!(!dst_chained.exists());

    let dangling = temp.path().join("dangling");
    fs::create_dir_all(&dangling).unwrap();
    std::os::unix::fs::symlink("missing.js", dangling.join("link")).unwrap();
    let dst_dangling = temp.path().join("dst-dangling");
    assert!(matches!(
        mat.materialize(&dangling, &dst_dangling, Mode::Mutable)
            .unwrap_err(),
        FsError::UnsafeSymlink { .. }
    ));
    assert!(!dst_dangling.exists());
}

#[test]
fn materialize_rejects_destination_inside_source() {
    let temp = TempDir::new().unwrap();
    let src = temp.path().join("pkg");
    create_sample_package(&src, "self-nesting");
    let mat = Materializer::new();

    let err = mat
        .materialize(&src, &src.join("lib/copy"), Mode::Mutable)
        .unwrap_err();
    assert!(matches!(err, FsError::InvalidDestination { .. }), "{err}");
    assert!(!src.join("lib/copy").exists());

    #[cfg(unix)]
    {
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&src, &alias).unwrap();
        let err = mat
            .materialize(&src, &alias.join("copy"), Mode::Mutable)
            .unwrap_err();
        assert!(matches!(err, FsError::InvalidDestination { .. }), "{err}");
        assert!(!src.join("copy").exists());
    }
}

#[cfg(unix)]
fn sample_npm_modes(root: Umask, contents: Umask) -> [u32; 5] {
    [
        root.dir_mode(),
        contents.dir_mode(),
        contents.file_mode(0),
        contents.file_mode(0o111),
        contents.file_mode(0o100),
    ]
}

#[cfg(unix)]
fn sample_modes(dir: &Path) -> [u32; 5] {
    [
        mode_bits(dir),
        mode_bits(&dir.join("lib/nested")),
        mode_bits(&dir.join("package.json")),
        mode_bits(&dir.join("bin/cli.js")),
        mode_bits(&dir.join("bin/owner.sh")),
    ]
}

#[cfg(unix)]
#[test]
fn private_files_keep_the_mtimes_of_the_store_entry() {
    use std::{
        os::unix::fs::MetadataExt as _,
        time::{Duration, SystemTime},
    };

    let temp = TempDir::new().unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let entry = ingest_read_only_sample_entry(&store_root, "timed", 0x67);
    let files = ["package.json", "lib/nested/data.bin", "lib/empty.txt"];
    let time = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
    for file in files {
        let file = fs::File::open(entry.path().join(file)).unwrap();
        file.set_modified(time).unwrap();
    }

    let umask = Umask::new(0o022);
    let mat = Materializer::with_umask(umask);
    let private = temp.path().join("private");
    mat.materialize_entry(&entry, &private, Mode::Mutable, Umask::default())
        .unwrap();

    let dev = sys::device_id(&fs::metadata(&store_root).unwrap());
    let walk = |name: &str, mode, strategy| {
        let dst = temp.path().join(name);
        let pair = DevicePair {
            src_dev: dev,
            dst_dev: dev,
        };
        let masks = Masks {
            root: umask,
            contents: umask,
        };
        mat.materialize_by_walk(
            entry.path(),
            &dst,
            mode,
            pair,
            strategy,
            masks,
            Source::ReadOnlyEntry,
        )
        .unwrap();
        dst
    };
    let copied = walk("copied", Mode::Mutable, WalkStrategy::Copy);
    let isolated = walk("isolated", Mode::Shared, WalkStrategy::TryHardlink);
    for file in files {
        mat.isolate_hardlinked_file(&isolated.join(file), umask)
            .unwrap();
    }

    for dir in [private, copied, isolated] {
        for file in files {
            let path = dir.join(file);
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(meta.modified().unwrap(), time, "{}", path.display());
            assert_eq!(meta.nlink(), 1, "{}", path.display());
            assert_eq!(mode_bits(&path), 0o644, "{}", path.display());
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn clone_skips_the_walk_only_for_writable_entries_under_umask_022() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = TempDir::new().unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let writable = ingest_writable_sample_entry(&store_root, "writable", 0x63);
    let read_only = ingest_read_only_sample_entry(&store_root, "read-only", 0x64);
    let masks = |root: u32, contents: u32| Masks {
        root: Umask::new(root),
        contents: Umask::new(contents),
    };
    let skips = |source: Source, path: &Path, m: Masks| {
        source == Source::WritableEntry && clone_has_npm_modes(path, m)
    };

    assert!(skips(
        Source::WritableEntry,
        writable.path(),
        masks(0o022, 0o022)
    ));
    for (root, contents) in [
        (0o022, 0o027),
        (0o027, 0o027),
        (0o002, 0o002),
        (0o022, 0o222),
    ] {
        assert!(!skips(
            Source::WritableEntry,
            writable.path(),
            masks(root, contents)
        ));
    }
    assert!(!skips(
        Source::ReadOnlyEntry,
        read_only.path(),
        masks(0o022, 0o022)
    ));
    assert!(!skips(Source::Tree, writable.path(), masks(0o022, 0o022)));

    fs::set_permissions(read_only.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!skips(
        Source::ReadOnlyEntry,
        read_only.path(),
        masks(0o022, 0o022)
    ));
    fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o555)).unwrap();
    assert!(!skips(
        Source::WritableEntry,
        writable.path(),
        masks(0o022, 0o022)
    ));
    fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(read_only.path(), fs::Permissions::from_mode(0o555)).unwrap();

    fs::set_permissions(
        writable.path().join("package.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    fs::set_permissions(
        writable.path().join("lib/nested/data.bin"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    assert!(!skips(
        Source::WritableEntry,
        writable.path(),
        masks(0o022, 0o022)
    ));
    let restored_dst = temp.path().join("restored-out");
    Materializer::with_umask(Umask::new(0o022))
        .materialize_entry(&writable, &restored_dst, Mode::Shared, Umask::new(0))
        .unwrap();
    assert_eq!(mode_bits(&restored_dst), 0o755);
    assert_eq!(mode_bits(&restored_dst.join("package.json")), 0o644);
    assert_eq!(mode_bits(&restored_dst.join("lib/nested/data.bin")), 0o644);
    fs::set_permissions(
        writable.path().join("package.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::set_permissions(
        writable.path().join("lib/nested/data.bin"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn raw_path_materialize_always_normalizes_modes_and_validates_symlinks() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = TempDir::new().unwrap();
    let src = temp.path().join("raw-pkg");
    fs::create_dir_all(src.join("lib")).unwrap();
    fs::write(
        src.join("package.json"),
        r#"{"name":"raw","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(src.join("lib/data.txt"), "hello").unwrap();
    fs::write(src.join("lib/world-writable.txt"), "needs-norm").unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(src.join("package.json"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(src.join("lib/data.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(
        src.join("lib/world-writable.txt"),
        fs::Permissions::from_mode(0o666),
    )
    .unwrap();

    let mat = Materializer::with_umask(Umask::new(0o022));
    let dst = temp.path().join("out");
    mat.materialize(&src, &dst, Mode::Mutable).unwrap();
    assert_eq!(mode_bits(&dst), 0o755);
    assert_eq!(mode_bits(&dst.join("package.json")), 0o644);
    assert_eq!(mode_bits(&dst.join("lib/data.txt")), 0o644);
    assert_eq!(mode_bits(&dst.join("lib/world-writable.txt")), 0o644);

    let evil = temp.path().join("evil-pkg");
    fs::create_dir_all(&evil).unwrap();
    fs::write(
        evil.join("package.json"),
        r#"{"name":"evil","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(evil.join("package.json"), fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink("../../outside", evil.join("escape")).unwrap();

    let evil_dst = temp.path().join("evil-out");
    let err = mat
        .materialize(&evil, &evil_dst, Mode::Mutable)
        .unwrap_err();
    assert!(matches!(err, FsError::UnsafeSymlink { .. }), "{err:?}");
    assert!(!evil_dst.exists());
}

#[cfg(unix)]
#[test]
fn walk_never_hardlinks_a_writable_entry() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let temp = TempDir::new().unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let writable = ingest_writable_sample_entry(&store_root, "writable", 0x65);
    let read_only = ingest_read_only_sample_entry(&store_root, "read-only", 0x66);
    let parent = temp.path().join("node_modules");
    fs::create_dir_all(&parent).unwrap();

    let umask = Umask::new(0o022);
    let masks = Masks {
        root: umask,
        contents: umask,
    };
    let mat = Materializer::with_umask(umask);
    let dev = sys::device_id(&fs::metadata(&store_root).unwrap());
    let pair = DevicePair {
        src_dev: dev,
        dst_dev: dev,
    };
    for root_mode in [0o755, 0o555] {
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(root_mode)).unwrap();
        for strategy in [WalkStrategy::TryHardlink, WalkStrategy::Hardlink] {
            let dst = parent.join(format!("writable-{root_mode:o}-{strategy:?}"));
            let backend = mat
                .materialize_by_walk(
                    writable.path(),
                    &dst,
                    Mode::Shared,
                    pair,
                    strategy,
                    masks,
                    Source::WritableEntry,
                )
                .unwrap();
            assert_eq!(backend, Backend::Copy, "{root_mode:o} {strategy:?}");
            for file in ["package.json", "lib/nested/data.bin", "bin/cli.js"] {
                assert_eq!(fs::metadata(dst.join(file)).unwrap().nlink(), 1, "{file}");
                assert_eq!(
                    fs::metadata(writable.path().join(file)).unwrap().nlink(),
                    1,
                    "{file}"
                );
            }
            assert_eq!(
                sample_modes(&dst),
                sample_npm_modes(umask, umask),
                "{root_mode:o} {strategy:?}"
            );
        }
    }
    fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o755)).unwrap();

    let dst = parent.join("read-only");
    let backend = mat
        .materialize_by_walk(
            read_only.path(),
            &dst,
            Mode::Shared,
            pair,
            WalkStrategy::TryHardlink,
            masks,
            Source::ReadOnlyEntry,
        )
        .unwrap();
    assert_eq!(backend, Backend::Hardlink);
    assert_eq!(fs::metadata(dst.join("package.json")).unwrap().nlink(), 2);
}

#[cfg(unix)]
#[test]
fn walk_leaves_emptied_files_uncopied_and_keeps_symlinks_to_them() {
    let temp = TempDir::new().unwrap();
    let src = temp.path().join("src");
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(src.join("bin/tool"), "linked").unwrap();
    fs::write(src.join("tool"), "own").unwrap();
    std::os::unix::fs::symlink("bin/tool", src.join("alias")).unwrap();
    let dst = temp.path().join("dst");
    let dev = sys::device_id(&fs::metadata(&src).unwrap());
    let masks = Masks {
        root: Umask::new(0o022),
        contents: Umask::new(0o022),
    };

    Materializer::new()
        .materialize_by_walk(
            &src,
            &dst,
            Mode::Mutable,
            DevicePair {
                src_dev: dev,
                dst_dev: dev,
            },
            WalkStrategy::Copy,
            masks,
            Source::TreeEmptying(&BTreeSet::from([PathBuf::from("bin/tool")])),
        )
        .unwrap();

    assert_eq!(fs::read(dst.join("bin/tool")).unwrap(), b"");
    assert_eq!(fs::read(dst.join("tool")).unwrap(), b"own");
    assert_eq!(
        fs::read_link(dst.join("alias")).unwrap(),
        Path::new("bin/tool")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_copy_that_stops_early_is_finished_or_fails() {
    use rustix::io::Errno;

    use crate::materializer::copy_with_one_call;

    type Call = Box<dyn FnOnce(&fs::File, &fs::File, u64) -> io::Result<u64>>;
    let real = |limit: u64| -> Call {
        Box::new(move |src, dst, len| sys::linux::copy_file_range(src, dst, len.min(limit)))
    };
    let failing = |errno: Errno| -> Call { Box::new(move |_, _, _| Err(errno.into())) };

    let temp = TempDir::new().unwrap();
    let contents: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
    let src = temp.path().join("src");
    fs::write(&src, &contents).unwrap();
    let dst = temp.path().join("dst");
    let len = contents.len() as u64;
    let copy = |len: u64, call: Call| {
        let mut from = fs::File::open(&src).unwrap();
        let mut to = fs::File::create(&dst).unwrap();
        copy_with_one_call(&mut from, &mut to, len, call)
    };

    for (case, call) in [
        ("whole", real(u64::MAX)),
        ("stops after a part", real(40_000)),
        ("copies nothing", real(0)),
        ("EINTR", failing(Errno::INTR)),
        ("EXDEV", failing(Errno::XDEV)),
        ("EINVAL", failing(Errno::INVAL)),
        ("ENOSYS", failing(Errno::NOSYS)),
        ("EOPNOTSUPP", failing(Errno::OPNOTSUPP)),
        ("EPERM", failing(Errno::PERM)),
        ("EOVERFLOW", failing(Errno::OVERFLOW)),
    ] {
        copy(len, call).unwrap_or_else(|err| panic!("{case}: {err}"));
        assert!(fs::read(&dst).unwrap() == contents, "{case}");
    }

    let full_disk = copy(len, failing(Errno::NOSPC)).unwrap_err();
    assert_eq!(full_disk.raw_os_error(), Some(Errno::NOSPC.raw_os_error()));

    for limit in [u64::MAX, 40_000] {
        let shorter = copy(len + 1, real(limit)).unwrap_err();
        assert_eq!(shorter.kind(), io::ErrorKind::UnexpectedEof, "{limit}");
    }

    copy(0, Box::new(|_, _, _| panic!("an empty file needs no call"))).unwrap();
}
