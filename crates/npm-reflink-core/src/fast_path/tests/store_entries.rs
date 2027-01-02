use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use crate::{
    eligibility::{InstallCommand, NpmConfig, Plan, PlannedNode, PlannedNodeKind, Platform},
    fast_path::{
        BUNDLED_MISMATCH_REASON, bundled::verify::verify_bundled_store_entries,
        manifest_bins::registry_manifest_bins,
    },
    integrity_lookup::{ManifestBins, ManifestBinsMemo},
    store::{Integrity, Store},
};

#[test]
fn verify_bundled_store_entries_marks_bundlers_mutable_and_detects_mismatches() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    let integrity = Integrity::from_sha512_bytes([0x11; 64]);
    let entry = store
        .ingest_with(&integrity, |staging| {
            fs::create_dir_all(staging.join("node_modules/inner"))?;
            fs::write(
                staging.join("package.json"),
                r#"{"name":"host","version":"1.0.0","bundleDependencies":["inner"]}"#,
            )?;
            fs::write(
                staging.join("node_modules/inner/package.json"),
                r#"{"name":"inner","version":"2.0.0","libc":["glibc"]}"#,
            )?;
            Ok(())
        })
        .unwrap();

    let lockfile_raw = r#"{
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "app", "version": "1.0.0", "dependencies": { "host": "1.0.0" } },
            "node_modules/host": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                "integrity": "sha512-x",
                "bundleDependencies": ["inner"]
            },
            "node_modules/host/node_modules/inner": {
                "version": "2.0.0",
                "inBundle": true
            }
        }
    }"#;

    let make_plan = |child_version: &str| Plan {
        command: InstallCommand::Ci,
        lockfile_version: 3,
        install_strategy: crate::eligibility::InstallStrategy::Hoisted,
        ignore_scripts: false,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: crate::eligibility::Colors::default(),
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        npm_umask: 0o022,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        linked: None,
        nodes: vec![
            PlannedNode {
                path: "node_modules/host".to_owned(),
                name: "host".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    resolved: Some("https://registry.npmjs.org/host/-/host-1.0.0.tgz".to_owned()),
                    integrity: integrity.to_sri(),
                    derived: None,
                },
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: true,
                bins: BTreeMap::new(),
            },
            PlannedNode {
                path: "node_modules/host/node_modules/inner".to_owned(),
                name: "inner".to_owned(),
                version: Some(child_version.to_owned()),
                kind: PlannedNodeKind::Bundled {
                    bundler: "node_modules/host".to_owned(),
                },
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                mutable: false,
                in_bundle: true,
                has_bundle_dependencies: false,
                bins: BTreeMap::new(),
            },
        ],
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        without_sha512: BTreeMap::new(),
        mixed_integrity: BTreeMap::new(),
        edge_names: BTreeMap::new(),
        script_manifests: BTreeMap::new(),
        omitted: Default::default(),
        omitted_links: Default::default(),
        unlisted: Default::default(),
        skipped_link_targets: Default::default(),
        skipped_parent_dirs: Default::default(),
        missing_from_bundles: Default::default(),
        skipped_bundlers: Default::default(),
        left_out_in_tree: Default::default(),
        inert: Default::default(),
        listed_skips: Default::default(),
        marks_bundled_skips: false,
        unpack_skips: Default::default(),
        deprecations: BTreeMap::new(),
        funding: crate::eligibility::FundingCount::default(),
        funding_with_listed_skips: None,
        engine_warnings: Default::default(),
        config_warnings: Vec::new(),
        lockfile_save: None,
        noop_lockfile_save: None,
        resolved_here: None,
        has_unnormalized_bins: false,
        node_constructor_normalizes_bin: false,
        raw_bin_diff_checks: Box::default(),
        orphaned_extraneous: Vec::new(),
        materialize_bin_edits: BTreeMap::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        saves_lockfile: false,
        format_package_lock: true,
        recomputed: Default::default(),
        top_entries: BTreeMap::new(),
        workspace_entry_text: Default::default(),
        built_with_gyp: Default::default(),
        gypfile_false: Default::default(),
    };

    let mut entry_by_path = BTreeMap::new();
    entry_by_path.insert("node_modules/host", &entry);

    let npm = |version: &str| {
        NpmConfig::new(Platform::new("linux", "x64", Some("glibc"))).with_npm_version(version)
    };
    let mut extra_mutable = BTreeSet::new();
    let res = verify_bundled_store_entries(
        &make_plan("2.0.0"),
        lockfile_raw,
        &entry_by_path,
        &mut extra_mutable,
        &npm("10.9.11"),
    );
    assert!(res.is_none(), "expected match, got: {res:?}");
    assert!(
        extra_mutable.contains("node_modules/host"),
        "bundler must be marked mutable on hardlink stores"
    );

    let mut extra_mutable_2 = BTreeSet::new();
    let mismatch = verify_bundled_store_entries(
        &make_plan("9.9.9"),
        lockfile_raw,
        &entry_by_path,
        &mut extra_mutable_2,
        &npm("10.9.11"),
    )
    .expect("expected version mismatch fallback");
    assert!(
        mismatch.starts_with(BUNDLED_MISMATCH_REASON),
        "unexpected mismatch reason: {mismatch}"
    );

    let stale_meta_lockfile = lockfile_raw.replace(
        r#""inBundle": true"#,
        r#""inBundle": true, "dependencies": { "leaf": "^1.0.0" }"#,
    );
    let mut extra_mutable_3 = BTreeSet::new();
    let meta_mismatch = verify_bundled_store_entries(
        &make_plan("2.0.0"),
        &stale_meta_lockfile,
        &entry_by_path,
        &mut extra_mutable_3,
        &npm("10.9.11"),
    )
    .expect("expected metadata mismatch fallback");
    assert!(
        meta_mismatch.starts_with(BUNDLED_MISMATCH_REASON),
        "unexpected metadata mismatch reason: {meta_mismatch}"
    );

    let plan = make_plan("2.0.0");
    let differs = |lockfile: &str, version: &str| {
        let mut mutable = BTreeSet::new();
        verify_bundled_store_entries(&plan, lockfile, &entry_by_path, &mut mutable, &npm(version))
            .is_some()
    };
    let with_libc = lockfile_raw.replace(
        r#""inBundle": true"#,
        r#""inBundle": true, "libc": ["glibc"]"#,
    );
    assert!(!differs(&with_libc, "12.2.3"), "the same `libc`");
    assert!(differs(lockfile_raw, "12.2.3"), "npm would add `libc`");
    assert!(
        !differs(lockfile_raw, "10.9.11"),
        "npm doesn't write `libc`"
    );
}

#[test]
fn registry_manifest_bins_reuse_the_memo_only_for_the_packument_it_was_read_from() {
    use std::io::Write as _;

    use sha1::{Digest as _, Sha1};
    use sha2::Sha512;

    use crate::{
        cacache::{REQUEST_CACHE_KEY_PREFIX, content_path, index_bucket_path},
        eligibility::{InstallCommand, InstallStrategy, Platform, RegistryManifest},
    };

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    let cacache = tmp.path().join("cacache");
    let url = "https://registry.example.test/demo";
    let version = "1.0.0";

    let cache_packument = |bytes: &[u8]| {
        let integrity = Integrity::from_sha512_bytes(Sha512::digest(bytes).into());
        let blob_path = content_path(&cacache, &integrity);
        fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
        fs::write(&blob_path, bytes).unwrap();
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{url}");
        let bucket = index_bucket_path(&cacache, &key);
        fs::create_dir_all(bucket.parent().unwrap()).unwrap();
        let line_json = format!(r#"{{"key":"{key}","integrity":"{integrity}"}}"#);
        let line_hash = format!("{:x}", Sha1::digest(line_json.as_bytes()));
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&bucket)
            .unwrap();
        write!(file, "\n{line_hash}\t{line_json}").unwrap();
        (integrity, blob_path)
    };
    let with_bin = br#"{"versions":{"1.0.0":{"name":"demo","bin":{"demo":"cli.js"}}}}"#;
    let binless = br#"{"versions":{"1.0.0":{"name":"demo"}}}"#;

    let mut registry_manifests = BTreeMap::new();
    registry_manifests.insert(
        "node_modules/demo".to_owned(),
        RegistryManifest {
            package_name: "demo".to_owned(),
            packument_url: Ok(url.to_owned()),
            version: version.to_owned(),
        },
    );
    let plan = Plan {
        command: InstallCommand::Ci,
        lockfile_version: 3,
        install_strategy: InstallStrategy::Hoisted,
        ignore_scripts: false,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: crate::eligibility::Colors::default(),
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        npm_umask: 0o022,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        linked: None,
        nodes: vec![PlannedNode {
            path: "node_modules/demo".to_owned(),
            name: "demo".to_owned(),
            version: Some(version.to_owned()),
            kind: PlannedNodeKind::Package {
                resolved: None,
                integrity: Integrity::from_sha512_bytes([7; 64]).to_sri(),
                derived: None,
            },
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            bins: BTreeMap::new(),
        }],
        prefetch: BTreeMap::new(),
        registry_manifests,
        integrity_fetches: BTreeMap::new(),
        without_sha512: BTreeMap::new(),
        mixed_integrity: BTreeMap::new(),
        edge_names: BTreeMap::new(),
        script_manifests: BTreeMap::new(),
        omitted: Default::default(),
        omitted_links: Default::default(),
        unlisted: Default::default(),
        skipped_link_targets: Default::default(),
        skipped_parent_dirs: Default::default(),
        missing_from_bundles: Default::default(),
        skipped_bundlers: Default::default(),
        left_out_in_tree: Default::default(),
        inert: Default::default(),
        listed_skips: Default::default(),
        marks_bundled_skips: false,
        unpack_skips: Default::default(),
        deprecations: BTreeMap::new(),
        funding: crate::eligibility::FundingCount::default(),
        funding_with_listed_skips: None,
        engine_warnings: Default::default(),
        config_warnings: Vec::new(),
        lockfile_save: None,
        noop_lockfile_save: None,
        resolved_here: None,
        has_unnormalized_bins: false,
        node_constructor_normalizes_bin: false,
        raw_bin_diff_checks: Box::default(),
        orphaned_extraneous: Vec::new(),
        materialize_bin_edits: BTreeMap::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        saves_lockfile: false,
        format_package_lock: true,
        recomputed: Default::default(),
        top_entries: BTreeMap::new(),
        workspace_entry_text: Default::default(),
        built_with_gyp: Default::default(),
        gypfile_false: Default::default(),
    };

    let cli: BTreeSet<String> = ["cli.js".to_owned()].into_iter().collect();
    let bins = |cacache: Option<&Path>| {
        registry_manifest_bins(&plan, &store, cacache)
            .map(|found| found.get("node_modules/demo").cloned())
    };

    let err = bins(Some(&cacache)).unwrap_err();
    assert!(
        err.contains("no cached packument"),
        "unexpected error: {err}"
    );
    let err = bins(None).unwrap_err();
    assert!(err.contains("cache directory is unknown"), "{err}");

    let (first, first_blob) = cache_packument(binless);
    assert_eq!(bins(Some(&cacache)).unwrap(), Some(BTreeSet::new()));
    let memo = ManifestBinsMemo::new(store.root());
    assert_eq!(
        memo.get(url, "1.0.0"),
        Some(ManifestBins {
            targets: BTreeSet::new(),
            packument: Some(first),
        })
    );

    fs::remove_file(&first_blob).unwrap();
    assert_eq!(bins(Some(&cacache)).unwrap(), Some(BTreeSet::new()));

    let (second, second_blob) = cache_packument(with_bin);
    fs::remove_file(&second_blob).unwrap();
    let err = bins(Some(&cacache)).unwrap_err();
    assert!(
        err.contains("content is missing"),
        "unexpected error: {err}"
    );
    assert_eq!(memo.get(url, "1.0.0").unwrap().packument, Some(first));

    fs::write(&second_blob, with_bin).unwrap();
    assert_eq!(bins(Some(&cacache)).unwrap(), Some(cli.clone()));
    assert_eq!(
        memo.get(url, "1.0.0"),
        Some(ManifestBins {
            targets: cli.clone(),
            packument: Some(second),
        })
    );

    fs::write(&second_blob, b"corrupt").unwrap();
    let err = bins(Some(&cacache)).unwrap_err();
    assert!(err.contains("corrupt"), "unexpected error: {err}");

    let empty_cache = tmp.path().join("empty-cacache");
    assert_eq!(bins(Some(&empty_cache)).unwrap(), Some(cli.clone()));
    assert_eq!(bins(None).unwrap(), Some(cli));
}

#[cfg(unix)]
#[test]
fn entries_of_every_lockfile_are_noted_as_in_use() {
    use crate::fast_path::note_entries_in_use;

    let hidden = "node_modules/.package-lock.json";
    let cases: [&[&str]; 4] = [
        &[hidden],
        &["package-lock.json"],
        &["npm-shrinkwrap.json"],
        &["package-lock.json", "npm-shrinkwrap.json"],
    ];
    for lockfiles in cases {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let cwd = tmp.path().join("app");
        fs::create_dir_all(cwd.join("node_modules")).unwrap();
        let ingesting = Store::new(tmp.path().join("store"));
        for (byte, lockfile) in (1..).zip(lockfiles) {
            let integrity = Integrity::from_sha512_bytes([byte; 64]);
            ingesting
                .ingest_with(&integrity, |staging| {
                    fs::create_dir_all(staging)?;
                    fs::write(staging.join("package.json"), "{}")
                })
                .unwrap();
            let lock = serde_json::json!({
                "packages": { "node_modules/dep": { "integrity": integrity.to_string() } }
            });
            fs::write(cwd.join(lockfile), lock.to_string()).unwrap();
        }

        let store = Store::new(tmp.path().join("store"));
        note_entries_in_use(&cwd, &store);

        assert_eq!(store.take_used().len(), lockfiles.len(), "{lockfiles:?}");
    }
}
