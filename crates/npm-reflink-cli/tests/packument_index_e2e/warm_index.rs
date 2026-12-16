use super::*;

#[test]
fn js_blake3_in_hook_matches_rust_blake3_across_chunk_boundaries() {
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(&scratch.path().join("home"));
    let loader = fs::read_to_string(&hook).unwrap();
    let main = loader
        .lines()
        .find_map(|line| line.strip_prefix("const MAIN_MODULE = \""))
        .and_then(|rest| rest.strip_suffix("\";"))
        .expect("the loader names its main module");
    let main_module = hook.with_file_name(main);

    let sizes: &[usize] = &[
        0, 1, 63, 64, 65, 1023, 1024, 1025, 2047, 2048, 2049, 3073, 10_000,
    ];
    let raw_versions: Vec<String> = sizes
        .iter()
        .map(|&n| format!("{{\"version\":\"1.0.0\",\"p\":\"{}\"}}", "a".repeat(n)))
        .collect();
    let script = "const { blake3Base64 } = require(process.argv[1]);\n\
         const inputs = JSON.parse(process.argv[2]);\n\
         process.stdout.write(JSON.stringify(inputs.map((s) => blake3Base64(Buffer.from(s, 'utf8')))));\n";
    let output = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .arg("-e")
        .arg(script)
        .arg(&main_module)
        .arg(serde_json::to_string(&raw_versions).unwrap())
        .output()
        .unwrap();
    assert_ok(&output, "node blake3 verification");
    let js_hashes: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(js_hashes.len(), sizes.len());

    for ((n, raw_version), js) in sizes.iter().zip(&raw_versions).zip(&js_hashes) {
        let pack = format!("{{\"name\":\"t\",\"versions\":{{\"1.0.0\":{raw_version}}}}}");
        let digest: [u8; 64] = Sha512::digest(pack.as_bytes()).into();
        let idx = build_from_bytes(Integrity::from_sha512_bytes(digest), pack.as_bytes()).unwrap();
        let ver = &idx.versions.unwrap()[0];
        assert_eq!(
            js, &ver.blake3_b64,
            "JS vs Rust BLAKE3 mismatch for payload size {n}"
        );
    }
}

#[test]
fn warm_unlocked_install_add_and_update_use_packument_index_and_match_vanilla() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("main");

    let v_warm = f.project("v-warm", json!({ "alpha": "^1.0.0" }));
    let v_out1 = f.vanilla(&v_warm, &vanilla_cache, INSTALL);
    assert_ok(&v_out1, "vanilla warm");

    let h_cold = f.project("h-cold", json!({ "alpha": "^1.0.0" }));
    let h_out1 = f.hooked(&h_cold, &hook_cache, &store, INSTALL);
    assert_ok(&h_out1, "hook cold");
    wait_for_packument_indexes(&store, 3);

    f.registry.take_requests();
    let v_nolock = f.project("v-nolock", json!({ "alpha": "^1.0.0" }));
    let v_out2 = f.vanilla(&v_nolock, &vanilla_cache, INSTALL);
    assert_ok(&v_out2, "vanilla warm-nolock");
    let vanilla_reqs = f.registry.take_requests();

    let h_nolock = f.project("h-nolock", json!({ "alpha": "^1.0.0" }));
    let h_out2 = f.hooked(&h_nolock, &hook_cache, &store, INSTALL);
    assert_ok(&h_out2, "hook warm-nolock");
    let hook_reqs = f.registry.take_requests();

    assert_eq!(
        hook_reqs, vanilla_reqs,
        "warm install must make same registry requests"
    );
    let h_err2 = stderr_str(&h_out2);
    let stats = parse_packument_stats(&h_err2).expect("packument index debug stats");
    assert_eq!(
        stats,
        (3, 0, 0),
        "expected 3 index hits, 0 misses, 0 fallbacks:\n{h_err2}"
    );

    assert_install_parity(&v_nolock, &h_nolock, "warm unlocked install");
    assert_eq!(
        h_err2
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        stderr_str(&v_out2)
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        "npm stderr lines (including deprecation warnings) must match plain npm:\n{h_err2}"
    );
    assert!(
        h_err2.contains("old-dep@1.0.0: use new-dep instead"),
        "expected deprecation warning in stderr:\n{h_err2}"
    );

    let h_quiet = f.project("h-quiet", json!({ "alpha": "^1.0.0" }));
    let mut quiet_cmd = f.hooked_cmd(&h_quiet, &hook_cache, &store, INSTALL);
    quiet_cmd.env_remove("NPM_REFLINK_DEBUG");
    let h_quiet_out = quiet_cmd.output().unwrap();
    assert_ok(&h_quiet_out, "hook quiet warm-nolock");
    assert_eq!(
        stderr_str(&h_quiet_out),
        stderr_str(&v_out2),
        "non-debug stderr must match plain npm byte-for-byte"
    );

    let v_add = f.vanilla(&v_nolock, &vanilla_cache, ADD_EXTRA);
    assert_ok(&v_add, "vanilla npm install extra");
    let h_add = f.hooked(&h_nolock, &hook_cache, &store, ADD_EXTRA);
    assert_ok(&h_add, "hook npm install extra");
    assert_install_parity(&v_nolock, &h_nolock, "npm install extra");
    wait_for_packument_indexes(&store, 4);

    let v_upd = f.project("v-upd", json!({ "alpha": "^1.0.0" }));
    let h_upd = f.project("h-upd", json!({ "alpha": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&v_upd, &vanilla_cache, INSTALL),
        "vanilla upd init",
    );
    assert_ok(
        &f.hooked(&h_upd, &hook_cache, &store, INSTALL),
        "hook upd init",
    );
    for dir in [&v_upd, &h_upd] {
        let mut pkg: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
        pkg["dependencies"]["extra"] = json!("^1.0.0");
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
    }
    assert_ok(
        &f.vanilla(&v_upd, &vanilla_cache, INSTALL),
        "vanilla out-of-date lockfile",
    );
    let h_upd_out = f.hooked(&h_upd, &hook_cache, &store, INSTALL);
    assert_ok(&h_upd_out, "hook out-of-date lockfile");
    let upd_err = stderr_str(&h_upd_out);
    let upd_stats = parse_packument_stats(&upd_err).expect("packument index stats on update");
    assert!(
        upd_stats.0 >= 1 && upd_stats.1 == 0 && upd_stats.2 == 0,
        "{upd_err}"
    );
    assert_install_parity(&v_upd, &h_upd, "out-of-date lockfile");
}

#[test]
fn revalidated_304_hits_index_and_republish_200_never_uses_old_index() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("reval");

    let v_init = f.project("v-init", json!({ "beta": "^1.0.0" }));
    assert_ok(&f.vanilla(&v_init, &vanilla_cache, INSTALL), "vanilla init");
    let h_init = f.project("h-init", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked(&h_init, &hook_cache, &store, INSTALL),
        "hook init",
    );
    wait_for_packument_indexes(&store, 1);

    f.registry.take_requests();
    let v_304 = f.project("v-304", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&v_304, &vanilla_cache, PREFER_ONLINE),
        "vanilla 304",
    );
    let v_reqs = f.registry.take_requests();

    let h_304 = f.project("h-304", json!({ "beta": "^1.0.0" }));
    let h_304_out = f.hooked(&h_304, &hook_cache, &store, PREFER_ONLINE);
    assert_ok(&h_304_out, "hook 304");
    let h_reqs = f.registry.take_requests();
    let packument_reqs = |reqs: &[(String, Option<String>, u16)]| {
        reqs.iter()
            .filter(|(p, _, _)| !p.ends_with(".tgz"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        packument_reqs(&h_reqs),
        packument_reqs(&v_reqs),
        "304 packument revalidation requests must match vanilla"
    );
    assert!(
        h_reqs
            .iter()
            .any(|(p, _, status)| p == "/beta" && *status == 304),
        "expected 304 for /beta, got {h_reqs:?}"
    );
    let err_304 = stderr_str(&h_304_out);
    assert_eq!(
        parse_packument_stats(&err_304),
        Some((1, 0, 0)),
        "{err_304}"
    );

    let (tgz, integrity, mut mani_120) = make_pkg_tarball("beta", "1.2.0", &json!({}), &[]);
    let path_120 = "/beta/-/beta-1.2.0.tgz";
    mani_120["dist"] = json!({
        "tarball": format!("{}{path_120}", f.registry.base_url()),
        "integrity": integrity.to_sri(),
    });
    f.registry.set_route(
        path_120,
        RouteEntry {
            body: tgz,
            etag: "\"beta-1.2.0\"".to_owned(),
        },
    );
    let old_pack: Value =
        serde_json::from_slice(&f.registry.routes.lock().unwrap().get("/beta").unwrap().body)
            .unwrap();
    let mut new_pack = old_pack;
    new_pack["versions"]["1.2.0"] = mani_120;
    new_pack["dist-tags"]["latest"] = json!("1.2.0");
    new_pack["time"]["1.2.0"] = json!("2025-01-01T00:00:00.000Z");
    f.registry.set_route(
        "/beta",
        RouteEntry {
            body: serde_json::to_vec(&new_pack).unwrap(),
            etag: "\"beta-v2\"".to_owned(),
        },
    );

    let v_200 = f.project("v-200", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&v_200, &vanilla_cache, PREFER_ONLINE),
        "vanilla 200 republish",
    );
    let h_200 = f.project("h-200", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked(&h_200, &hook_cache, &store, PREFER_ONLINE),
        "hook 200 republish",
    );
    let lock_h = fs::read_to_string(h_200.join("package-lock.json")).unwrap();
    let lock_v = fs::read_to_string(v_200.join("package-lock.json")).unwrap();
    assert_eq!(lock_h, lock_v);
    assert!(lock_h.contains("\"version\": \"1.2.0\""), "{lock_h}");

    wait_for_packument_indexes(&store, 2);
    let h_after = f.project("h-after", json!({ "beta": "^1.0.0" }));
    let h_after_out = f.hooked(&h_after, &hook_cache, &store, INSTALL);
    assert_ok(&h_after_out, "hook after republish");
    assert_eq!(
        parse_packument_stats(&stderr_str(&h_after_out)),
        Some((1, 0, 0))
    );
    assert_eq!(
        fs::read_to_string(h_after.join("package-lock.json")).unwrap(),
        lock_v
    );
}

#[test]
fn fallbacks_recover_from_a_corrupt_index_and_a_corrupt_body() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("fallbacks");

    let v_base = f.project("v-base", json!({ "beta": "^1.0.0" }));
    assert_ok(&f.vanilla(&v_base, &vanilla_cache, INSTALL), "vanilla base");
    let h_prewarm = f.project("h-prewarm", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&h_prewarm, &hook_cache, INSTALL),
        "prewarm hook_cache with vanilla",
    );
    let expected_lock = fs::read_to_string(v_base.join("package-lock.json")).unwrap();

    let h_miss = f.project("h-miss", json!({ "beta": "^1.0.0" }));
    let out_miss = f.hooked(&h_miss, &hook_cache, &store, INSTALL);
    assert_ok(&out_miss, "missing index");
    let err_miss = stderr_str(&out_miss);
    assert_eq!(
        parse_packument_stats(&err_miss),
        Some((0, 1, 0)),
        "{err_miss}"
    );
    assert_eq!(
        fs::read_to_string(h_miss.join("package-lock.json")).unwrap(),
        expected_lock
    );
    let index_files = wait_for_packument_indexes(&store, 1);
    let idx_path = index_files[0].clone();

    fs::write(&idx_path, b"{\"v\":1,\"truncated").unwrap();
    let h_trunc = f.project("h-trunc", json!({ "beta": "^1.0.0" }));
    let out_trunc = f.hooked(&h_trunc, &hook_cache, &store, INSTALL);
    assert_ok(&out_trunc, "truncated index");
    let err_trunc = stderr_str(&out_trunc);
    assert_eq!(
        parse_packument_stats(&err_trunc),
        Some((0, 0, 1)),
        "{err_trunc}"
    );
    assert_eq!(
        fs::read_to_string(h_trunc.join("package-lock.json")).unwrap(),
        expected_lock
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let valid_json: Value = loop {
        if let Ok(raw) = fs::read(&idx_path)
            && let Ok(v) = serde_json::from_slice::<Value>(&raw)
        {
            break v;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for rebuilt index"
        );
        thread::sleep(Duration::from_millis(20));
    };

    let integrity = Integrity::parse(valid_json["integrity"].as_str().unwrap()).unwrap();
    let vanilla_body = content_path(&vanilla_cache.join("_cacache"), &integrity);
    let hook_body = content_path(&hook_cache.join("_cacache"), &integrity);
    assert!(vanilla_body.is_file() && hook_body.is_file());
    let raw_body = fs::read(&hook_body).unwrap();
    let idx_rebuilt: Value = serde_json::from_slice(&fs::read(&idx_path).unwrap()).unwrap();
    let last_entry = idx_rebuilt["versions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_array()
        .unwrap();
    let slice_start = usize::try_from(last_entry[1].as_u64().unwrap()).unwrap();
    let mut corrupted_body = raw_body.clone();
    corrupted_body[slice_start + 1] ^= 0x01;
    assert_eq!(corrupted_body.len(), raw_body.len());
    fs::write(&hook_body, &corrupted_body).unwrap();

    fs::write(&vanilla_body, &corrupted_body).unwrap();

    let v_corrupt = f.project("v-corrupt", json!({ "beta": "^1.0.0" }));
    let h_corrupt = f.project("h-corrupt", json!({ "beta": "^1.0.0" }));
    let v_corrupt_out = f.vanilla(&v_corrupt, &vanilla_cache, INSTALL);
    let h_corrupt_out = f.hooked_no_resolve_prefetch(&h_corrupt, &hook_cache, &store, INSTALL);
    assert_eq!(
        h_corrupt_out.status.code(),
        v_corrupt_out.status.code(),
        "same-length body corruption exit code must match plain npm\nvanilla:\n{}\nhook:\n{}",
        stderr_str(&v_corrupt_out),
        stderr_str(&h_corrupt_out),
    );
    let err_corrupt = stderr_str(&h_corrupt_out);
    assert!(
        err_corrupt.contains("EINTEGRITY"),
        "expected EINTEGRITY on same-length body corruption:\n{err_corrupt}"
    );
    assert!(!idx_path.exists(), "corrupt body must unlink stale index");
    assert!(!hook_body.exists(), "corrupt body must unlink corrupt blob");

    let h_corrupt_recover = f.project("h-corrupt-recover", json!({ "beta": "^1.0.0" }));
    let out_corrupt_recover =
        f.hooked_no_resolve_prefetch(&h_corrupt_recover, &hook_cache, &store, INSTALL);
    assert_ok(
        &out_corrupt_recover,
        "first-try recovery after same-length body corruption",
    );
    assert_eq!(
        fs::read_to_string(h_corrupt_recover.join("package-lock.json")).unwrap(),
        expected_lock
    );
}
