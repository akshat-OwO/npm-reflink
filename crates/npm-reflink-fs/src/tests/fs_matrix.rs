use super::*;
#[cfg(target_os = "linux")]
use crate::materializer::CachedHardlink;

#[cfg(target_os = "linux")]
#[test]
fn fs_matrix_file_specific_reflink_failure_keeps_reflinks() {
    if env::var(TEST_EXPECT_ENV).ok().as_deref() != Some("reflink") {
        eprintln!("skipping: needs {TEST_EXPECT_ENV}=reflink");
        return;
    }
    let Ok(root) = env::var(TEST_ROOT_ENV) else {
        eprintln!("skipping: {TEST_ROOT_ENV} is unset");
        return;
    };
    let work = tempfile::Builder::new()
        .prefix("nocow-")
        .tempdir_in(root.trim())
        .unwrap();
    let src = work.path().join("src");
    fs::create_dir_all(src.join("0nocow")).unwrap();
    let chattr = std::process::Command::new("chattr")
        .arg("+C")
        .arg(src.join("0nocow"))
        .status();
    if !chattr.is_ok_and(|status| status.success()) {
        eprintln!("skipping: filesystem does not support chattr +C (not Btrfs)");
        return;
    }
    fs::write(src.join("a.js"), vec![b'a'; 8192]).unwrap();
    fs::write(src.join("0nocow/b.bin"), vec![b'b'; 8192]).unwrap();
    fs::write(src.join("z.js"), vec![b'z'; 8192]).unwrap();

    let mat = Materializer::new();
    let dst = work.path().join("dst");
    let backend = mat.materialize(&src, &dst, Mode::Mutable).unwrap();

    assert_eq!(backend, Backend::Copy, "mixed tree reports Copy");
    assert_trees_equal(&src, &dst);
    let pair = DevicePair {
        src_dev: sys::device_id(&fs::metadata(&src).unwrap()),
        dst_dev: sys::device_id(&fs::metadata(work.path()).unwrap()),
    };
    assert!(
        mat.fallback_reason(pair.src_dev, pair.dst_dev).is_none(),
        "a file-specific failure must not disable reflinks for the device pair"
    );

    let clean = work.path().join("clean");
    fs::create_dir_all(&clean).unwrap();
    fs::write(clean.join("c.js"), vec![b'c'; 8192]).unwrap();
    let clean_dst = work.path().join("clean-dst");
    assert_eq!(
        mat.materialize(&clean, &clean_dst, Mode::Mutable).unwrap(),
        Backend::Reflink
    );
}

#[test]
#[cfg(target_os = "macos")]
fn hiding_mask_clones_privately_then_moves_into_place() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = TempDir::new().unwrap();
    let store_root = sandbox.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let (_store, entry) = ingest_sample_entry(&store_root, "private-pkg", 0x33);
    let parent = sandbox.path().join("node_modules");
    fs::create_dir_all(&parent).unwrap();
    let dst = parent.join("private-pkg");

    let mat = Materializer::with_umask(Umask::new(0o002));
    let backend = mat
        .materialize_with_npm_umask(entry.path(), &dst, Mode::Shared, Umask::new(0o044))
        .unwrap();
    assert_eq!(backend, Backend::Clonefile);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode(&dst),
        0o775,
        "package root gets only the process umask"
    );
    assert_eq!(mode(&dst.join("package.json")), 0o620);
    assert_eq!(mode(&dst.join("lib")), 0o731);
    let names: Vec<_> = fs::read_dir(&parent)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        ["private-pkg"],
        "the private clone directory is gone"
    );

    let err = mat
        .materialize_with_npm_umask(entry.path(), &dst, Mode::Shared, Umask::new(0o044))
        .unwrap_err();
    assert!(matches!(err, FsError::DestinationExists { .. }), "{err:?}");
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
}

#[test]
#[cfg(unix)]
fn fs_matrix_masked_group_or_other_access_never_hardlinks() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let expected_fallback = match env::var(TEST_EXPECT_ENV).ok().as_deref() {
        Some("hardlink") => Backend::Copy,
        Some("reflink") => Backend::Reflink,
        _ => {
            eprintln!("skipping: needs {TEST_EXPECT_ENV}=hardlink or reflink");
            return;
        }
    };
    let Ok(root) = env::var(TEST_ROOT_ENV) else {
        eprintln!("skipping: {TEST_ROOT_ENV} is unset");
        return;
    };
    let work = tempfile::Builder::new()
        .prefix("masked-")
        .tempdir_in(root.trim())
        .unwrap();
    let src = work.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("index.js"), b"module.exports = 1;\n").unwrap();
    fs::write(src.join("run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(src.join("index.js"), fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o555)).unwrap();

    let mat = Materializer::with_umask(Umask::new(0o002));
    let dst = work.path().join("masked");
    let backend = mat
        .materialize_with_npm_umask(&src, &dst, Mode::Shared, Umask::new(0o044))
        .unwrap();
    assert_eq!(backend, expected_fallback);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dst.join("index.js")), 0o620);
    assert_eq!(mode(&dst.join("run.sh")), 0o731);
    assert_eq!(fs::metadata(src.join("index.js")).unwrap().nlink(), 1);

    let store_root = work.path().join("writable-store");
    fs::create_dir_all(&store_root).unwrap();
    let writable = ingest_writable_sample_entry(&store_root, "writable-shared", 0x67);
    let writable_dst = work.path().join("writable-out");
    let writable_backend = mat
        .materialize_entry(&writable, &writable_dst, Mode::Shared, Umask::new(0))
        .unwrap();
    assert_eq!(writable_backend, expected_fallback);
    assert_eq!(
        fs::metadata(writable.path().join("package.json"))
            .unwrap()
            .nlink(),
        1
    );

    let linked = work.path().join("linked");
    assert_eq!(
        mat.materialize(&src, &linked, Mode::Shared).unwrap(),
        Backend::Hardlink
    );
    assert_eq!(fs::metadata(src.join("index.js")).unwrap().nlink(), 2);
}

#[cfg(target_os = "linux")]
#[test]
fn fs_matrix_btrfs_cross_subvolume_nocow_probe_keeps_reflinks() {
    if env::var(TEST_EXPECT_ENV).ok().as_deref() != Some("reflink") {
        eprintln!("skipping: needs {TEST_EXPECT_ENV}=reflink");
        return;
    }
    let Ok(root) = env::var(TEST_ROOT_ENV) else {
        eprintln!("skipping: {TEST_ROOT_ENV} is unset");
        return;
    };
    let work = tempfile::Builder::new()
        .prefix("subvol-nocow-")
        .tempdir_in(root.trim())
        .unwrap();
    let sub_a = work.path().join("sub-a");
    let sub_b = work.path().join("sub-b");

    let mk_subvol = |p: &Path| {
        std::process::Command::new("btrfs")
            .args(["subvolume", "create"])
            .arg(p)
            .output()
            .is_ok_and(|out| out.status.success())
    };
    if !mk_subvol(&sub_a) || !mk_subvol(&sub_b) {
        eprintln!("skipping: btrfs subvolume create unavailable (not Btrfs)");
        return;
    }
    struct SubvolCleanup(PathBuf, PathBuf);
    impl Drop for SubvolCleanup {
        fn drop(&mut self) {
            for p in [&self.0, &self.1] {
                let _ = npm_reflink_testing::remove_tree(p);
                let _ = std::process::Command::new("btrfs")
                    .args(["subvolume", "delete"])
                    .arg(p)
                    .output();
            }
        }
    }
    let _cleanup = SubvolCleanup(sub_a.clone(), sub_b.clone());

    let src_dev = sys::device_id(&fs::metadata(&sub_a).unwrap());
    let dst_dev = sys::device_id(&fs::metadata(&sub_b).unwrap());
    assert_ne!(
        src_dev, dst_dev,
        "distinct Btrfs subvolumes must have distinct st_dev values"
    );

    let nocow_pkg = sub_a.join("nocow-pkg");
    fs::create_dir(&nocow_pkg).unwrap();
    let chattr = std::process::Command::new("chattr")
        .arg("+C")
        .arg(&nocow_pkg)
        .status();
    if !chattr.is_ok_and(|status| status.success()) {
        eprintln!("skipping: chattr +C unavailable");
        return;
    }
    fs::write(nocow_pkg.join("package.json"), vec![b'x'; 8192]).unwrap();

    let mat = Materializer::new();
    mat.prepare_pair(&nocow_pkg, &sub_b, false);
    assert!(
        mat.fallback_reason(src_dev, dst_dev).is_none(),
        "cross-subvolume EINVAL from a NOCOW probe file must not disable reflinks for the pair"
    );

    let nocow_dst = sub_b.join("nocow-out");
    assert_eq!(
        mat.materialize(&nocow_pkg, &nocow_dst, Mode::Mutable)
            .unwrap(),
        Backend::Copy
    );
    assert!(
        mat.fallback_reason(src_dev, dst_dev).is_none(),
        "cross-subvolume EINVAL during materialize must not disable reflinks for the pair"
    );

    let cow_pkg = sub_a.join("cow-pkg");
    fs::create_dir(&cow_pkg).unwrap();
    fs::write(cow_pkg.join("index.js"), vec![b'y'; 8192]).unwrap();
    let cow_dst = sub_b.join("cow-out");
    assert_eq!(
        mat.materialize(&cow_pkg, &cow_dst, Mode::Mutable).unwrap(),
        Backend::Reflink,
        "ordinary file across Btrfs subvolumes must still reflink"
    );
}

#[test]
fn fs_matrix_expected_backend() {
    let expect_raw = match env::var(TEST_EXPECT_ENV) {
        Ok(val) if !val.trim().is_empty() => val,
        _ => {
            eprintln!("skipping fs_matrix_expected_backend: {TEST_EXPECT_ENV} is unset");
            return;
        }
    };
    let expected: Backend = expect_raw.trim().parse().unwrap();

    let root_holder;
    let root_path = match env::var(TEST_ROOT_ENV) {
        Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
        _ => {
            root_holder = TempDir::new().unwrap();
            root_holder.path().to_path_buf()
        }
    };

    verify_materialization_suite(&root_path, Some(expected));
}

#[test]
fn fs_matrix_cross_device_exdev_falls_back_to_copy() {
    let xdev_root = match env::var(TEST_XDEV_ROOT_ENV) {
        Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
        _ => {
            eprintln!(
                "skipping fs_matrix_cross_device_exdev_falls_back_to_copy: {TEST_XDEV_ROOT_ENV} is unset"
            );
            return;
        }
    };

    let src_holder;
    let src_base = match env::var(TEST_ROOT_ENV) {
        Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
        _ => {
            src_holder = TempDir::new().unwrap();
            src_holder.path().to_path_buf()
        }
    };

    let src_sandbox = TempDir::new_in(&src_base).unwrap();
    let dst_sandbox = TempDir::new_in(&xdev_root).unwrap();

    let src_dev = sys::device_id(&fs::metadata(src_sandbox.path()).unwrap());
    let dst_dev = sys::device_id(&fs::metadata(dst_sandbox.path()).unwrap());
    assert_ne!(
        src_dev,
        dst_dev,
        "{TEST_XDEV_ROOT_ENV} (`{}`) must be on a different filesystem from `{}`",
        xdev_root.display(),
        src_base.display()
    );

    let store_root = src_sandbox.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let (_store, entry) = ingest_sample_entry(&store_root, "xdev-pkg", 0x77);

    let caps = probe(&store_root, dst_sandbox.path()).unwrap();
    assert!(!caps.same_device);
    assert!(!caps.clone_supported);
    assert!(!caps.hardlink_supported);
    assert_eq!(caps.shared_backend, Backend::Copy);
    assert_eq!(caps.mutable_backend, Backend::Copy);
    assert_eq!(
        caps.fallback_reason,
        Some(FallbackReason::CrossDevice { src_dev, dst_dev })
    );

    let prep_mat = Materializer::new();
    prep_mat.prepare_pair(entry.path(), dst_sandbox.path(), false);
    #[cfg(target_os = "linux")]
    {
        assert_eq!(
            prep_mat.fallback_reason(src_dev, dst_dev),
            Some(FallbackReason::CrossDevice { src_dev, dst_dev })
        );
        assert_eq!(
            prep_mat
                .get_cached(DevicePair { src_dev, dst_dev })
                .hardlink,
            CachedHardlink::Unsupported
        );
    }

    let mat = Materializer::new();
    let shared_dst = dst_sandbox.path().join("shared-pkg");
    let shared_backend = mat
        .materialize(entry.path(), &shared_dst, Mode::Shared)
        .unwrap();
    assert_eq!(shared_backend, Backend::Copy);
    assert_trees_equal(entry.path(), &shared_dst);
    assert_eq!(
        mat.fallback_reason(src_dev, dst_dev),
        Some(FallbackReason::CrossDevice { src_dev, dst_dev })
    );
    assert!(
        mat.cached_fallbacks()
            .contains_key(&DevicePair { src_dev, dst_dev })
    );

    let mutable_dst = dst_sandbox.path().join("mutable-pkg");
    let mutable_backend = mat
        .materialize(entry.path(), &mutable_dst, Mode::Mutable)
        .unwrap();
    assert_eq!(mutable_backend, Backend::Copy);
    assert_trees_equal(entry.path(), &mutable_dst);

    #[cfg(unix)]
    {
        assert_ne!(mode_bits(&mutable_dst) & 0o200, 0);
        assert_ne!(mode_bits(&mutable_dst.join("package.json")) & 0o200, 0);
        assert_ne!(mode_bits(&mutable_dst.join("bin/cli.js")) & 0o111, 0);
    }

    fs::write(mutable_dst.join("package.json"), "xdev-mutated").unwrap();
    assert_eq!(
        fs::read_to_string(entry.path().join("package.json")).unwrap(),
        r#"{"name":"xdev-pkg","version":"1.0.0"}"#
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_apfs_clonefile_shares_extents_and_cow_on_mutable_write() {
    let root_holder;
    let root_path = match env::var(TEST_ROOT_ENV) {
        Ok(val) if !val.trim().is_empty() => PathBuf::from(val),
        _ => {
            root_holder = TempDir::new().unwrap();
            root_holder.path().to_path_buf()
        }
    };

    let sandbox = TempDir::new_in(&root_path).unwrap();
    let store_root = sandbox.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    let (_store, entry) = ingest_sample_entry(&store_root, "apfs-cow-pkg", 0x99);

    let mat = Materializer::new();
    let dst = sandbox.path().join("cloned-mutable");
    let backend = mat.materialize(entry.path(), &dst, Mode::Mutable).unwrap();

    if env::var(TEST_EXPECT_ENV).ok().as_deref() == Some("clonefile") {
        assert_eq!(backend, Backend::Clonefile);
    } else if backend != Backend::Clonefile {
        eprintln!("skipping APFS extent check: tempdir backend was {backend}");
        return;
    }

    let src_bin = entry.path().join("lib/nested/data.bin");
    let dst_bin = dst.join("lib/nested/data.bin");
    let src_file = fs::File::open(&src_bin).unwrap();
    let dst_file = fs::File::open(&dst_bin).unwrap();
    let _ = src_file.sync_all();
    let _ = dst_file.sync_all();

    match (
        sys::macos::file_physical_offset(&src_file, 4096),
        sys::macos::file_physical_offset(&dst_file, 4096),
    ) {
        (Ok(src_off), Ok(dst_off_before)) if src_off > 0 && dst_off_before > 0 => {
            assert_eq!(
                src_off, dst_off_before,
                "APFS clonefile should share physical extents with zero extra data blocks"
            );

            drop(dst_file);
            {
                let mut mutable_file = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&dst_bin)
                    .unwrap();
                std::io::Write::write_all(&mut mutable_file, &vec![0xffu8; 128 * 1024]).unwrap();
                mutable_file.sync_all().unwrap();
            }

            let dst_file_after = fs::File::open(&dst_bin).unwrap();
            let dst_off_after = sys::macos::file_physical_offset(&dst_file_after, 4096).unwrap();
            assert_ne!(
                src_off, dst_off_after,
                "writing to Mutable APFS clone must allocate a new physical extent (CoW)"
            );
            assert_eq!(
                sys::macos::file_physical_offset(&src_file, 4096).unwrap(),
                src_off
            );
            eprintln!(
                "APFS F_LOG2PHYS_EXT verified: shared offset={src_off}, post-CoW offset={dst_off_after}"
            );
        }
        (src_res, dst_res) => {
            eprintln!(
                "APFS clonefile returned success (F_LOG2PHYS_EXT unavailable: src={src_res:?}, dst={dst_res:?})"
            );
        }
    }
}
