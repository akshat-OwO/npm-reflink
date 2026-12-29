#[cfg(target_os = "linux")]
mod copied_ahead;
mod fs_matrix;
mod materialize;
#[cfg(unix)]
mod own_files;
#[cfg(unix)]
mod own_files_stopped;
#[cfg(unix)]
mod umask;

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use npm_reflink_core::{
    store::{EntryKind, Integrity, Store, StoreEntry, TreeCopier},
    umask::Umask,
};
use npm_reflink_testing::TempDir;

use super::*;

const TEST_ROOT_ENV: &str = "NPM_REFLINK_TEST_ROOT";
const TEST_EXPECT_ENV: &str = "NPM_REFLINK_TEST_EXPECT";
const TEST_XDEV_ROOT_ENV: &str = "NPM_REFLINK_TEST_XDEV_ROOT";

fn sample_integrity(seed: u8) -> Integrity {
    let mut bytes = [0u8; 64];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = seed.wrapping_add(i as u8);
    }
    Integrity::from_sha512_bytes(bytes)
}

fn create_sample_package(root: &Path, name: &str) {
    fs::create_dir_all(root.join("lib/nested")).unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("package.json"),
        format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
    )
    .unwrap();
    fs::write(root.join("lib/index.js"), "module.exports = 42;\n").unwrap();
    let payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("lib/nested/data.bin"), payload).unwrap();
    fs::write(root.join("lib/empty.txt"), "").unwrap();

    let bin_path = root.join("bin/cli.js");
    fs::write(&bin_path, "#!/usr/bin/env node\nconsole.log('hi');\n").unwrap();
    let owner_exec = root.join("bin/owner.sh");
    fs::write(&owner_exec, "#!/bin/sh\n").unwrap();
    let later_exec = root.join("lib/run.sh");
    fs::write(&later_exec, "#!/bin/sh\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&later_exec, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&owner_exec, fs::Permissions::from_mode(0o744)).unwrap();
        std::os::unix::fs::symlink("../lib/index.js", root.join("bin/link-index.js")).unwrap();
    }
}

fn ingest_sample_entry(store_root: &Path, name: &str, seed: u8) -> (Store, StoreEntry) {
    ingest_sample_entry_into(open_store(store_root), name, seed)
}

fn ingest_read_only_sample_entry(store_root: &Path, name: &str, seed: u8) -> StoreEntry {
    let entry = ingest_sample_entry_into(Store::new(store_root), name, seed).1;
    assert_eq!(entry.kind(), EntryKind::ReadOnly);
    entry
}

struct WritableEntries(Materializer);

impl TreeCopier for WritableEntries {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        self.0.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

fn ingest_writable_sample_entry(store_root: &Path, name: &str, seed: u8) -> StoreEntry {
    let store = Store::with_copier(store_root, WritableEntries(Materializer::new()));
    let entry = ingest_sample_entry_into(store, name, seed).1;
    assert_eq!(entry.kind(), EntryKind::Writable);
    entry
}

fn ingest_sample_entry_into(store: Store, name: &str, seed: u8) -> (Store, StoreEntry) {
    let src_holder = TempDir::new_in(store.root().parent().unwrap()).unwrap();
    let src_dir = src_holder.path().join("pkg");
    create_sample_package(&src_dir, name);
    let integrity = sample_integrity(seed);
    let entry = store.ingest_dir(&integrity, &src_dir).unwrap();
    (store, entry)
}

fn assert_trees_equal(src: &Path, dst: &Path) {
    let mut src_entries: Vec<_> = fs::read_dir(src)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let mut dst_entries: Vec<_> = fs::read_dir(dst)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    src_entries.sort();
    dst_entries.sort();
    assert_eq!(
        src_entries, dst_entries,
        "directory entries differ at {dst:?}"
    );

    for name in src_entries {
        let s = src.join(&name);
        let d = dst.join(&name);
        let s_meta = fs::symlink_metadata(&s).unwrap();
        let d_meta = fs::symlink_metadata(&d).unwrap();
        assert_eq!(
            s_meta.file_type(),
            d_meta.file_type(),
            "type mismatch at {d:?}"
        );

        if s_meta.file_type().is_dir() {
            assert_trees_equal(&s, &d);
        } else if s_meta.file_type().is_file() {
            assert_eq!(
                fs::read(&s).unwrap(),
                fs::read(&d).unwrap(),
                "content mismatch at {d:?}"
            );
        } else if s_meta.file_type().is_symlink() {
            assert_eq!(
                fs::read_link(&s).unwrap(),
                fs::read_link(&d).unwrap(),
                "symlink target mismatch at {d:?}"
            );
        }
    }
}

#[cfg(unix)]
fn mode_bits(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn verify_materialization_suite(work_root: &Path, expected_fs: Option<Backend>) {
    let sandbox = TempDir::new_in(work_root).unwrap();
    let store_root = sandbox.path().join("store");
    let work_dir = sandbox.path().join("project");
    fs::create_dir_all(&store_root).unwrap();
    fs::create_dir_all(&work_dir).unwrap();

    let materializer = Materializer::new();
    let caps = materializer.probe(&store_root, &work_dir).unwrap();
    assert!(caps.same_device);

    if let Some(expect) = expected_fs {
        let expected_shared = match expect {
            Backend::Clonefile => Backend::Clonefile,
            Backend::Reflink | Backend::Hardlink => Backend::Hardlink,
            Backend::Copy => Backend::Copy,
        };
        assert_eq!(
            caps.shared_backend, expected_shared,
            "probe shared_backend mismatch"
        );
        let expected_mutable = match expect {
            Backend::Clonefile => Backend::Clonefile,
            Backend::Reflink => Backend::Reflink,
            Backend::Hardlink | Backend::Copy => Backend::Copy,
        };
        assert_eq!(
            caps.mutable_backend, expected_mutable,
            "probe mutable_backend mismatch"
        );
        assert_eq!(
            caps.clone_supported,
            matches!(expect, Backend::Clonefile | Backend::Reflink)
        );
        assert_eq!(
            caps.hardlink_supported,
            matches!(
                expect,
                Backend::Clonefile | Backend::Reflink | Backend::Hardlink
            )
        );
        if !caps.clone_supported {
            assert!(
                caps.fallback_reason.is_some(),
                "expected recorded fallback_reason on non-CoW filesystem"
            );
        }
    }

    let entry = ingest_read_only_sample_entry(&store_root, "matrix-pkg", 0x11);

    let umask = Umask::new(0o002);
    let fresh_mat = Materializer::with_umask(umask);
    let shared_dst = work_dir.join("node_modules/matrix-pkg-shared");
    fs::create_dir_all(shared_dst.parent().unwrap()).unwrap();
    let shared_backend = fresh_mat
        .materialize(entry.path(), &shared_dst, Mode::Shared)
        .unwrap();
    if let Some(expect) = expected_fs {
        let expected_shared = match expect {
            Backend::Clonefile => Backend::Clonefile,
            Backend::Reflink | Backend::Hardlink => Backend::Hardlink,
            Backend::Copy => Backend::Copy,
        };
        assert_eq!(shared_backend, expected_shared, "Shared backend mismatch");
    }
    assert_trees_equal(entry.path(), &shared_dst);

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        assert_ne!(mode_bits(&shared_dst.join("bin/cli.js")) & 0o111, 0);
        assert_eq!(mode_bits(&shared_dst.join("package.json")) & 0o111, 0);

        let link = shared_dst.join("bin/link-index.js");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(&link).unwrap(),
            PathBuf::from("../lib/index.js")
        );

        if shared_backend == Backend::Hardlink {
            let store_file_meta = fs::symlink_metadata(entry.path().join("package.json")).unwrap();
            let dst_file_meta = fs::symlink_metadata(shared_dst.join("package.json")).unwrap();
            assert_eq!(
                store_file_meta.ino(),
                dst_file_meta.ino(),
                "Shared hardlink must share inode with Store Entry"
            );
            assert!(dst_file_meta.nlink() >= 2);
            assert_eq!(
                mode_bits(&shared_dst.join("package.json")) & 0o222,
                0,
                "Shared hardlink must point to read-only store file"
            );
            assert_eq!(
                mode_bits(&shared_dst.join("bin/cli.js")) & 0o222,
                0,
                "Shared executable hardlink must remain read-only"
            );
        }
    }

    let shared_dst_2 = work_dir.join("node_modules/matrix-pkg-shared-2");
    let shared_backend_2 = fresh_mat
        .materialize(entry.path(), &shared_dst_2, Mode::Shared)
        .unwrap();
    assert_eq!(shared_backend_2, shared_backend);

    #[cfg(unix)]
    {
        for dir in ["", "lib", "lib/nested", "bin"] {
            assert_eq!(mode_bits(&shared_dst.join(dir)), 0o775, "dir `{dir}`");
        }
        let (file_mode, exec_mode, owner_exec_mode) = if shared_backend == Backend::Hardlink {
            (0o444, 0o555, 0o544)
        } else {
            (0o664, 0o775, 0o764)
        };
        assert_eq!(mode_bits(&shared_dst.join("package.json")), file_mode);
        assert_eq!(mode_bits(&shared_dst.join("lib/empty.txt")), file_mode);
        assert_eq!(mode_bits(&shared_dst.join("bin/cli.js")), exec_mode);
        assert_eq!(mode_bits(&shared_dst.join("bin/owner.sh")), owner_exec_mode);
    }
    fs::remove_dir_all(&shared_dst_2).expect("Shared materialization must be removable");
    assert!(entry.path().join("package.json").exists());

    let mutable_dst = work_dir.join("node_modules/matrix-pkg-mutable");
    let mutable_backend = fresh_mat
        .materialize(entry.path(), &mutable_dst, Mode::Mutable)
        .unwrap();
    if let Some(expect) = expected_fs {
        let expected_mutable = match expect {
            Backend::Clonefile => Backend::Clonefile,
            Backend::Reflink => Backend::Reflink,
            Backend::Hardlink | Backend::Copy => Backend::Copy,
        };
        assert_eq!(
            mutable_backend, expected_mutable,
            "Mutable backend mismatch"
        );
    }
    assert_ne!(
        mutable_backend,
        Backend::Hardlink,
        "Mutable must never hardlink"
    );
    assert_trees_equal(entry.path(), &mutable_dst);

    #[cfg(unix)]
    {
        for dir in ["", "lib", "lib/nested", "bin"] {
            assert_eq!(mode_bits(&mutable_dst.join(dir)), 0o775, "dir `{dir}`");
        }
        assert_eq!(mode_bits(&mutable_dst.join("package.json")), 0o664);
        assert_eq!(mode_bits(&mutable_dst.join("lib/nested/data.bin")), 0o664);
        assert_eq!(mode_bits(&mutable_dst.join("bin/cli.js")), 0o775);
        assert_eq!(mode_bits(&mutable_dst.join("bin/owner.sh")), 0o764);

        assert_eq!(mode_bits(&entry.path().join("bin/cli.js")), 0o555);
        assert_eq!(mode_bits(&entry.path().join("bin/owner.sh")), 0o544);

        assert_eq!(mode_bits(entry.path()) & 0o222, 0);
        assert_eq!(mode_bits(&entry.path().join("package.json")) & 0o222, 0);
        assert_eq!(mode_bits(&entry.path().join("bin/cli.js")) & 0o222, 0);
    }

    let original_pkg = fs::read_to_string(entry.path().join("package.json")).unwrap();
    let original_bin = fs::read(entry.path().join("lib/nested/data.bin")).unwrap();
    fs::write(mutable_dst.join("package.json"), r#"{"mutated":true}"#).unwrap();
    fs::write(
        mutable_dst.join("lib/nested/data.bin"),
        b"overwritten-bytes",
    )
    .unwrap();
    fs::write(mutable_dst.join("lib/generated.js"), "// build output\n").unwrap();
    fs::remove_file(mutable_dst.join("lib/index.js")).unwrap();

    assert_eq!(
        fs::read_to_string(entry.path().join("package.json")).unwrap(),
        original_pkg,
        "mutating Mutable package changed Store Entry package.json!"
    );
    assert_eq!(
        fs::read(entry.path().join("lib/nested/data.bin")).unwrap(),
        original_bin,
        "mutating Mutable package changed Store Entry data.bin!"
    );
    assert!(!entry.path().join("lib/generated.js").exists());
    assert!(entry.path().join("lib/index.js").exists());

    let ingest_src = work_dir.join("ingest-src");
    create_sample_package(&ingest_src, "ingested-pkg");
    let ingest_store = open_store(&store_root);
    let ingested = ingest_store
        .ingest_dir(&sample_integrity(0x42), &ingest_src)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let src_ino = fs::symlink_metadata(ingest_src.join("package.json"))
            .unwrap()
            .ino();
        let entry_ino = fs::symlink_metadata(ingested.path().join("package.json"))
            .unwrap()
            .ino();
        assert_ne!(
            src_ino, entry_ino,
            "Ingestion must never hardlink Store Entry to mutable source"
        );
        assert_ne!(mode_bits(&ingest_src.join("package.json")) & 0o200, 0);
        let writable = ingested.kind() == EntryKind::Writable;
        assert_eq!(writable, cfg!(target_os = "macos") && caps.clone_supported);
        let (root, pkg, cli) = if writable {
            (0o755, 0o644, 0o755)
        } else {
            (0o555, 0o444, 0o555)
        };
        assert_eq!(mode_bits(ingested.path()), root);
        assert_eq!(mode_bits(&ingested.path().join("package.json")), pkg);
        assert_eq!(mode_bits(&ingested.path().join("bin/cli.js")), cli);
    }
    fs::write(ingest_src.join("package.json"), "modified-after-ingest").unwrap();
    assert_eq!(
        fs::read_to_string(ingested.path().join("package.json")).unwrap(),
        r#"{"name":"ingested-pkg","version":"1.0.0"}"#
    );
}

#[cfg(unix)]
#[test]
fn adopt_inherited_socket_duplicates_without_aliasing_the_source_fd() {
    use std::{
        io::{Read as _, Write as _},
        os::{fd::AsRawFd as _, unix::net::UnixStream},
    };

    let (mut peer, source) = UnixStream::pair().unwrap();
    let adopted = adopt_inherited_socket(source.as_raw_fd()).unwrap();
    assert_ne!(adopted.as_raw_fd(), source.as_raw_fd());
    drop(adopted);
    peer.write_all(b"still-open").unwrap();
    let mut buf = [0u8; 10];
    (&source).read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"still-open");
}
