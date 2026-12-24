use super::{memo::record_path, *};
use crate::cacache::{content_path, index_bucket_path};

fn put_cacache(cacache: &Path, key: &str, bytes: &[u8]) -> Integrity {
    let integrity = Integrity::from_sha512_bytes(Sha512::digest(bytes).into());
    let blob = content_path(cacache, &integrity);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, bytes).unwrap();
    append_index(cacache, key, Some(&integrity.to_sri()));
    integrity
}

fn append_index(cacache: &Path, key: &str, integrity: Option<&str>) {
    append_record(cacache, key, integrity, serde_json::json!({}));
}

fn append_record(cacache: &Path, key: &str, integrity: Option<&str>, metadata: serde_json::Value) {
    let json = serde_json::json!({
        "key": key,
        "integrity": integrity,
        "time": 1,
        "size": 1,
        "metadata": metadata
    })
    .to_string();
    let bucket = index_bucket_path(cacache, key);
    fs::create_dir_all(bucket.parent().unwrap()).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(bucket)
        .unwrap();
    write!(
        file,
        "\n{}\t{json}",
        hex_lower(&Sha1::digest(json.as_bytes()))
    )
    .unwrap();
}

fn sha512_of(bytes: &[u8]) -> Integrity {
    Integrity::from_sha512_bytes(Sha512::digest(bytes).into())
}

fn packument(versions: &[(&str, serde_json::Value)]) -> Vec<u8> {
    let versions: serde_json::Map<String, serde_json::Value> = versions
        .iter()
        .map(|(v, dist)| {
            (
                (*v).to_owned(),
                serde_json::json!({ "version": v, "dist": dist }),
            )
        })
        .collect();
    serde_json::json!({
        "name": "pkg",
        "dist-tags": { "latest": "1.0.0" },
        "versions": versions,
        "modified": "2020-01-01T00:00:00.000Z"
    })
    .to_string()
    .into_bytes()
}

const URL: &str = "https://registry.npmjs.org/pkg";
const TARBALL: &str = "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz";

const NPMJS: TarballRewrite<'static> = TarballRewrite {
    registry: "https://registry.npmjs.org/",
    replace_registry_host: "npmjs",
};

fn request<'a>(resolved: Option<&'a str>, sha1: Option<Sha1Digest>) -> IntegrityRequest<'a> {
    IntegrityRequest {
        path: "node_modules/pkg",
        version: Some("1.0.0"),
        tarball_url: resolved.map(|url| Ok(url.to_owned())),
        sha1,
        packument_url: Ok(URL.to_owned()),
        rewrite: NPMJS,
    }
}

#[test]
fn memo_round_trips_every_key_kind_and_rejects_foreign_or_corrupt_records() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let memo = IntegrityMemo::new(dir.path());
    let found = FoundIntegrity {
        sha512: sha512_of(b"a"),
        sha1: Some(Sha1Digest([1; 20])),
    };
    let keys = [
        MemoKey::Tarball(TARBALL),
        MemoKey::Packument {
            url: URL,
            version: "1.0.0",
        },
        MemoKey::Sha1(Sha1Digest([1; 20])),
    ];
    for key in &keys {
        assert_eq!(memo.get(key), None);
        memo.put(key, found).unwrap();
        assert_eq!(memo.get(key), Some(found));
    }
    let shard_files: Vec<_> = walk(&dir.path().join("v2").join(MEMO_DIR_NAME));
    assert_eq!(shard_files.len(), keys.len(), "{shard_files:?}");
    assert!(shard_files.iter().all(|p| {
        let name = p.file_name().unwrap().to_string_lossy();
        !name.starts_with(STAGING_PREFIX) && name.len() == 62
    }));

    let newer = FoundIntegrity {
        sha512: sha512_of(b"b"),
        sha1: None,
    };
    memo.put(&keys[0], newer).unwrap();
    assert_eq!(memo.get(&keys[0]), Some(newer));

    memo.put(&MemoKey::Sha1(Sha1Digest([2; 20])), newer)
        .unwrap();
    assert_eq!(memo.get(&MemoKey::Sha1(Sha1Digest([2; 20]))), None);

    let path = record_path(&memo.dir, &keys[1].render());
    fs::write(&path, format!("tarball:elsewhere\n{}\n", found.to_sri())).unwrap();
    assert_eq!(memo.get(&keys[1]), None);
    fs::write(&path, format!("{}\nsha512-", keys[1].render())).unwrap();
    assert_eq!(memo.get(&keys[1]), None);
    fs::write(&path, "").unwrap();
    assert_eq!(memo.get(&keys[1]), None);
    let cut_off_at_a_word = format!("{}\n{}", keys[1].render(), found.sha512.to_sri());
    fs::write(&path, cut_off_at_a_word).unwrap();
    assert_eq!(memo.get(&keys[1]), None);

    assert!(
        memo.put(&MemoKey::Tarball("https://x/\nevil"), found)
            .is_err()
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn packument_lookup_hits_misses_and_takes_the_newest_entry() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let cacache = dir.path();
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{URL}");
    let tgz = sha512_of(b"tgz");

    assert_eq!(
        read_packument_dist(cacache, URL, "1.0.0"),
        Err(PackumentMiss::NotCached)
    );

    put_cacache(
        cacache,
        &key,
        &packument(&[(
            "0.9.0",
            serde_json::json!({ "integrity": sha512_of(b"old").to_sri() }),
        )]),
    );
    assert_eq!(
        read_packument_dist(cacache, URL, "1.0.0"),
        Err(PackumentMiss::VersionMissing)
    );
    put_cacache(
        cacache,
        &key,
        &packument(&[(
            "1.0.0",
            serde_json::json!({ "integrity": tgz.to_sri(), "shasum": "00".repeat(20), "tarball": TARBALL }),
        )]),
    );
    let dist = read_packument_dist(cacache, URL, "1.0.0").unwrap();
    assert_eq!(dist.integrity.as_deref(), Some(tgz.to_sri().as_str()));
    assert_eq!(dist.tarball.as_deref(), Some(TARBALL));
    assert_eq!(
        read_packument_dist(cacache, URL, "2.0.0"),
        Err(PackumentMiss::VersionMissing)
    );
    assert_eq!(
        read_packument_dist(cacache, "https://npm.example.com/pkg", "1.0.0"),
        Err(PackumentMiss::NotCached)
    );

    let bucket = index_bucket_path(cacache, &key);
    let mut file = fs::OpenOptions::new().append(true).open(&bucket).unwrap();
    write!(file, "\n0000\t{{\"key\":\"{key}\",\"integrity\":null}}").unwrap();
    assert!(read_packument_dist(cacache, URL, "1.0.0").is_ok());

    append_index(cacache, &key, None);
    assert_eq!(
        read_packument_dist(cacache, URL, "1.0.0"),
        Err(PackumentMiss::NotCached)
    );

    let other_key = format!("{REQUEST_CACHE_KEY_PREFIX}https://registry.npmjs.org/other");
    let integrity = put_cacache(cacache, &other_key, b"not json");
    assert_eq!(
        read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
        Err(PackumentMiss::Unparseable)
    );
    fs::write(content_path(cacache, &integrity), b"tampered").unwrap();
    assert_eq!(
        read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
        Err(PackumentMiss::ContentCorrupt)
    );
    fs::remove_file(content_path(cacache, &integrity)).unwrap();
    assert_eq!(
        read_packument_dist(cacache, "https://registry.npmjs.org/other", "1.0.0"),
        Err(PackumentMiss::ContentMissing(integrity))
    );
}

fn npm_record(vary: Option<&str>, req_headers: serde_json::Value) -> serde_json::Value {
    let mut res_headers = serde_json::json!({
        "cache-control": "public, immutable, max-age=31557600",
        "content-type": "application/octet-stream",
        "etag": "\"62d3a1d72867f570104f470d31fc02d6\""
    });
    if let Some(vary) = vary {
        res_headers["vary"] = vary.into();
    }
    serde_json::json!({
        "time": 1,
        "url": TARBALL,
        "reqHeaders": req_headers,
        "resHeaders": res_headers,
        "options": { "compress": true }
    })
}

#[test]
fn tarball_key_lookup_uses_only_records_npm_would_reuse() {
    use serde_json::json;
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
    let tarball = b"tarball bytes";
    let sha512 = sha512_of(tarball);
    let found = Ok(FoundIntegrity { sha512, sha1: None });
    let reuse = |metadata: serde_json::Value| {
        let dir = npm_reflink_testing::TempDir::new().unwrap();
        put_cacache(dir.path(), &key, tarball);
        append_record(dir.path(), &key, Some(&sha512.to_sri()), metadata);
        read_tarball_integrity(dir.path(), TARBALL)
    };

    assert_eq!(reuse(npm_record(None, json!({}))), found);
    for vary in [
        "Accept-Encoding",
        "accept-encoding, Accept",
        " Accept-Language ,cache-control",
        "",
    ] {
        assert_eq!(reuse(npm_record(Some(vary), json!({}))), found, "{vary}");
    }
    assert_eq!(
        reuse(npm_record(
            Some("Pacote-Req-Type"),
            json!({ "pacote-req-type": "tarball" })
        )),
        found
    );

    let request_dependent = Err(TarballMiss::RequestDependent);
    for (vary, req_headers) in [
        (
            "User-Agent",
            json!({ "user-agent": "npm/11.21.3 node/v26.14.0" }),
        ),
        ("user-agent", json!({})),
        ("Authorization", json!({})),
        ("npm-command", json!({ "npm-command": "ci" })),
        ("*", json!({})),
        ("accept-encoding, *", json!({})),
        ("pacote-req-type", json!({ "pacote-req-type": "packument" })),
        ("cache-control", json!({ "cache-control": "no-cache" })),
    ] {
        assert_eq!(
            reuse(npm_record(Some(vary), req_headers.clone())),
            request_dependent,
            "{vary} {req_headers}"
        );
    }
    for req_headers in [
        json!({ "accept": "*/*" }),
        json!({ "accept-encoding": "gzip" }),
        json!({ "host": "mirror.example.com" }),
    ] {
        assert_eq!(
            reuse(npm_record(None, req_headers.clone())),
            request_dependent,
            "{req_headers}"
        );
    }
    let mut uncompressed = npm_record(None, json!({}));
    uncompressed["options"]["compress"] = json!(false);
    assert_eq!(reuse(uncompressed), request_dependent);

    let dir = npm_reflink_testing::TempDir::new().unwrap();
    put_cacache(dir.path(), &key, tarball);
    let mut broken = npm_record(None, json!({}));
    broken["resHeaders"]["content-encoding"] = serde_json::Value::Null;
    append_record(dir.path(), &key, Some("sha512-bm90IGl0"), broken);
    append_index(dir.path(), &key, None);
    assert_eq!(read_tarball_integrity(dir.path(), TARBALL), found);
    append_record(
        dir.path(),
        &key,
        Some(&sha512.to_sri()),
        npm_record(Some("user-agent"), json!({ "user-agent": "npm/10" })),
    );
    assert_eq!(
        read_tarball_integrity(dir.path(), TARBALL),
        request_dependent
    );
}

#[test]
fn npm_cache_records_for_a_resolved_url_overrule_the_memo_and_the_packument() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store = dir.path().join("store");
    let cacache = dir.path().join("_cacache");
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{TARBALL}");
    let variant_a = b"variant a";
    let sha512_a = put_cacache(&cacache, &key, variant_a);
    put_cacache(
        &cacache,
        &format!("{REQUEST_CACHE_KEY_PREFIX}{URL}"),
        &packument(&[(
            "1.0.0",
            serde_json::json!({ "integrity": sha512_a.to_sri(), "tarball": TARBALL }),
        )]),
    );
    let memo = IntegrityMemo::new(&store);
    memo.put(
        &MemoKey::Tarball(TARBALL),
        FoundIntegrity {
            sha512: sha512_a,
            sha1: None,
        },
    )
    .unwrap();
    append_record(
        &cacache,
        &key,
        Some(&sha512_a.to_sri()),
        npm_record(Some("User-Agent"), serde_json::json!({ "user-agent": "a" })),
    );
    let mut lookup = LocalLookup::new(Some(&store), Some(cacache.clone()));
    let request_dependent = TarballMiss::RequestDependent.to_string();
    assert_eq!(
        lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
        request_dependent
    );
    fs::remove_dir_all(store.join(STORE_VERSION_DIR).join(MEMO_DIR_NAME)).unwrap();
    assert_eq!(
        lookup.lookup(&request(Some(TARBALL), None)).unwrap_err(),
        request_dependent
    );
    assert_eq!(memo.get(&MemoKey::Tarball(TARBALL)), None);
    assert_eq!((lookup.stats.memo, lookup.stats.packument), (0, 0));

    memo.put(
        &MemoKey::Tarball(TARBALL),
        FoundIntegrity {
            sha512: sha512_a,
            sha1: None,
        },
    )
    .unwrap();
    let sha512_b = put_cacache(&cacache, &key, b"variant b");
    let found = lookup.lookup(&request(Some(TARBALL), None)).unwrap();
    assert_eq!(found.sha512, sha512_b);
    assert_eq!(lookup.stats.tarball, 1);
    assert_eq!(
        memo.get(&MemoKey::Tarball(TARBALL)).map(|f| f.sha512),
        Some(sha512_b)
    );
    assert_eq!(
        lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
        sha512_b
    );
    assert_eq!(lookup.stats.memo, 1);
    let bucket = crate::cacache::index_bucket_path(&cacache, &key);
    fs::remove_file(bucket).unwrap();
    assert_eq!(
        lookup.lookup(&request(Some(TARBALL), None)).unwrap().sha512,
        sha512_b
    );
    assert_eq!(lookup.stats.memo, 2);
}
