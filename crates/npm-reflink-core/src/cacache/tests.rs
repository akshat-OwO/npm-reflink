use std::{collections::BTreeMap, io::Write as _};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_testing::TempDir;

use super::*;
use crate::store::STAGING_PREFIX;

pub(super) struct TestEnv {
    store_temp: TempDir,
    _cache_temp: TempDir,
    pub(super) store: Store,
    pub(super) bridge: CacacheBridge,
}

impl TestEnv {
    pub(super) fn new() -> Self {
        let store_temp = TempDir::new().unwrap();
        let _cache_temp = TempDir::new().unwrap();
        let store = Store::new(store_temp.path());
        let bridge = CacacheBridge::from_npm_cache(store.clone(), _cache_temp.path());
        Self {
            store_temp,
            _cache_temp,
            store,
            bridge,
        }
    }

    pub(super) fn put_blob(&self, bytes: &[u8]) -> Integrity {
        let digest: [u8; 64] = Sha512::digest(bytes).into();
        let integrity = Integrity::from_sha512_bytes(digest);
        self.put_blob_at(&integrity, bytes);
        integrity
    }

    fn put_blob_at(&self, integrity: &Integrity, bytes: &[u8]) {
        let path = self.bridge.content_path(integrity);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = make_writable_recursive(self.store_temp.path());
    }
}

pub(super) fn make_writable_recursive(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    #[cfg(unix)]
    if meta.is_dir() {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if ft.is_dir() {
                let _ = make_writable_recursive(&entry.path());
            } else if !ft.is_symlink() {
                let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    Ok(())
}

fn staging_leftovers(store: &Store) -> Vec<PathBuf> {
    [store.entries_dir(), store.writable_entries_dir()]
        .into_iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flat_map(|shards| shards.map(|shard| shard.unwrap().path()))
        .filter(|p| p.is_dir())
        .flat_map(|shard| fs::read_dir(shard).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(STAGING_PREFIX))
        })
        .collect()
}

pub(super) fn append_raw_tar_entry(
    tar_buf: &mut Vec<u8>,
    path: &str,
    entry_type: EntryType,
    mode: u32,
    linkname: Option<&str>,
    data: &[u8],
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    header.set_mtime(0);

    let raw = header.as_mut_bytes();
    let path_bytes = path.as_bytes();
    assert!(
        path_bytes.len() <= 100,
        "test helper supports paths <= 100 bytes"
    );
    raw[..100].fill(0);
    raw[..path_bytes.len()].copy_from_slice(path_bytes);

    if let Some(link) = linkname {
        let link_bytes = link.as_bytes();
        assert!(
            link_bytes.len() <= 100,
            "test helper supports linknames <= 100 bytes"
        );
        raw[157..257].fill(0);
        raw[157..157 + link_bytes.len()].copy_from_slice(link_bytes);
    }

    header.set_cksum();
    tar_buf.extend_from_slice(header.as_bytes());
    tar_buf.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    tar_buf.extend(std::iter::repeat_n(0u8, pad));
}

pub(super) fn finish_tar_gz(mut tar_buf: Vec<u8>) -> Vec<u8> {
    tar_buf.extend(std::iter::repeat_n(0u8, 1024));
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&tar_buf).unwrap();
    enc.finish().unwrap()
}

#[test]
fn index_bucket_paths_match_npm_and_sha1_blobs_bridge_by_sha512() {
    let cacache = Path::new("/c");
    assert_eq!(
        index_bucket_path(
            cacache,
            "make-fetch-happen:request-cache:https://registry.npmjs.org/@sindresorhus%2fis"
        ),
        Path::new("/c/index-v5/87/ed/a91c43e963e0893ad89ae3e9c18381a1b3fa8a8e9b4d796d92b63596e01e")
    );
    assert_eq!(
        index_bucket_path(
            cacache,
            "make-fetch-happen:request-cache:https://registry.npmjs.org/wrappy"
        ),
        Path::new("/c/index-v5/b0/05/26e07e6d729fc135bf35f3205b1119ba1cec7b23ab0618776b036f464683")
    );
    assert_eq!(
        sha1_content_path(cacache, &[0xb5; 20]),
        Path::new("/c/content-v2/sha1/b5/b5/b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5")
    );

    let fx = TestEnv::new();
    let mut tar = Vec::new();
    append_raw_tar_entry(
        &mut tar,
        "package/package.json",
        EntryType::Regular,
        0o644,
        None,
        br#"{"name":"a"}"#,
    );
    let bytes = finish_tar_gz(tar);
    let integrity = Integrity::from_sha512_bytes(Sha512::digest(&bytes).into());
    let sha1: [u8; 20] = Sha1::digest(&bytes).into();
    let alias = sha1_content_path(fx.bridge.cacache_dir(), &sha1);
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    fs::write(&alias, &bytes).unwrap();
    assert_eq!(
        fx.bridge.ensure(&integrity).unwrap(),
        BridgeOutcome::Missing
    );
    let aliases = BTreeMap::from([(integrity, alias.clone())]);
    let report = fx
        .bridge
        .ensure_all_with_aliases(&[integrity], &aliases)
        .unwrap();
    assert_eq!(report.bridged, vec![integrity]);
    assert!(fx.store.lookup(&integrity).is_some());

    let other = Integrity::from_sha512_bytes([3; 64]);
    assert_eq!(
        fx.bridge.ensure_with_alias(&other, Some(&alias)).unwrap(),
        BridgeOutcome::Missing
    );
    assert!(fx.store.lookup(&other).is_none());

    let fx = TestEnv::new();
    let primary = fx.bridge.content_path(&integrity);
    fs::create_dir_all(primary.parent().unwrap()).unwrap();
    fs::write(&primary, b"damaged").unwrap();
    let missing_alias = fx.bridge.cacache_dir().join("no-such-alias");
    assert!(matches!(
        fx.bridge
            .ensure_with_alias(&integrity, Some(&missing_alias)),
        Err(CacacheError::IntegrityMismatch { .. })
    ));
    assert!(matches!(
        fx.bridge.ensure(&integrity),
        Err(CacacheError::IntegrityMismatch { .. })
    ));
    let alias = sha1_content_path(fx.bridge.cacache_dir(), &sha1);
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    fs::write(&alias, &bytes).unwrap();
    assert!(matches!(
        fx.bridge
            .ensure_with_alias(&integrity, Some(&alias))
            .unwrap(),
        BridgeOutcome::Bridged(_)
    ));
    assert!(fx.store.lookup(&integrity).is_some());
}

#[test]
fn ensure_bridges_non_package_top_dir_modes_bins_and_gitignore() {
    let env = TestEnv::new();

    let mut tar_buf = Vec::new();
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/",
        EntryType::Directory,
        0o755,
        None,
        &[],
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/empty-dir/",
        EntryType::Directory,
        0o755,
        None,
        &[],
    );
    let pkg_json = br#"{"name":"demo","version":"1.0.0","bin":{"demo":"./bin/cli.js"}}"#;
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/package.json",
        EntryType::Regular,
        0o400,
        None,
        pkg_json,
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/bin/cli.js",
        EntryType::Regular,
        0o644,
        None,
        b"#!/usr/bin/env node\nconsole.log('ok');\n",
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/scripts/run.sh",
        EntryType::Regular,
        0o4700,
        None,
        b"#!/bin/sh\necho hi\n",
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "custom-root-v2/.gitignore",
        EntryType::Regular,
        0o644,
        None,
        b"dist/\n",
    );
    let tgz = finish_tar_gz(tar_buf);
    let integrity = env.put_blob(&tgz);

    let outcome = env.bridge.ensure(&integrity).unwrap();
    let BridgeOutcome::Bridged(entry) = outcome else {
        panic!("expected Bridged, got {outcome:?}");
    };

    assert_eq!(
        fs::read(entry.path().join("package.json")).unwrap(),
        pkg_json
    );
    assert_eq!(
        fs::read_to_string(entry.path().join(".npmignore")).unwrap(),
        "dist/\n"
    );
    assert!(!entry.path().join(".gitignore").exists());
    assert!(!entry.path().join("empty-dir").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: PathBuf| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(entry.path().to_path_buf()), 0o555);
        assert_eq!(mode(entry.path().join("package.json")), 0o444);
        assert_eq!(mode(entry.path().join(".npmignore")), 0o444);
        assert_eq!(mode(entry.path().join("bin")), 0o555);
        assert_eq!(mode(entry.path().join("bin/cli.js")), 0o444);
        assert_eq!(mode(entry.path().join("scripts/run.sh")), 0o544);
    }

    fs::remove_file(env.bridge.content_path(&integrity)).unwrap();
    assert_eq!(
        env.bridge.ensure(&integrity).unwrap(),
        BridgeOutcome::Hit(entry)
    );
    assert!(staging_leftovers(&env.store).is_empty());
}

#[test]
fn ensure_stream_publishes_nothing_for_a_tampered_or_truncated_stream() {
    let env = TestEnv::new();
    let mut tar_buf = Vec::new();
    append_raw_tar_entry(
        &mut tar_buf,
        "package/index.js",
        EntryType::Regular,
        0o644,
        None,
        b"legit",
    );
    let tgz = finish_tar_gz(tar_buf);
    let digest: [u8; 64] = Sha512::digest(&tgz).into();
    let integrity = Integrity::from_sha512_bytes(digest);

    let mut other_buf = Vec::new();
    append_raw_tar_entry(
        &mut other_buf,
        "package/index.js",
        EntryType::Regular,
        0o644,
        None,
        b"swapped",
    );
    let other = finish_tar_gz(other_buf);
    let err = env
        .bridge
        .ensure_stream(&integrity, other.as_slice(), Path::new("<test>"))
        .unwrap_err();
    assert!(
        matches!(err, CacacheError::IntegrityMismatch { .. }),
        "{err}"
    );
    let mut tampered = tgz.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(
        env.bridge
            .ensure_stream(&integrity, tampered.as_slice(), Path::new("<test>"))
            .is_err()
    );

    let truncated = &tgz[..tgz.len() / 2];
    assert!(
        env.bridge
            .ensure_stream(&integrity, truncated, Path::new("<test>"))
            .is_err()
    );
    assert!(
        env.bridge
            .ensure_stream(&integrity, &[][..], Path::new("<test>"))
            .is_err()
    );
    assert!(env.store.lookup(&integrity).is_none());
    assert!(staging_leftovers(&env.store).is_empty());
}

#[test]
fn rejects_absolute_paths_parent_traversal_and_windows_prefixes() {
    let env = TestEnv::new();
    let outside = env.store_temp.path().join("pwned.txt");

    let malicious_paths = [
        "/etc/passwd",
        "/package/evil.js",
        "\\Windows\\System32\\evil.dll",
        "//server/share/evil.js",
        "\\\\server\\share\\evil.js",
        "\\\\?\\C:\\evil.js",
        "//?/C:/evil.js",
        "C:\\evil.js",
        "C:/evil.js",
        "c:evil.js",
        "package/C:/evil.js",
        "package/c:evil.js",
        "../pwned.txt",
        "package/../../pwned.txt",
        "package/a/../b.js",
        "package\\..\\..\\pwned.txt",
    ];

    for bad_path in malicious_paths {
        for entry_type in [EntryType::Regular, EntryType::Directory] {
            let mut tar_buf = Vec::new();
            let data: &[u8] = if entry_type == EntryType::Regular {
                b"pwned"
            } else {
                &[]
            };
            append_raw_tar_entry(&mut tar_buf, bad_path, entry_type, 0o644, None, data);
            let integrity = env.put_blob(&finish_tar_gz(tar_buf));
            let err = env.bridge.ensure(&integrity).unwrap_err();
            assert!(
                matches!(err, CacacheError::PathTraversal { .. }),
                "expected PathTraversal for `{bad_path}` ({entry_type:?}), got: {err}"
            );
            assert!(env.store.lookup(&integrity).is_none());
            assert!(!outside.exists());
            assert!(staging_leftovers(&env.store).is_empty());
        }
    }
}

fn assert_no_links_in_tree(root: &Path) {
    fn walk(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let ft = entry.file_type().unwrap();
            assert!(
                !ft.is_symlink(),
                "unexpected symlink in Store Entry: {}",
                path.display()
            );
            if ft.is_dir() {
                walk(&path);
            } else if ft.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    let meta = fs::symlink_metadata(&path).unwrap();
                    assert_eq!(
                        meta.nlink(),
                        1,
                        "unexpected hardlink (nlink={}) in Store Entry: {}",
                        meta.nlink(),
                        path.display()
                    );
                }
            }
        }
    }
    walk(root);
}

#[test]
fn skips_all_symlinks_and_hardlinks_and_extracts_surrounding_files() {
    let env = TestEnv::new();

    let mut tar_buf = Vec::new();
    append_raw_tar_entry(
        &mut tar_buf,
        "package/before.js",
        EntryType::Regular,
        0o644,
        None,
        b"before\n",
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "package/real/ok.txt",
        EntryType::Regular,
        0o644,
        None,
        b"ok\n",
    );

    let symlinks = [
        ("package/escape-sym", "../outside"),
        ("package/sub/escape-sym", "../../outside"),
        ("../traversal-path-sym", "/etc/passwd"),
        ("/etc/abs-path-sym", "/etc/passwd"),
        ("package/abs-target-sym", "/etc/passwd"),
        ("package/win-sym", "C:\\Windows\\win.ini"),
        ("package/unc-sym", "\\\\server\\share\\file"),
        ("package/sub/back", ".."),
        ("package/chain-sym", "sub/back/.."),
        ("package/dangling-sym", "does-not-exist.js"),
        ("package/harmless-sym", "before.js"),
        ("package/dir-sym", "real"),
    ];
    for (path, target) in symlinks {
        append_raw_tar_entry(
            &mut tar_buf,
            path,
            EntryType::Symlink,
            0o777,
            Some(target),
            &[],
        );
    }

    let hardlinks = [
        ("package/hard-escape", "../../etc/passwd"),
        ("package/hard-escape2", "package/../../etc/passwd"),
        ("../traversal-path-hard", "package/before.js"),
        ("/etc/abs-path-hard", "package/before.js"),
        ("package/hard-abs", "/etc/passwd"),
        ("package/hard-win", "C:\\Windows\\win.ini"),
        ("package/hard-unc", "\\\\server\\share\\file"),
        ("package/hard-missing", "package/missing.js"),
        ("package/hard-harmless", "package/before.js"),
    ];
    for (path, target) in hardlinks {
        append_raw_tar_entry(
            &mut tar_buf,
            path,
            EntryType::Link,
            0o644,
            Some(target),
            &[],
        );
    }

    append_raw_tar_entry(
        &mut tar_buf,
        "package/after.js",
        EntryType::Regular,
        0o644,
        None,
        b"after\n",
    );

    let integrity = env.put_blob(&finish_tar_gz(tar_buf));
    let BridgeOutcome::Bridged(entry) = env.bridge.ensure(&integrity).unwrap() else {
        panic!("expected bridged");
    };

    assert_eq!(
        fs::read_to_string(entry.path().join("before.js")).unwrap(),
        "before\n"
    );
    assert_eq!(
        fs::read_to_string(entry.path().join("real/ok.txt")).unwrap(),
        "ok\n"
    );
    assert_eq!(
        fs::read_to_string(entry.path().join("after.js")).unwrap(),
        "after\n"
    );

    assert_eq!(
        list_relative_paths(entry.path()),
        vec![
            PathBuf::from("after.js"),
            PathBuf::from("before.js"),
            PathBuf::from("real"),
            PathBuf::from("real/ok.txt"),
        ]
    );
    assert_no_links_in_tree(entry.path());
    assert!(staging_leftovers(&env.store).is_empty());
}

#[cfg(unix)]
#[test]
fn ensure_rejects_fifo_without_blocking() {
    use std::process::Command;

    let env = TestEnv::new();
    let integrity = Integrity::from_sha512_bytes([0x5a; 64]);
    let fifo_path = env.bridge.content_path(&integrity);
    fs::create_dir_all(fifo_path.parent().unwrap()).unwrap();

    let status = Command::new("mkfifo").arg(&fifo_path).status().unwrap();
    assert!(
        status.success(),
        "mkfifo failed for {}",
        fifo_path.display()
    );

    let bridge = env.bridge.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(bridge.ensure(&integrity));
    });

    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("ensure hung on FIFO at cache content path");
    handle.join().unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, CacacheError::ReadContent { .. }),
        "expected ReadContent for FIFO content path, got: {err}"
    );
    assert!(env.store.lookup(&integrity).is_none());
    assert!(staging_leftovers(&env.store).is_empty());
}

fn list_relative_paths(root: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            out.push(path.strip_prefix(base).unwrap().to_path_buf());
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            }
        }
    }
    let mut paths = Vec::new();
    walk(root, root, &mut paths);
    paths.sort();
    paths
}

#[test]
fn rejects_gnu_long_name_traversal_and_verifies_stream_path() {
    let env = TestEnv::new();

    let long_bad_path = format!("package/{}/../../pwned.txt", "a".repeat(110));
    let mut tar_buf = Vec::new();
    append_raw_tar_entry(
        &mut tar_buf,
        "././@LongLink",
        EntryType::GNULongName,
        0o644,
        None,
        long_bad_path.as_bytes(),
    );
    append_raw_tar_entry(
        &mut tar_buf,
        "package/harmless-placeholder.txt",
        EntryType::Regular,
        0o644,
        None,
        b"pwned",
    );
    let integrity = env.put_blob(&finish_tar_gz(tar_buf));
    let err = env.bridge.ensure(&integrity).unwrap_err();
    assert!(matches!(err, CacacheError::PathTraversal { .. }), "{err}");
    assert!(env.store.lookup(&integrity).is_none());
    assert!(staging_leftovers(&env.store).is_empty());

    let mut ok_tar = Vec::new();
    append_raw_tar_entry(
        &mut ok_tar,
        "package/index.js",
        EntryType::Regular,
        0o644,
        None,
        b"streamed-ok\n",
    );
    let ok_tgz = finish_tar_gz(ok_tar);
    let ok_integrity = env.put_blob(&ok_tgz);
    let blob_path = env.bridge.content_path(&ok_integrity);
    let file = fs::File::open(&blob_path).unwrap();
    env.bridge
        .ensure_stream(&ok_integrity, file, &blob_path)
        .unwrap();
    let entry = env.store.lookup(&ok_integrity).unwrap();
    assert_eq!(
        fs::read_to_string(entry.path().join("index.js")).unwrap(),
        "streamed-ok\n"
    );

    let wrong_integrity = Integrity::from_sha512_bytes([0xaa; 64]);
    let file = fs::File::open(&blob_path).unwrap();
    let err = env
        .bridge
        .ensure_stream(&wrong_integrity, file, &blob_path)
        .unwrap_err();
    assert!(
        matches!(err, CacacheError::IntegrityMismatch { .. }),
        "{err}"
    );
    assert!(env.store.lookup(&wrong_integrity).is_none());
    assert!(staging_leftovers(&env.store).is_empty());
}

#[test]
fn handles_zero_padded_and_multi_member_gzip_and_rejects_trailing_garbage() {
    let env = TestEnv::new();
    let make_tar = |name: &str, body: &[u8]| {
        let mut tar_buf = Vec::new();
        append_raw_tar_entry(&mut tar_buf, name, EntryType::Regular, 0o644, None, body);
        tar_buf
    };
    let gzip_part = |data: &[u8]| {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    };

    let mut padded = finish_tar_gz(make_tar("package/index.js", b"padded\n"));
    padded.extend(std::iter::repeat_n(0u8, 1152));
    let padded_id = env.put_blob(&padded);
    let BridgeOutcome::Bridged(entry) = env.bridge.ensure(&padded_id).unwrap() else {
        panic!("expected zero-padded gzip tarball to bridge");
    };
    assert_eq!(
        fs::read_to_string(entry.path().join("index.js")).unwrap(),
        "padded\n"
    );

    let stream_padded_id = Integrity::from_sha512_bytes(Sha512::digest(&padded).into());
    let stream_env = TestEnv::new();
    let BridgeOutcome::Bridged(stream_entry) = stream_env
        .bridge
        .ensure_stream(&stream_padded_id, padded.as_slice(), Path::new("<test>"))
        .unwrap()
    else {
        panic!("expected zero-padded gzip stream to bridge");
    };
    assert_eq!(
        fs::read_to_string(stream_entry.path().join("index.js")).unwrap(),
        "padded\n"
    );

    let mut full_tar = make_tar("package/index.js", b"multi\n");
    full_tar.extend(std::iter::repeat_n(0u8, 1024));
    let split = 512;
    let mut multi = gzip_part(&full_tar[..split]);
    multi.extend(gzip_part(&full_tar[split..]));
    let multi_id = env.put_blob(&multi);
    let BridgeOutcome::Bridged(multi_entry) = env.bridge.ensure(&multi_id).unwrap() else {
        panic!("expected multi-member gzip tarball to bridge");
    };
    assert_eq!(
        fs::read_to_string(multi_entry.path().join("index.js")).unwrap(),
        "multi\n"
    );

    let base = finish_tar_gz(make_tar("package/index.js", b"bad\n"));
    for (case, suffix) in [
        ("non-zero byte", vec![0x01u8]),
        ("zero then non-zero", vec![0x00u8, 0x01u8]),
        ("truncated second header", vec![0x1f, 0x8b, 0x08]),
    ] {
        let mut blob = base.clone();
        blob.extend(suffix);
        let id = env.put_blob(&blob);
        let err = env.bridge.ensure(&id).unwrap_err();
        assert!(
            matches!(err, CacacheError::InvalidArchive { .. }),
            "case `{case}`: expected InvalidArchive, got {err}"
        );
        assert!(env.store.lookup(&id).is_none(), "case `{case}`");
        let stream_id = Integrity::from_sha512_bytes(Sha512::digest(&blob).into());
        let stream_err = stream_env
            .bridge
            .ensure_stream(&stream_id, blob.as_slice(), Path::new("<test>"))
            .unwrap_err();
        assert!(
            matches!(stream_err, CacacheError::InvalidArchive { .. }),
            "stream case `{case}`: expected InvalidArchive, got {stream_err}"
        );
        assert!(
            stream_env.store.lookup(&stream_id).is_none(),
            "stream case `{case}`"
        );
    }

    let mut large_padded = finish_tar_gz(make_tar("package/index.js", b"bigpad\n"));
    large_padded.extend(std::iter::repeat_n(0u8, 70 * 1024));
    let mut non_zero_late = large_padded.clone();
    non_zero_late.push(0x01);
    let late_id = env.put_blob(&non_zero_late);
    assert!(matches!(
        env.bridge.ensure(&late_id),
        Err(CacacheError::InvalidArchive { .. })
    ));
    let stream_late_id = Integrity::from_sha512_bytes(Sha512::digest(&non_zero_late).into());
    assert!(matches!(
        stream_env.bridge.ensure_stream(
            &stream_late_id,
            non_zero_late.as_slice(),
            Path::new("<test>")
        ),
        Err(CacacheError::InvalidArchive { .. })
    ));
    assert!(stream_env.store.lookup(&stream_late_id).is_none());
    let large_id = env.put_blob(&large_padded);
    assert!(matches!(
        env.bridge.ensure(&large_id),
        Ok(BridgeOutcome::Bridged(_))
    ));
    let stream_large_id = Integrity::from_sha512_bytes(Sha512::digest(&large_padded).into());
    let BridgeOutcome::Bridged(stream_large_entry) = stream_env
        .bridge
        .ensure_stream(
            &stream_large_id,
            large_padded.as_slice(),
            Path::new("<test>"),
        )
        .unwrap()
    else {
        panic!("expected large zero-padded gzip stream to bridge");
    };
    assert_eq!(
        fs::read_to_string(stream_large_entry.path().join("index.js")).unwrap(),
        "bigpad\n"
    );
    assert!(staging_leftovers(&env.store).is_empty());
    assert!(staging_leftovers(&stream_env.store).is_empty());
}
