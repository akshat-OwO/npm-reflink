use super::*;

type EncodedRoute = (&'static str, Option<&'static str>, Vec<u8>);

fn encoded_registry(
    build: impl FnOnce(&str) -> BTreeMap<String, EncodedRoute>,
) -> LocalTarballRegistry {
    LocalTarballRegistry::serve_http(|base| {
        let routes = build(base);
        move |path: &str, _req: &str| {
            let (status, encoding, body) = routes.get(path)?;
            let mut headers = vec![
                ("ETag", format!("\"{path}\"")),
                ("Cache-Control", "public, max-age=300".to_owned()),
            ];
            if let Some(encoding) = encoding {
                headers.push(("Content-Encoding", (*encoding).to_owned()));
            }
            let content_type = if path.ends_with(".tgz") {
                "application/octet-stream"
            } else {
                "application/json"
            };
            Some(HttpReply {
                status,
                content_type: Some(content_type),
                headers,
                body: body.clone(),
            })
        }
    })
}

fn gzipped_package(
    base: &str,
    name: &str,
    version: &str,
    fields: &Value,
    pack_body: impl FnOnce(Vec<u8>) -> Vec<u8>,
) -> [(String, EncodedRoute); 2] {
    let (tgz, integrity, mut mani) = make_pkg_tarball(name, version, fields, &[]);
    let tarball = format!("/{name}/-/{name}-{version}.tgz");
    mani["dist"] = json!({
        "tarball": format!("{base}{tarball}"),
        "integrity": integrity.to_sri(),
    });
    let pack = serde_json::to_vec(&json!({
        "_id": name,
        "name": name,
        "dist-tags": { "latest": version },
        "time": { version: "2024-01-01T00:00:00.000Z" },
        "versions": { version: mani },
    }))
    .unwrap();
    [
        (
            format!("/{name}"),
            ("200 OK", Some("gzip"), pack_body(gzip_payload(&pack))),
        ),
        (tarball, ("200 OK", None, tgz)),
    ]
}

fn hooked_install(
    dir: &Path,
    scratch: &Path,
    cache: &Path,
    store: &Path,
    hook: &Path,
    registry: &LocalTarballRegistry,
    extra: &[&str],
) -> Output {
    hooked_npm_cmd(dir, scratch, cache, store, hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_NATIVE_FETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("NPM_REFLINK_RESOLVER", "0")
        .env("npm_config_registry", registry.url(""))
        .args(["install", "--no-audit", "--no-fund"])
        .args(extra)
        .output()
        .unwrap()
}

fn vanilla_install(
    dir: &Path,
    scratch: &Path,
    cache: &Path,
    registry: &LocalTarballRegistry,
    extra: &[&str],
) -> Output {
    isolated_npm_cmd(dir, scratch, cache)
        .env("npm_config_registry", registry.url(""))
        .args(["install", "--no-audit", "--no-fund"])
        .args(extra)
        .output()
        .unwrap()
}

fn gzip_payload(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

fn parse_ingested_count(stderr: &str) -> usize {
    stderr
        .lines()
        .find(|l| l.contains("packument index: hits="))
        .and_then(|line| line.split("ingested=").nth(1))
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

#[test]
fn cold_gzipped_packuments_ingest_through_worker_match_vanilla_and_feed_offline_npm() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let registry = encoded_registry(|base| {
        let alpha_deps = json!({ "dependencies": { "beta": "^1.0.0" } });
        gzipped_package(base, "alpha", "1.0.0", &alpha_deps, |b| b)
            .into_iter()
            .chain(gzipped_package(base, "beta", "1.1.0", &json!({}), |b| b))
            .collect()
    });
    let make_proj = |label: &str| {
        let dir = tmp.path().join(label);
        write_json_file(
            &dir.join("package.json"),
            &json!({
                "name": "cold-gzip-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": { "alpha": "^1.0.0" },
            }),
        );
        dir
    };
    let h_cache = tmp.path().join("h-cache");
    let store = tmp.path().join("store");

    let v_dir = make_proj("v-cold");
    let v_out = vanilla_install(
        &v_dir,
        tmp.path(),
        &tmp.path().join("v-cache"),
        &registry,
        &[],
    );
    assert_ok(&v_out, "vanilla cold gzip");

    let h_dir = make_proj("h-cold");
    let h_out = hooked_install(&h_dir, tmp.path(), &h_cache, &store, &hook, &registry, &[]);
    assert_ok(&h_out, "hooked cold gzip");
    let h_err = stderr_str(&h_out);
    assert_eq!(
        parse_ingested_count(&h_err),
        2,
        "expected both cold gzipped packuments ingested via Rust worker:\n{h_err}"
    );
    assert_eq!(packument_index_files(&store).len(), 2);
    for file in ["package-lock.json", "node_modules/.package-lock.json"] {
        assert_eq!(
            fs::read_to_string(h_dir.join(file)).unwrap(),
            fs::read_to_string(v_dir.join(file)).unwrap(),
            "{file}"
        );
    }

    let offline_dir = make_proj("offline-plain");
    let offline_out = vanilla_install(
        &offline_dir,
        tmp.path(),
        &h_cache,
        &registry,
        &["--offline"],
    );
    assert_ok(
        &offline_out,
        "offline plain npm with rust-populated cacache",
    );
    assert_eq!(
        fs::read_to_string(offline_dir.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
    );

    let warm_dir = make_proj("h-warm");
    let warm_out = hooked_install(
        &warm_dir,
        tmp.path(),
        &h_cache,
        &store,
        &hook,
        &registry,
        &[],
    );
    assert_ok(&warm_out, "hooked warm after cold gzip ingest");
    let warm_err = stderr_str(&warm_out);
    assert_eq!(
        parse_packument_stats(&warm_err),
        Some((2, 0, 0)),
        "expected 2 index hits on warm follow-up:\n{warm_err}"
    );

    let leftovers: Vec<_> = fs::read_dir(h_cache.join("_cacache/tmp"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("npm-reflink-pk-")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "leftover packument tmp files: {leftovers:?}"
    );
}

#[test]
fn cold_packument_compressed_errors_and_truncated_gzip_match_vanilla() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let denied_msg = "blocked by gzip registry policy";
    let registry = encoded_registry(|base| {
        let denied = serde_json::to_vec(&json!({ "error": denied_msg })).unwrap();
        let truncate = |gz: Vec<u8>| gz[..gz.len() - 8].to_vec();
        let mut routes: BTreeMap<String, EncodedRoute> =
            gzipped_package(base, "trunc-gz-pkg", "1.0.0", &json!({}), truncate).into();
        routes.insert(
            "/denied-gzip".to_owned(),
            ("403 Forbidden", Some("gzip"), gzip_payload(&denied)),
        );
        routes
    });
    let make_proj = |label: &str, dep: &str| {
        let dir = tmp.path().join(label);
        write_json_file(
            &dir.join("package.json"),
            &json!({
                "name": "cold-error-parity-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": { dep: "^1.0.0" },
            }),
        );
        dir
    };
    let run_both = |label: &str, dep: &str| {
        let v_dir = make_proj(&format!("v-{label}"), dep);
        let h_dir = make_proj(&format!("h-{label}"), dep);
        let v_out = vanilla_install(
            &v_dir,
            tmp.path(),
            &tmp.path().join(format!("vc-{label}")),
            &registry,
            &[],
        );
        let h_out = hooked_install(
            &h_dir,
            tmp.path(),
            &tmp.path().join(format!("hc-{label}")),
            &tmp.path().join(format!("store-{label}")),
            &hook,
            &registry,
            &[],
        );
        (v_dir, v_out, h_dir, h_out)
    };

    let (_, v_out, _, h_out) = run_both("denied", "denied-gzip");
    assert!(!v_out.status.success(), "vanilla 403 must fail");
    assert_eq!(h_out.status.code(), v_out.status.code(), "403 exit code");
    for (who, out) in [("vanilla", &v_out), ("hooked", &h_out)] {
        let err = stderr_str(out);
        assert!(
            err.contains(denied_msg),
            "{who} stderr lost registry error {denied_msg:?}:\n{err}"
        );
    }

    let (v_dir, v_out, h_dir, h_out) = run_both("trunc", "trunc-gz-pkg");
    assert_ok(&v_out, "vanilla truncated gzip footer");
    assert_ok(&h_out, "hooked truncated gzip footer");
    assert_eq!(
        fs::read_to_string(h_dir.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
        "truncated gzip footer lockfile mismatch"
    );
}
