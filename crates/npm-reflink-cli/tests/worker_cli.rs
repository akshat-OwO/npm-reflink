//! `npm-reflink worker` NDJSON protocol tests against the real binary.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::store::Integrity;
use serde_json::{Value, json};

#[cfg(test)]
struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

#[cfg(test)]
impl Worker {
    fn spawn(store: &Path, cacache: &Path) -> Self {
        Self::spawn_with(store, cacache, None)
    }

    /// Spawns the worker, under the process umask `umask` when given (set only in the child).
    fn spawn_with(store: &Path, cacache: &Path, umask: Option<&str>) -> Self {
        let mut cmd = Command::new(bin_path());
        cmd.arg("worker")
            .arg("--store-dir")
            .arg(store)
            .arg("--cacache-dir")
            .arg(cacache)
            .env_remove("NPM_REFLINK_DEBUG");
        #[cfg(unix)]
        if let Some(umask) = umask {
            cmd = under_umask(&cmd, umask);
        }
        #[cfg(not(unix))]
        let _ = umask;
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    /// Reads `n` responses; every stdout line must be a JSON object.
    fn recv(&mut self, n: usize) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        for _ in 0..n {
            let mut line = String::new();
            assert_ne!(
                self.stdout.read_line(&mut line).unwrap(),
                0,
                "worker closed stdout"
            );
            let value: Value = serde_json::from_str(line.trim_end())
                .unwrap_or_else(|e| panic!("non-protocol stdout line {line:?}: {e}"));
            out.insert(value["id"].to_string(), value);
        }
        out
    }

    fn call(&mut self, request: &Value) -> Value {
        self.send(&request.to_string());
        self.recv(1).into_values().next().unwrap()
    }

    /// Closes stdin and asserts the worker exits successfully without further output.
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "worker exited with {status}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "worker did not exit after stdin closed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut self.stdout, &mut rest).unwrap();
        assert!(rest.is_empty(), "unexpected stdout after exit: {rest:?}");
    }
}

#[cfg(test)]
fn pkg_tgz(name: &str, extra_json: &str, files: &[(&str, &[u8], u32)]) -> (Vec<u8>, Integrity) {
    let manifest = format!(r#"{{"name":"{name}","version":"1.0.0"{extra_json}}}"#);
    let mut all: Vec<(&str, &[u8], u32)> = vec![("package.json", manifest.as_bytes(), 0o644)];
    all.extend_from_slice(files);
    build_tgz(&all)
}

#[cfg(unix)]
#[cfg(test)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[cfg(test)]
fn nlink(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    fs::symlink_metadata(path).unwrap().nlink()
}

#[cfg(unix)]
#[cfg(test)]
fn assert_store_published(store: &Path) {
    let writable = common::assert_store_entries_published(store);
    let clone_supported = cfg!(target_os = "macos")
        && npm_reflink_fs::probe(store, store).is_ok_and(|c| c.clone_supported);
    if clone_supported {
        assert!(
            writable > 0,
            "clonefile store should publish writable Store Entries"
        );
    } else {
        assert_eq!(
            writable, 0,
            "non-clonefile store must keep Store Entries read-only"
        );
    }
}

#[cfg(test)]
fn staging_leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".npm-reflink-"))
        .collect()
}

#[test]
fn worker_extracts_from_cacache_and_store_into_missing_empty_and_nested_dests() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let nm = tmp.path().join("project/node_modules");
    fs::create_dir_all(&nm).unwrap();

    let (plain_tgz, plain) = pkg_tgz(
        "plain",
        r#","bin":{"plain":"bin/cli.js"}"#,
        &[
            ("index.js", b"module.exports = 1;\n", 0o644),
            ("bin/cli.js", b"#!/usr/bin/env node\n", 0o644),
        ],
    );
    let (scripted_tgz, scripted) = pkg_tgz(
        "scripted",
        r#","scripts":{"postinstall":"node build.js"}"#,
        &[("build.js", b"\n", 0o644)],
    );
    write_cacache_blob(&cache, &plain, &plain_tgz);
    write_cacache_blob(&cache, &scripted, &scripted_tgz);
    let unknown = Integrity::from_sha512_bytes([7; 64]);

    let mut worker = Worker::spawn(&store, &cache.join("_cacache"));

    // Pipelined requests are all answered, in any order.
    let requests = [
        json!({"id": 1, "op": "extract", "integrity": plain.to_sri(), "dest": nm.join("plain"), "mutable": false}),
        json!({"id": 2, "op": "extract", "integrity": unknown.to_sri(), "dest": nm.join("unknown")}),
        json!({"id": 3, "op": "ping"}),
        json!({"id": 4, "op": "extract", "integrity": scripted.to_sri(), "dest": nm.join("scripted")}),
    ];
    let batch: String = requests.iter().map(|r| format!("{r}\n")).collect();
    worker.send(batch.trim_end());
    let responses = worker.recv(requests.len());

    assert_eq!(
        responses["1"],
        json!({"id": 1, "ok": true, "hit": true, "source": "cacache", "mutable": false})
    );
    assert_eq!(
        responses["2"],
        json!({"id": 2, "ok": true, "hit": false, "reason": "not-cached"})
    );
    assert_eq!(responses["3"], json!({"id": 3, "ok": true}));
    assert_eq!(
        responses["4"],
        json!({"id": 4, "ok": true, "hit": true, "source": "cacache", "mutable": true}),
        "an install script makes the package mutable even when the hook says otherwise"
    );
    assert!(
        !nm.join("unknown").exists(),
        "a miss must leave dest untouched"
    );
    assert_eq!(
        fs::read(nm.join("plain/index.js")).unwrap(),
        b"module.exports = 1;\n"
    );

    // An empty dest (created by npm) is replaced; a dest holding only a concurrently extracted
    // `node_modules` receives the package next to it.
    let empty = nm.join("empty");
    fs::create_dir(&empty).unwrap();
    let nested = nm.join("nested");
    fs::create_dir_all(nested.join("node_modules/child")).unwrap();
    fs::write(nested.join("node_modules/child/package.json"), "{}").unwrap();
    for (id, dest) in [(5, &empty), (6, &nested)] {
        let resp = worker
            .call(&json!({"id": id, "op": "extract", "integrity": plain.to_sri(), "dest": dest}));
        assert_eq!(resp["hit"], true, "{resp}");
        assert_eq!(resp["source"], "store");
        assert!(dest.join("package.json").is_file());
        assert!(dest.join("bin/cli.js").is_file());
    }
    assert!(nested.join("node_modules/child/package.json").is_file());

    // A dest with other content is left for npm to extract.
    let occupied = nm.join("occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("stale.js"), "stale").unwrap();
    let resp = worker
        .call(&json!({"id": 7, "op": "extract", "integrity": plain.to_sri(), "dest": occupied}));
    assert_eq!(
        resp,
        json!({"id": 7, "ok": true, "hit": false, "reason": "dest-occupied"})
    );
    assert_eq!(fs::read_dir(&occupied).unwrap().count(), 1);

    assert!(
        staging_leftovers(&nm).is_empty(),
        "{:?}",
        staging_leftovers(&nm)
    );

    #[cfg(unix)]
    {
        // Materialized packages look like pacote's output (or, on non-CoW filesystems, are
        // read-only hardlinks into the store), and npm's `chmod +x` on a bin target never
        // reaches a hardlinked Store Entry file.
        for dest in [nm.join("plain"), empty.clone(), nested.clone()] {
            let index = dest.join("index.js");
            let expected = if nlink(&index) > 1 { 0o444 } else { 0o644 };
            assert_eq!(mode(&index), expected);
            assert_eq!(nlink(&dest.join("bin/cli.js")), 1);
            assert_ne!(mode(&dest.join("bin/cli.js")) & 0o200, 0);
        }
        assert_eq!(nlink(&nm.join("scripted/build.js")), 1);
        assert_store_published(&store);
    }

    worker.finish();
}

#[test]
fn worker_ingests_extracted_packages_and_serves_them_afterwards() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let (tgz, bridged) = pkg_tgz("bridged", "", &[("index.js", b"1\n", 0o644)]);
    write_cacache_blob(&cache, &bridged, &tgz);

    // `src` stands in for npm's own extraction of a package whose tarball is not in `_cacache`.
    let copied = Integrity::from_sha512_bytes([1; 64]);
    let src = tmp.path().join("extracted/copied");
    fs::create_dir_all(src.join("lib")).unwrap();
    fs::write(
        src.join("package.json"),
        r#"{"name":"copied","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(src.join("lib/index.js"), "copied\n").unwrap();

    let nested_src = tmp.path().join("extracted/nested");
    fs::create_dir_all(nested_src.join("node_modules/dep")).unwrap();
    fs::write(nested_src.join("package.json"), r#"{"name":"nested"}"#).unwrap();
    let nested = Integrity::from_sha512_bytes([2; 64]);

    let mut worker = Worker::spawn(&store, &cache.join("_cacache"));

    let resp = worker.call(&json!({"id": "a", "op": "ingest", "integrity": bridged.to_sri(), "src": tmp.path().join("unused")}));
    assert_eq!(
        resp,
        json!({"id": "a", "ok": true, "ingested": "cacache"}),
        "the cached tarball wins over src"
    );

    let resp =
        worker.call(&json!({"id": "b", "op": "ingest", "integrity": copied.to_sri(), "src": src}));
    assert_eq!(resp, json!({"id": "b", "ok": true, "ingested": "copied"}));
    let resp =
        worker.call(&json!({"id": "c", "op": "ingest", "integrity": copied.to_sri(), "src": src}));
    assert_eq!(resp, json!({"id": "c", "ok": true, "ingested": "present"}));

    let resp = worker
        .call(&json!({"id": "d", "op": "ingest", "integrity": nested.to_sri(), "src": nested_src}));
    assert_eq!(
        resp,
        json!({"id": "d", "ok": true, "ingested": "skipped-nested-node-modules"})
    );

    let dest = tmp.path().join("project/node_modules/copied");
    let resp = worker
        .call(&json!({"id": "e", "op": "extract", "integrity": copied.to_sri(), "dest": dest}));
    assert_eq!(resp["hit"], true, "{resp}");
    // Same paths, contents, and modes, allowing read-only hardlinks on non-CoW filesystems.
    assert_trees_match_npm(&snapshot_tree(&src), &snapshot_tree(&dest), false);
    let resp = worker.call(&json!({"id": "f", "op": "extract", "integrity": nested.to_sri(), "dest": tmp.path().join("project/node_modules/nested")}));
    assert_eq!(resp["hit"], false, "{resp}");

    #[cfg(unix)]
    assert_store_published(&store);
    worker.finish();
}

/// `ingest-cached` adds a package to the Package Store only from npm's `_cacache`. Without a
/// usable blob it publishes nothing, even when a directory sits where `ingest` would copy from.
#[test]
fn worker_ingest_cached_reads_only_npm_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let (tgz, cached) = pkg_tgz("cached", "", &[("index.js", b"1\n", 0o644)]);
    write_cacache_blob(&cache, &cached, &tgz);
    let (_, missing) = pkg_tgz("missing", "", &[("index.js", b"2\n", 0o644)]);
    let (_, corrupt) = pkg_tgz("corrupt", "", &[("index.js", b"3\n", 0o644)]);
    // A blob under `corrupt`'s digest whose bytes are another tarball's.
    write_cacache_blob(&cache, &corrupt, &tgz);
    // A stray directory, such as one another user created in a shared temporary directory.
    let stray = tmp.path().join("stray");
    fs::create_dir_all(&stray).unwrap();
    fs::write(stray.join("package.json"), r#"{"name":"stray"}"#).unwrap();

    let mut worker = Worker::spawn(&store, &cache.join("_cacache"));
    let resp = worker.call(&json!({"id": 1, "op": "ingest-cached", "integrity": cached.to_sri()}));
    assert_eq!(resp, json!({"id": 1, "ok": true, "ingested": "cacache"}));
    let resp = worker.call(&json!({"id": 2, "op": "ingest-cached", "integrity": cached.to_sri()}));
    assert_eq!(resp, json!({"id": 2, "ok": true, "ingested": "present"}));
    let resp = worker.call(
        &json!({"id": 3, "op": "ingest-cached", "integrity": missing.to_sri(), "src": stray}),
    );
    assert_eq!(resp, json!({"id": 3, "ok": true, "ingested": "not-cached"}));
    let resp = worker.call(&json!({"id": 4, "op": "ingest-cached", "integrity": corrupt.to_sri()}));
    assert_ne!(resp["ingested"], "cacache", "{resp}");
    assert_ne!(resp["ingested"], "present", "{resp}");
    let resp = worker.call(&json!({"id": 5, "op": "ingest-cached"}));
    assert_eq!(resp["ok"], false, "{resp}");

    for (id, integrity) in [(6, &missing), (7, &corrupt)] {
        let dest = tmp.path().join(format!("project/node_modules/p{id}"));
        let resp = worker.call(
            &json!({"id": id, "op": "extract", "integrity": integrity.to_sri(), "dest": dest}),
        );
        assert_eq!(resp["hit"], false, "{resp}");
    }
    worker.finish();
}

/// Ingestion from npm's extracted directory keeps each file's execute bits only when neither
/// npm's `umask` config nor the process umask cleared one; otherwise it stores nothing. Extract
/// hits apply npm's `umask` config to the package contents but not to the package root.
#[cfg(unix)]
#[test]
fn worker_ingests_copies_only_under_masks_that_keep_execute_bits() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache/_cacache");
    // npm's extraction of `scripts/owner.sh` (`0o744` in the tarball) under umask 0002.
    let src = tmp.path().join("extracted/modes");
    fs::create_dir_all(src.join("scripts")).unwrap();
    fs::write(src.join("package.json"), r#"{"name":"modes"}"#).unwrap();
    fs::write(src.join("scripts/owner.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(
        src.join("scripts/owner.sh"),
        fs::Permissions::from_mode(0o764),
    )
    .unwrap();
    let integrity = |seed: u8| Integrity::from_sha512_bytes([seed; 64]).to_sri();

    // A mask that clears execute bits, from either source, stores nothing.
    let mut worker = Worker::spawn_with(&store, &cache, Some("027"));
    let resp =
        worker.call(&json!({"id": 1, "op": "ingest", "integrity": integrity(7), "src": src}));
    assert_eq!(
        resp,
        json!({"id": 1, "ok": true, "ingested": "skipped-masked-modes"})
    );
    worker.finish();

    let mut worker = Worker::spawn_with(&store, &cache, Some("0002"));
    let resp = worker.call(
        &json!({"id": 2, "op": "ingest", "integrity": integrity(7), "src": src, "umask": 0o011}),
    );
    assert_eq!(
        resp,
        json!({"id": 2, "ok": true, "ingested": "skipped-masked-modes"})
    );
    let resp = worker.call(
        &json!({"id": 3, "op": "ingest", "integrity": integrity(7), "src": src, "umask": 0o022}),
    );
    assert_eq!(resp, json!({"id": 3, "ok": true, "ingested": "copied"}));
    let entry = npm_reflink_core::store::Store::new(&store)
        .lookup(&Integrity::from_sha512_bytes([7; 64]))
        .unwrap();
    let expected_owner_exec = match entry.kind() {
        npm_reflink_core::store::EntryKind::Writable => 0o744,
        npm_reflink_core::store::EntryKind::ReadOnly => 0o544,
    };
    assert_eq!(
        mode(&entry.path().join("scripts/owner.sh")),
        expected_owner_exec
    );

    // (request umask, package root, package dir, owner-only executable)
    for (n, (umask, root, dir, owner_exec)) in
        [(0, 0o775, 0o775, 0o764), (0o022, 0o775, 0o755, 0o744)]
            .into_iter()
            .enumerate()
    {
        let dest = tmp.path().join(format!("project-{n}/node_modules/modes"));
        let resp = worker.call(&json!({
            "id": 10 + n, "op": "extract", "integrity": integrity(7), "dest": dest,
            "mutable": true, "umask": umask,
        }));
        assert_eq!(resp["hit"], true, "{resp}");
        assert_eq!(mode(&dest), root, "umask {umask:#o} package root");
        assert_eq!(
            mode(&dest.join("scripts")),
            dir,
            "umask {umask:#o} package dir"
        );
        assert_eq!(mode(&dest.join("package.json")), 0o666 & !0o002 & !umask);
        assert_eq!(mode(&dest.join("scripts/owner.sh")), owner_exec);
    }
    assert_store_published(&store);
    worker.finish();
}

/// A pre-populated store the worker can only read or traverse still serves hits under the Store
/// Lock.
#[cfg(unix)]
#[test]
fn worker_serves_a_read_only_store() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let (tgz, integrity) = pkg_tgz("readonly", "", &[("index.js", b"1\n", 0o644)]);
    write_cacache_blob(&cache, &integrity, &tgz);
    let mut worker = Worker::spawn(&store, &cache.join("_cacache"));
    let resp = worker.call(&json!({"id": 1, "op": "ingest", "integrity": integrity.to_sri(), "src": tmp.path().join("unused")}));
    assert_eq!(resp["ok"], true, "{resp}");
    worker.finish();

    let set_mode = |mode| fs::set_permissions(&store, fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    if fs::write(store.join("probe"), b"").is_ok() {
        // Running as root ignores the mode bits.
        set_mode(0o755);
        return;
    }
    set_mode(0o755);
    // A read-only root, then a search-only root that cannot even be listed.
    for (n, mode) in [0o555, 0o111].into_iter().enumerate() {
        set_mode(mode);
        let mut worker = Worker::spawn(&store, &tmp.path().join("empty/_cacache"));
        let dest = tmp.path().join(format!("project{n}/node_modules/readonly"));
        let resp = worker.call(
            &json!({"id": 2, "op": "extract", "integrity": integrity.to_sri(), "dest": dest}),
        );
        worker.finish();
        set_mode(0o755);
        assert_eq!(resp["hit"], true, "mode {mode:o}: {resp}");
        assert_eq!(resp["source"], "store", "mode {mode:o}: {resp}");
        assert_eq!(fs::read(dest.join("index.js")).unwrap(), b"1\n");
    }
}

#[test]
fn worker_answers_bad_requests_with_errors_and_serves_concurrent_load() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let (tgz, integrity) = pkg_tgz("many", "", &[("index.js", b"1\n", 0o644)]);
    write_cacache_blob(&cache, &integrity, &tgz);
    let nm = tmp.path().join("project/node_modules");

    let mut worker = Worker::spawn(&store, &cache.join("_cacache"));

    // Reject malformed requests without publishing a destination or poisoning the
    // protocol. A ping and a concurrent batch on this same worker must still succeed.
    worker.send("{not json");
    let resp = worker.recv(1);
    assert_eq!(resp["null"]["ok"], false);
    assert_eq!(resp["null"]["id"], Value::Null);
    assert_eq!(
        worker.call(&json!({"id": 1, "op": "bogus"})),
        json!({"id": 1, "ok": false, "error": "unknown op `bogus`"})
    );
    let dest = nm.join("x");
    let invalid =
        worker.call(&json!({"id": 2, "op": "extract", "integrity": "sha1-AAAA", "dest": dest}));
    assert_eq!(invalid["ok"], false, "{invalid}");
    for (field, value, reason) in [
        ("dest", json!("relative/x"), "absolute"),
        ("umask", json!(-1), "umask"),
        ("umask", json!(1.5), "umask"),
        ("umask", json!("022"), "umask"),
        ("manifestBins", json!(["cli.js", false]), "manifestBins"),
    ] {
        let mut request =
            json!({"id": 3, "op": "extract", "integrity": integrity.to_sri(), "dest": dest});
        request[field] = value;
        let resp = worker.call(&request);
        assert_eq!(resp["id"], 3, "{request}: {resp}");
        assert_eq!(resp["ok"], false, "{request}: {resp}");
        assert!(
            resp["error"].as_str().unwrap().contains(reason),
            "{request}: {resp}"
        );
    }
    assert!(!dest.exists());
    assert_eq!(
        worker.call(&json!({"id": 4, "op": "ping"})),
        json!({"id": 4, "ok": true})
    );

    let count = 64;
    let batch: String = (0..count)
        .map(|i| {
            format!(
                "{}\n",
                json!({"id": 100 + i, "op": "extract", "integrity": integrity.to_sri(), "dest": nm.join(format!("@scope{}/many", i % 4)).join(i.to_string())})
            )
        })
        .collect();
    worker.send(batch.trim_end());
    let responses = worker.recv(count);
    assert_eq!(responses.len(), count);
    for i in 0..count {
        let resp = &responses[&(100 + i).to_string()];
        assert_eq!(resp["hit"], true, "{resp}");
    }
    for i in 0..4 {
        let scope = nm.join(format!("@scope{i}/many"));
        assert_eq!(fs::read_dir(&scope).unwrap().count(), count / 4);
        assert!(staging_leftovers(&scope).is_empty());
    }

    worker.finish();
}

#[test]
fn worker_builds_packument_index_sync_and_deferred() {
    use npm_reflink_core::{cacache::content_path, packument_index::PackumentIndexStore};
    use sha2::{Digest as _, Sha512};

    let tmp = tempfile::TempDir::new().unwrap();
    let store = tmp.path().join("store");
    let cacache = tmp.path().join("_cacache");

    let body1 = br#"{"name":"sync-pkg","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"name":"sync-pkg","version":"1.0.0"}}}"#;
    let body2 = br#"{"name":"deferred-pkg","dist-tags":{"latest":"2.0.0"},"versions":{"2.0.0":{"name":"deferred-pkg","version":"2.0.0"}}}"#;
    let write_blob = |bytes: &[u8]| -> Integrity {
        let digest: [u8; 64] = Sha512::digest(bytes).into();
        let integrity = Integrity::from_sha512_bytes(digest);
        let path = content_path(&cacache, &integrity);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        integrity
    };
    let int1 = write_blob(body1);
    let int2 = write_blob(body2);
    let pstore = PackumentIndexStore::new(&store);

    let mut worker = Worker::spawn(&store, &cacache);

    // Synchronous build returns `built`, then `present`.
    let resp = worker.call(&json!({
        "id": 1,
        "op": "packument-index",
        "integrity": int1.to_sri(),
        "cachePath": cacache,
        "sync": true,
    }));
    assert_eq!(resp, json!({ "id": 1, "ok": true, "indexed": "built" }));
    assert!(pstore.index_path(&int1).is_file());

    let resp = worker.call(&json!({
        "id": 2,
        "op": "packument-index",
        "integrity": int1.to_sri(),
        "cachePath": cacache,
        "sync": true,
    }));
    assert_eq!(resp, json!({ "id": 2, "ok": true, "indexed": "present" }));

    // Deferred build acknowledges immediately and completes once stdin closes.
    let resp = worker.call(&json!({
        "id": 3,
        "op": "packument-index",
        "integrity": int2.to_sri(),
        "cachePath": cacache,
    }));
    assert_eq!(resp, json!({ "id": 3, "ok": true, "queued": true }));

    // A later request for the same digest supplies the usable cache path.
    // It must not cancel the earlier request to repair an existing index.
    let index = pstore.index_path(&int1);
    let original = fs::read(&index).unwrap();
    fs::remove_file(&index).unwrap();
    fs::write(&index, b"corrupt").unwrap();
    for (id, path, force) in [(4, tmp.path().join("empty"), true), (5, cacache, false)] {
        let reply = worker.call(&json!({
            "id": id, "op": "packument-index", "integrity": int1.to_sri(),
            "cachePath": path, "force": force,
        }));
        assert_eq!(reply, json!({"id": id, "ok": true, "queued": true}));
    }
    assert_eq!(fs::read(&index).unwrap(), b"corrupt");
    worker.finish();
    assert_eq!(fs::read(&index).unwrap(), original);
    assert!(pstore.index_path(&int2).is_file());
    let parsed: Value =
        serde_json::from_slice(&fs::read(pstore.index_path(&int2)).unwrap()).unwrap();
    assert_eq!(parsed["name"], "deferred-pkg");
}

#[test]
fn worker_ingest_packument_handles_gzip_invalid_json_corrupt_gzip_and_bad_args() {
    use flate2::{Compression, write::GzEncoder};
    use npm_reflink_core::packument_index::PackumentIndexStore;

    let tmp = tempfile::TempDir::new().unwrap();
    let store = tmp.path().join("store");
    let cacache = tmp.path().join("_cacache");
    let pstore = PackumentIndexStore::new(&store);

    let gzip = |data: &[u8]| -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    };

    let mut worker = Worker::spawn(&store, &cacache);

    // 1. Gzipped valid packument -> ok: true, indexed: true, blob + index written, src deleted.
    let body = br#"{"name":"ingested-pkg","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"name":"ingested-pkg","version":"1.0.0"}}}"#;
    let src_gz = tmp.path().join("valid.gz");
    fs::write(&src_gz, gzip(body)).unwrap();
    let resp = worker.call(&json!({
        "id": 1,
        "op": "ingest-packument",
        "src": src_gz,
        "encoding": "gzip",
        "cachePath": cacache,
        "deleteSrc": true,
    }));
    assert_eq!(resp["ok"], true, "{resp}");
    assert_eq!(resp["indexed"], true, "{resp}");
    assert_eq!(resp["size"], body.len() as u64, "{resp}");
    assert!(!src_gz.exists(), "deleteSrc=true must delete source file");
    let integrity = Integrity::parse(resp["integrity"].as_str().unwrap()).unwrap();
    assert_eq!(fs::read(resp["bodyPath"].as_str().unwrap()).unwrap(), body);
    assert!(pstore.index_path(&integrity).is_file());

    // 2. Non-indexable JSON -> ok: true, indexed: false, blob written, no index written.
    let src_bad_json = tmp.path().join("bad.json");
    fs::write(&src_bad_json, b"not-json").unwrap();
    let resp = worker.call(&json!({
        "id": 2,
        "op": "ingest-packument",
        "src": src_bad_json,
        "encoding": "identity",
        "cachePath": cacache,
        "deleteSrc": true,
    }));
    assert_eq!(resp["ok"], true, "{resp}");
    assert_eq!(resp["indexed"], false, "{resp}");
    assert!(!src_bad_json.exists());
    assert_eq!(
        fs::read(resp["bodyPath"].as_str().unwrap()).unwrap(),
        b"not-json"
    );
    assert!(!Path::new(resp["indexPath"].as_str().unwrap()).exists());

    // 3. Corrupt gzip -> ok: false with code EDECOMPRESS, src deleted.
    let src_corrupt = tmp.path().join("corrupt.gz");
    fs::write(&src_corrupt, b"\x1f\x8b\x08\x00corrupt").unwrap();
    let resp = worker.call(&json!({
        "id": 3,
        "op": "ingest-packument",
        "src": src_corrupt,
        "encoding": "gzip",
        "cachePath": cacache,
        "deleteSrc": true,
    }));
    assert_eq!(resp["ok"], false, "{resp}");
    assert_eq!(resp["code"], "EDECOMPRESS", "{resp}");
    assert!(!src_corrupt.exists());

    // 4. Unsupported encoding -> ok: false, src deleted.
    let src_br = tmp.path().join("unsupported.br");
    fs::write(&src_br, b"brotli").unwrap();
    let resp = worker.call(&json!({
        "id": 4,
        "op": "ingest-packument",
        "src": src_br,
        "encoding": "br",
        "cachePath": cacache,
        "deleteSrc": true,
    }));
    assert_eq!(resp["ok"], false, "{resp}");
    assert!(!src_br.exists());

    // 5. Missing source and relative path -> ok: false.
    let resp = worker.call(&json!({
        "id": 5,
        "op": "ingest-packument",
        "src": tmp.path().join("does-not-exist.gz"),
        "encoding": "gzip",
        "cachePath": cacache,
    }));
    assert_eq!(resp["ok"], false, "{resp}");

    let resp = worker.call(&json!({
        "id": 6,
        "op": "ingest-packument",
        "src": "relative/path.gz",
        "encoding": "gzip",
        "cachePath": cacache,
    }));
    assert_eq!(resp["ok"], false, "{resp}");

    worker.finish();
}
