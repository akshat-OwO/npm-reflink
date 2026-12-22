use flate2::{Compression, write::GzEncoder};
use npm_reflink_testing::TempDir;

use super::*;

fn sha512_integrity(bytes: &[u8]) -> Integrity {
    let digest: [u8; 64] = Sha512::digest(bytes).into();
    Integrity::from_sha512_bytes(digest)
}

fn write_cacache_blob(cacache_dir: &Path, bytes: &[u8]) -> Integrity {
    let integrity = sha512_integrity(bytes);
    let path = content_path(cacache_dir, &integrity);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    integrity
}

#[test]
fn indexes_standard_packument_with_verified_slices() {
    let body = br#"{
            "_id": "demo",
            "name": "demo",
            "dist-tags": { "latest": "2.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "demo",
                    "version": "1.0.0",
                    "deprecated": "use 2.x",
                    "engines": { "node": ">=14" },
                    "dist": { "tarball": "https://example.test/demo-1.0.0.tgz" }
                },
                "2.0.0": {
                    "name": "demo",
                    "version": "2.0.0",
                    "deprecated": "",
                    "engines": { "node": ">=14" },
                    "dist": { "tarball": "https://example.test/demo-2.0.0.tgz" }
                }
            },
            "time": { "1.0.0": "2020-01-01T00:00:00.000Z", "2.0.0": "2024-01-01T00:00:00.000Z" },
            "readme": "hello \"world\" { not json }"
        }"#;

    let integrity = sha512_integrity(body);
    let index = build_from_bytes(integrity, body).unwrap();

    assert_eq!(index.v, PACKUMENT_INDEX_FORMAT_VERSION);
    assert_eq!(index.integrity, integrity.to_sri());
    assert_eq!(index.body_size, body.len() as u64);
    assert_eq!(
        index.keys,
        vec!["_id", "name", "dist-tags", "versions", "time", "readme"]
    );
    assert_eq!(index.name, Some(serde_json::json!("demo")));
    assert_eq!(
        index.dist_tags,
        Some(serde_json::json!({ "latest": "2.0.0" }))
    );
    assert_eq!(index.engines, vec![serde_json::json!({ "node": ">=14" })]);

    let versions = index.versions.as_ref().unwrap();
    assert_eq!(versions.len(), 2);

    assert_eq!(versions[0].key, "1.0.0");
    assert!(versions[0].deprecated);
    assert_eq!(versions[0].engines_idx, Some(0));
    assert_eq!(versions[0].alt_version, AltVersion::SameAsKey);
    let slice0 = &body[versions[0].start as usize..(versions[0].start + versions[0].len) as usize];
    let parsed0: Value = serde_json::from_slice(slice0).unwrap();
    assert_eq!(parsed0["version"], "1.0.0");
    assert_eq!(
        versions[0].blake3_b64,
        BASE64_STANDARD.encode(blake3::hash(slice0).as_bytes())
    );

    assert_eq!(versions[1].key, "2.0.0");
    assert!(!versions[1].deprecated);
    assert_eq!(versions[1].engines_idx, Some(0));

    assert_eq!(index.other.len(), 2);
    let readme_ref = &index.other["readme"];
    let readme_slice =
        &body[readme_ref.start as usize..(readme_ref.start + readme_ref.len) as usize];
    let readme: String = serde_json::from_slice(readme_slice).unwrap();
    assert_eq!(readme, "hello \"world\" { not json }");
}

#[cfg(unix)]
#[test]
fn packument_index_writes_owner_only_dirs_and_files() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("store");
    let v2_dir = store_root.join(STORE_VERSION_DIR);
    fs::create_dir_all(&v2_dir).unwrap();
    fs::set_permissions(&store_root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&v2_dir, fs::Permissions::from_mode(0o755)).unwrap();

    let cacache_dir = tmp.path().join("_cacache");
    let body = br#"{"name":"@private/secret","dist-tags":{"latest":"1.0.0"},"time":{"1.0.0":"2026-01-01T00:00:00.000Z"},"versions":{"1.0.0":{"name":"@private/secret","version":"1.0.0"}}}"#;
    let integrity = write_cacache_blob(&cacache_dir, body);
    fs::set_permissions(&cacache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        content_path(&cacache_dir, &integrity),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let store = PackumentIndexStore::new(&store_root);
    assert_eq!(
        store
            .build_from_cacache(&cacache_dir, &integrity, false)
            .unwrap(),
        BuildOutcome::Built
    );

    let index_path = store.index_path(&integrity);
    let shard_dir = index_path.parent().unwrap();
    let packument_dir = shard_dir.parent().unwrap();

    assert_eq!(
        fs::symlink_metadata(packument_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "v2/packument must be owner-only (0700)"
    );
    assert_eq!(
        fs::symlink_metadata(shard_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "packument shard dir must be owner-only (0700)"
    );
    assert_eq!(
        fs::symlink_metadata(&index_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "published packument index file must be owner-only (0600)"
    );

    fs::set_permissions(packument_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(shard_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        store
            .build_from_cacache(&cacache_dir, &integrity, true)
            .unwrap(),
        BuildOutcome::Built
    );
    assert_eq!(
        fs::symlink_metadata(&index_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "rebuilt packument index file must still be owner-only (0600)"
    );
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

#[test]
fn ingest_raw_packument_handles_corrupt_gzip_invalid_json_bad_encoding_and_races() {
    let tmp = TempDir::new().unwrap();
    let store = PackumentIndexStore::new(&tmp.path().join("store"));
    let cacache_dir = tmp.path().join("_cacache");

    let bad_gz = tmp.path().join("bad.gz");
    fs::write(&bad_gz, b"\x1f\x8b\x08\x00not-valid-gzip").unwrap();
    let err = store
        .ingest_raw_packument(&bad_gz, Some("gzip"), &cacache_dir, true)
        .unwrap_err();
    assert!(
        matches!(err, PackumentIndexError::Decompress { .. }),
        "{err}"
    );
    assert!(
        !bad_gz.exists(),
        "corrupt gzip source must still be deleted"
    );
    assert!(!store.dir().exists());

    let br_src = tmp.path().join("body.br");
    fs::write(&br_src, b"brotli-bytes").unwrap();
    let err = store
        .ingest_raw_packument(&br_src, Some("br"), &cacache_dir, true)
        .unwrap_err();
    assert!(
        matches!(err, PackumentIndexError::UnsupportedEncoding { ref encoding } if encoding == "br"),
        "{err}"
    );
    assert!(!br_src.exists());

    let html_src = tmp.path().join("error.html");
    let html = b"<html>gateway error</html>";
    fs::write(&html_src, html).unwrap();
    let out = store
        .ingest_raw_packument(&html_src, Some("identity"), &cacache_dir, true)
        .unwrap();
    assert!(!html_src.exists());
    assert!(!out.indexed);
    assert_eq!(fs::read(&out.body_path).unwrap(), html);
    assert!(!out.index_path.exists());

    let body = br#"{"name":"race-pkg","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"name":"race-pkg","version":"1.0.0"}}}"#;
    let expected = write_cacache_blob(&cacache_dir, body);
    let race_src = tmp.path().join("race.gz");
    fs::write(&race_src, gzip_bytes(body)).unwrap();
    let out = store
        .ingest_raw_packument(&race_src, Some("gzip"), &cacache_dir, true)
        .unwrap();
    assert_eq!(out.integrity, expected);
    assert!(out.indexed);
    assert!(out.index_path.is_file());
    assert!(!race_src.exists());
}

#[cfg(unix)]
#[test]
fn ingest_raw_packument_refuses_symlink_source() {
    let tmp = TempDir::new().unwrap();
    let store = PackumentIndexStore::new(&tmp.path().join("store"));
    let cacache_dir = tmp.path().join("_cacache");
    let real = tmp.path().join("real.json");
    let link = tmp.path().join("link.json");
    fs::write(&real, b"{}").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let err = store
        .ingest_raw_packument(&link, None, &cacache_dir, true)
        .unwrap_err();
    assert!(matches!(err, PackumentIndexError::Io { .. }), "{err}");
    assert!(real.is_file(), "target of refused symlink must stay intact");
    assert!(link.symlink_metadata().is_ok());
}
