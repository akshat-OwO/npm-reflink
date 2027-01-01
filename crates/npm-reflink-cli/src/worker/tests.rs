use std::{collections::BTreeMap, io, path::Path, sync::Mutex};

use npm_reflink_core::{
    extract::ExtractService,
    integrity_lookup::{IntegrityMemo, MemoKey, Sha1Digest},
    store::Integrity,
};
use npm_reflink_fs::Materializer;
use serde_json::{Value, json};

use super::{WorkerOptions, open_service};

fn handle_line(service: &ExtractService<Materializer>, line: &str, debug: bool) -> Value {
    let deferred = Mutex::new(BTreeMap::new());
    let extracted = Mutex::new(BTreeMap::new());
    super::handle_line(
        service,
        line,
        debug,
        &|_| Ok(()),
        &deferred,
        &extracted,
        &super::own_files::Ahead::default(),
    )
}

fn append_request_cache_record(cacache: &Path, url: &str, integrity: &str, vary: &str) {
    use std::io::Write as _;

    use sha1::{Digest as _, Sha1};

    let key = format!(
        "{}{url}",
        npm_reflink_core::cacache::REQUEST_CACHE_KEY_PREFIX
    );
    let json = json!({
        "key": key,
        "integrity": integrity,
        "time": 1,
        "metadata": {
            "url": url,
            "reqHeaders": {},
            "resHeaders": { "vary": vary },
            "options": { "compress": true }
        }
    })
    .to_string();
    let hash: String = Sha1::digest(json.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let bucket = npm_reflink_core::cacache::index_bucket_path(cacache, &key);
    std::fs::create_dir_all(bucket.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(bucket)
        .unwrap();
    write!(file, "\n{hash}\t{json}").unwrap();
}

fn small_tgz(body: &[u8]) -> (Vec<u8>, String, String) {
    use std::io::Write as _;

    use sha1::{Digest as _, Sha1};
    use sha2::Sha512;

    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        let manifest = br#"{"name":"a","version":"1.0.0"}"#;
        for (name, content) in [("package.json", &manifest[..]), ("index.js", body)] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(1_700_000_000);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("package/{name}"), content)
                .unwrap();
        }
        builder.finish().unwrap();
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar_buf).unwrap();
    let tgz = gz.finish().unwrap();
    let sha512 = Integrity::from_sha512_bytes(Sha512::digest(&tgz).into()).to_sri();
    let sha1 = Sha1Digest(Sha1::digest(&tgz).into()).to_sri();
    (tgz, sha512, sha1)
}

fn write_blob(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn bridge_requests_ingest_from_cacache_and_record_the_memo() {
    use npm_reflink_core::cacache::{content_path, sha1_content_path};

    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store_dir = dir.path().join("store");
    let cacache = dir.path().join("_cacache");
    let service = open_service(&WorkerOptions {
        store_dir: Some(store_dir.clone()),
        cacache_dir: Some(cacache.clone()),
        threads: None,
    })
    .unwrap();
    let memo = IntegrityMemo::new(&store_dir);
    let store = service.bridge().store();
    let request = |value: Value| {
        let mut response = handle_line(&service, &value.to_string(), false);
        let owes_check = response
            .as_object_mut()
            .is_some_and(|fields| fields.remove("checksEntries").is_some());
        assert_eq!(owes_check, store.owes_check(), "{response}");
        response
    };

    let (tgz, sha512, sha1) = small_tgz(b"one");
    let parsed_sha1 = Sha1Digest::parse_sri_only(&sha1).unwrap();
    let resp = request(json!({"id":1,"op":"bridge","integrity":sha1,"key":{"sha1":sha1}}));
    assert_eq!(
        resp,
        json!({"id":1,"ok":true,"ingested":"not-cached"}),
        "nothing cached yet"
    );
    write_blob(&sha1_content_path(&cacache, &parsed_sha1.0), &tgz);
    let resp = request(json!({"id":2,"op":"bridge","integrity":sha1,"key":{"sha1":sha1}}));
    assert_eq!(
        resp,
        json!({"id":2,"ok":true,"integrity":sha512,"ingested":"cacache","memo":true})
    );
    assert!(store.owes_check(), "a new entry has to be synced");
    let integrity = Integrity::parse(&sha512).unwrap();
    assert!(store.lookup(&integrity).is_some());
    let found = memo.get(&MemoKey::Sha1(parsed_sha1)).unwrap();
    assert_eq!(found.sha512, integrity);
    let resp = request(json!({"id":3,"op":"bridge","integrity":sha1,"key":null}));
    assert_eq!(
        resp,
        json!({"id":3,"ok":true,"integrity":sha512,"ingested":"present","memo":null})
    );

    let (tgz, sha512, sha1) = small_tgz(b"two");
    let integrity = Integrity::parse(&sha512).unwrap();
    let both = format!("{sha512} {sha1}");
    let packument = "https://registry.example/a";
    let key = json!({"packument":packument,"version":"1.0.0"});
    let resp = request(json!({"id":4,"op":"bridge","integrity":both,"key":key}));
    assert_eq!(
        resp,
        json!({"id":4,"ok":true,"integrity":sha512,"ingested":"not-cached","memo":true}),
        "the memo is written even when `_cacache` has no blob"
    );
    let packument_key = MemoKey::Packument {
        url: packument,
        version: "1.0.0",
    };
    assert_eq!(
        memo.get(&packument_key).unwrap().sha1,
        None,
        "a SHA-1 without bytes to hash is not recorded"
    );
    write_blob(&content_path(&cacache, &integrity), &tgz);
    let resp = request(json!({"id":5,"op":"bridge","integrity":both,"key":key}));
    assert_eq!(resp["ingested"], "cacache", "{resp}");
    assert!(store.lookup(&integrity).is_some());
    let found = memo.get(&packument_key).unwrap();
    assert_eq!(found.sha1.map(Sha1Digest::to_sri), Some(sha1));

    let (tgz, sha512, sha1) = small_tgz(b"three");
    write_blob(
        &sha1_content_path(&cacache, &Sha1Digest::parse_sri_only(&sha1).unwrap().0),
        &tgz,
    );
    let both = format!("{sha512} {sha1}");
    let resp = request(json!({"id":6,"op":"bridge","integrity":both,"key":{"sha1":sha1}}));
    assert_eq!(
        resp,
        json!({"id":6,"ok":true,"integrity":sha512,"ingested":"cacache","memo":true})
    );

    let (tgz, sha512, _) = small_tgz(b"four");
    let integrity = Integrity::parse(&sha512).unwrap();
    let url = "https://registry.example/a/-/a-4.tgz";
    write_blob(&content_path(&cacache, &integrity), &tgz);
    append_request_cache_record(&cacache, url, &sha512, "User-Agent");
    let resp = request(json!({"id":7,"op":"bridge","integrity":sha512,"key":{"tarball":url}}));
    assert_eq!(resp["ingested"], "cacache", "{resp}");
    assert!(
        resp["memo"].as_str().unwrap().contains("request headers"),
        "{resp}"
    );
    assert!(memo.get(&MemoKey::Tarball(url)).is_none());
    assert!(store.lookup(&integrity).is_some());

    let (_, _, other_sha1) = small_tgz(b"other");
    let (tgz, sha512, sha1) = small_tgz(b"five");
    write_blob(
        &content_path(&cacache, &Integrity::parse(&sha512).unwrap()),
        &tgz,
    );
    let both = format!("{sha512} {sha1}");
    let resp = request(json!({"id":8,"op":"bridge","integrity":both,"key":{"sha1":other_sha1}}));
    assert_eq!(resp["ingested"], "cacache", "{resp}");
    assert!(resp["memo"].is_string(), "{resp}");
    assert!(
        memo.get(&MemoKey::Sha1(
            Sha1Digest::parse_sri_only(&other_sha1).unwrap()
        ))
        .is_none()
    );

    let (_, _, wrong_sha1) = small_tgz(b"wrong");
    let wrong = Sha1Digest::parse_sri_only(&wrong_sha1).unwrap();
    let (tgz, sha512, _) = small_tgz(b"six");
    let integrity = Integrity::parse(&sha512).unwrap();
    write_blob(&content_path(&cacache, &integrity), &tgz);
    let reported = format!("{sha512} {wrong_sha1}");
    let resp = request(json!({
        "id":9,"op":"bridge","integrity":reported,"key":{"sha1":wrong_sha1}
    }));
    assert_eq!(resp["integrity"], sha512, "{resp}");
    assert_eq!(resp["ingested"], "cacache", "{resp}");
    assert!(resp["memo"].as_str().unwrap().contains("SHA-1"), "{resp}");
    assert!(store.lookup(&integrity).is_some());
    assert!(memo.get(&MemoKey::Sha1(wrong)).is_none());
    let key = json!({"packument":packument,"version":"6.0.0"});
    let resp = request(json!({"id":10,"op":"bridge","integrity":reported,"key":key}));
    assert_eq!(resp["ingested"], "present", "{resp}");
    assert_eq!(resp["memo"], true, "{resp}");
    let found = memo
        .get(&MemoKey::Packument {
            url: packument,
            version: "6.0.0",
        })
        .unwrap();
    assert_eq!((found.sha512, found.sha1), (integrity, None));

    for bad in [
        json!({"id":9,"op":"bridge"}),
        json!({"id":9,"op":"bridge","integrity":"sha256-AAAA"}),
        json!({"id":9,"op":"bridge","integrity":sha512,"key":{"tarball":"git+ssh://x"}}),
        json!({"id":9,"op":"bridge","integrity":sha512,"key":{"sha1":"sha512-x"}}),
        json!({"id":9,"op":"bridge","integrity":sha512,"url":"file:///x"}),
        json!({"id":9,"op":"memo","key":{"sha1":sha1},"integrity":sha512}),
    ] {
        let resp = request(bad.clone());
        assert_eq!(resp["ok"], false, "{bad}: {resp}");
    }
}

#[cfg(unix)]
#[test]
fn build_extract_aborts_before_swap_on_broken_pipe() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let open = || {
        open_service(&WorkerOptions {
            store_dir: Some(dir.path().join("store")),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap()
    };
    let service = open();
    let key = json!({
        "integrity": format!("sha512-{}", "A".repeat(86) + "=="),
        "lockfileIntegrity": null,
        "resolved": null,
        "optional": false,
        "dev": false,
        "peer": false,
        "devOptional": false,
        "manifest": { "name": "pkg", "version": "1.0.0" },
        "subtree": "a".repeat(64),
        "npmVersion": "11.6.2",
        "nodeVersion": "22.11.0",
        "nodeAbi": "127",
        "platform": "darwin",
        "arch": "arm64",
        "config": {
            "default":{},"builtin":{},"global":{},"user":{},"project":{},"env":{},"cli":{},
            "rawEnv":{},
        },
    });
    let src = dir.path().join("a/node_modules/pkg");
    std::fs::create_dir_all(src.join("node_modules/dep")).unwrap();
    std::fs::write(src.join("package.json"), "{}").unwrap();
    std::fs::write(src.join("node_modules/dep/index.js"), "dep").unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(
        src.join("package.json"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let ingest =
        json!({"id":1,"op":"build-ingest","key":key,"umask":0o022,"src":src,"nodeModules":["dep"]});
    assert_eq!(
        handle_line(&service, &ingest.to_string(), false)["saved"],
        "saved"
    );

    let dest = dir.path().join("b/node_modules/pkg");
    std::fs::create_dir_all(dest.join("node_modules/dep")).unwrap();
    std::fs::write(dest.join("node_modules/dep/index.js"), "dest dep").unwrap();
    std::fs::write(dest.join("package.json"), "{}").unwrap();
    let identity = |path: &Path| {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.dev(), meta.ino())
    };
    let dest_before = identity(&dest);

    let req = json!({"id":2,"op":"build-extract","key":key,"umask":0o022,"dest":dest});
    let deferred = Mutex::new(BTreeMap::new());
    let extracted = Mutex::new(BTreeMap::new());
    let later = open();
    let resp = super::handle_line(
        &later,
        &req.to_string(),
        false,
        &|_| Err(io::Error::from(io::ErrorKind::BrokenPipe)),
        &deferred,
        &extracted,
        &super::own_files::Ahead::default(),
    );
    assert_eq!(resp["ok"], false, "{resp}");
    assert_eq!(
        resp["checksEntries"], true,
        "a worker that did not save the build checks it: {resp}"
    );
    assert_eq!(identity(&dest), dest_before);
    assert_eq!(
        std::fs::read_to_string(dest.join("node_modules/dep/index.js")).unwrap(),
        "dest dep"
    );
    let siblings: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(siblings, ["pkg"], "no staging is left behind");
}
