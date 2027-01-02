use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

use npm_reflink_testing::TempDir;

use crate::{
    eligibility::{
        InstallCommand, InstallStrategy, NpmConfig, Plan, PlannedNode, PlannedNodeKind, Platform,
    },
    fast_path::{
        in_place::plan_in_place,
        materializer::{PackageMaterializer, SwapHandle},
        noop::build_noop_or_fallback,
        options::{FastPathOptions, PhaseTimings},
        prefetch_session::can_stage_early,
        result::FastPathStatus,
        scripts::{LifecycleEvent, ScriptPlanOutcome, plan::resolve_plan_scripts},
    },
    lockfile::{Manifest, ProjectManifests},
    policy::ScriptPolicy,
    store::{Integrity, Store, StoreEntry},
    umask::Umask,
};

struct RecordingMaterializer {
    hardlinks_enabled: bool,
    recorded_mutable: Mutex<Vec<(String, bool)>>,
}

impl RecordingMaterializer {
    fn new(hardlinks_enabled: bool) -> Self {
        Self {
            hardlinks_enabled,
            recorded_mutable: Mutex::new(Vec::new()),
        }
    }
}

impl PackageMaterializer for RecordingMaterializer {
    fn materialize_package(
        &self,
        _entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        _npm_umask: Umask,
    ) -> io::Result<()> {
        let name = dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        self.recorded_mutable.lock().unwrap().push((name, mutable));
        fs::create_dir_all(dst)
    }

    fn hardlinks_enabled(&self) -> bool {
        self.hardlinks_enabled
    }

    fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
        unreachable!()
    }

    fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
        unreachable!()
    }

    fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
        Err(io::Error::new(io::ErrorKind::WouldBlock, "lock-reached"))
    }

    fn stage_swap(
        &self,
        _staging: &Path,
        _target: &Path,
        _preserve_dot_entries: bool,
        _touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        unreachable!()
    }

    fn stage_remove(
        &self,
        _target: &Path,
        _preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        unreachable!()
    }

    fn commit_swap(&self, _handle: SwapHandle) -> io::Result<()> {
        unreachable!()
    }

    fn rollback_swap(&self, _handle: SwapHandle) -> io::Result<()> {
        unreachable!()
    }

    fn abort_staging(&self, _staging: &Path) -> io::Result<()> {
        unreachable!()
    }

    fn sweep_stale_siblings(&self, _target: &Path) -> io::Result<usize> {
        unreachable!()
    }

    fn umask(&self) -> Umask {
        Umask::new(0o022)
    }
}

pub(super) fn linked_fixture(
    tmp: &TempDir,
    rel_target: &str,
    pkg_name: &str,
    pkg_scripts: serde_json::Value,
    register_workspace: bool,
    include_dep: bool,
) -> (
    Plan,
    ProjectManifests<'static>,
    Store,
    BTreeMap<Integrity, StoreEntry>,
) {
    let cwd = tmp.path();
    let target_dir = cwd.join(rel_target);
    fs::create_dir_all(&target_dir).unwrap();
    let pkg_json = serde_json::json!({
        "name": pkg_name,
        "version": "1.0.0",
        "scripts": pkg_scripts,
    });
    fs::write(target_dir.join("package.json"), pkg_json.to_string()).unwrap();

    let mut manifests = ProjectManifests::default();
    if register_workspace {
        let ws_manifest = Manifest::parse(&pkg_json.to_string()).unwrap().into_owned();
        manifests
            .workspaces
            .insert(rel_target.to_owned(), ws_manifest);
    }

    let store = Store::new(cwd.join("store"));
    let mut entries = BTreeMap::new();
    let mut nodes = vec![PlannedNode {
        path: format!("node_modules/{pkg_name}"),
        name: pkg_name.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Link {
            link_target: rel_target.to_owned(),
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: BTreeMap::new(),
    }];

    if include_dep {
        let integrity = Integrity::from_sha512_bytes([7; 64]);
        let entry = store
            .ingest_with(&integrity, |dst| {
                fs::create_dir_all(dst)?;
                fs::write(
                    dst.join("package.json"),
                    serde_json::json!({
                        "name": "dep",
                        "version": "1.0.0",
                        "scripts": { "postinstall": "echo dep" },
                    })
                    .to_string(),
                )?;
                Ok(())
            })
            .unwrap();
        entries.insert(integrity, entry);
        nodes.push(PlannedNode {
            path: "node_modules/dep".to_owned(),
            name: "dep".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: integrity.to_sri(),
                resolved: None,
                derived: None,
            },
            mutable: true,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        });
    }

    let plan = Plan {
        command: InstallCommand::Install,
        lockfile_version: 3,
        install_strategy: InstallStrategy::Hoisted,
        ignore_scripts: true,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: crate::eligibility::Colors::default(),
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("linux", "x64", Some("glibc")),
        nodes,
        linked: None,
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

    (plan, manifests, store, entries)
}

fn ws_fixture(
    tmp: &TempDir,
    ws_scripts: serde_json::Value,
    include_dep: bool,
) -> (
    Plan,
    ProjectManifests<'static>,
    Store,
    BTreeMap<Integrity, StoreEntry>,
) {
    linked_fixture(tmp, "packages/ws", "ws", ws_scripts, true, include_dep)
}

pub(super) fn opts_for(cwd: &Path, npm_major: u32) -> FastPathOptions {
    FastPathOptions {
        cwd: cwd.to_path_buf(),
        npm_major: Some(npm_major),
        command: Some("install".to_owned()),
        npm_argv: vec!["--ignore-scripts".to_owned()],
        platform: Platform::new("linux", "x64", Some("glibc")),
        env: BTreeMap::new(),
        home: None,
        runtime: None,
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
        confirmed_by_npm: false,
    }
}

#[test]
fn resolve_plan_scripts_runs_only_workspace_prepare_under_ignore_scripts_on_npm_10() {
    let tmp = TempDir::new().unwrap();
    let (plan, manifests, store, entries) = ws_fixture(
        &tmp,
        serde_json::json!({
            "prepare": "echo prep",
            "postinstall": "echo post",
        }),
        true,
    );
    let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
    let root = Manifest::default();
    let git = BTreeSet::new();
    let lock_raw = r#"{"lockfileVersion":3,"packages":{}}"#;

    let policy_10 = ScriptPolicy::resolve(10, &root, &config, &["--ignore-scripts"]);
    let outcome_10 = resolve_plan_scripts(
        tmp.path(),
        &plan,
        lock_raw,
        &git,
        &manifests,
        &entries,
        &store,
        &policy_10,
        10,
        &config,
        false,
    )
    .unwrap();
    let ScriptPlanOutcome::Ready(resolved_10) = outcome_10 else {
        panic!("expected Ready on npm 10");
    };
    assert_eq!(resolved_10.script_plan.len(), 1);
    assert_eq!(resolved_10.script_plan[0].location, "node_modules/ws");
    assert_eq!(resolved_10.script_plan[0].event, LifecycleEvent::Prepare);
    assert!(resolved_10.script_plan[0].is_workspace);
    assert!(resolved_10.mutable_paths.is_empty());

    let policy_11 = ScriptPolicy::resolve(11, &root, &config, &["--ignore-scripts"]);
    let outcome_11 = resolve_plan_scripts(
        tmp.path(),
        &plan,
        lock_raw,
        &git,
        &manifests,
        &entries,
        &store,
        &policy_11,
        11,
        &config,
        false,
    )
    .unwrap();
    let ScriptPlanOutcome::Ready(resolved_11) = outcome_11 else {
        panic!("expected Ready on npm 11");
    };
    assert!(resolved_11.script_plan.is_empty());
}

#[test]
fn noop_plans_only_workspace_prepare_under_ignore_scripts_on_npm_10() {
    let tmp = TempDir::new().unwrap();
    let (plan, manifests, _store, _entries) = ws_fixture(
        &tmp,
        serde_json::json!({
            "prepare": "echo prep",
            "postinstall": "echo post",
        }),
        false,
    );
    let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
    let root = Manifest::default();
    let timings = PhaseTimings::default();

    let policy_10 = ScriptPolicy::resolve(10, &root, &config, &["--ignore-scripts"]);
    let res_10 = build_noop_or_fallback(
        &opts_for(tmp.path(), 10),
        &plan,
        "",
        &manifests,
        &policy_10,
        10,
        &timings,
        Instant::now(),
        None,
    )
    .unwrap();
    assert_eq!(res_10.status, FastPathStatus::Noop);
    assert_eq!(res_10.script_plan.len(), 1);
    assert_eq!(res_10.script_plan[0].event, LifecycleEvent::Prepare);
    assert!(res_10.script_plan[0].is_workspace);

    let policy_11 = ScriptPolicy::resolve(11, &root, &config, &["--ignore-scripts"]);
    let res_11 = build_noop_or_fallback(
        &opts_for(tmp.path(), 11),
        &plan,
        "",
        &manifests,
        &policy_11,
        11,
        &timings,
        Instant::now(),
        None,
    )
    .unwrap();
    assert_eq!(res_11.status, FastPathStatus::Noop);
    assert!(res_11.script_plan.is_empty());
}

#[test]
fn can_stage_early_and_plan_in_place_respect_npm_10_ignored_prepare() {
    let tmp_with = TempDir::new().unwrap();
    let (plan_with, manifests_with, _store, _entries) = ws_fixture(
        &tmp_with,
        serde_json::json!({ "prepare": "echo prep" }),
        false,
    );
    assert!(!can_stage_early(
        tmp_with.path(),
        &plan_with,
        &manifests_with,
        10
    ));
    assert!(can_stage_early(
        tmp_with.path(),
        &plan_with,
        &manifests_with,
        11
    ));

    let tmp_without = TempDir::new().unwrap();
    let (plan_without, manifests_without, _store, _entries) = ws_fixture(
        &tmp_without,
        serde_json::json!({ "postinstall": "echo post" }),
        false,
    );
    assert!(can_stage_early(
        tmp_without.path(),
        &plan_without,
        &manifests_without,
        10
    ));

    let materializer = RecordingMaterializer::new(true);
    let err_10 = plan_in_place(
        &opts_for(tmp_with.path(), 10),
        &plan_with,
        &manifests_with,
        &materializer,
    )
    .err()
    .unwrap();
    assert!(err_10.contains("`prepare` in linked folders"), "{err_10}");

    let err_11 = plan_in_place(
        &opts_for(tmp_with.path(), 11),
        &plan_with,
        &manifests_with,
        &materializer,
    )
    .err()
    .unwrap();
    assert!(err_11.contains("lock-reached"), "{err_11}");
}

#[test]
fn non_workspace_file_link_prepare_follows_npm_10_rules_everywhere() {
    let tmp = TempDir::new().unwrap();
    let (plan, manifests, store, entries) = linked_fixture(
        &tmp,
        "local",
        "local",
        serde_json::json!({
            "prepare": "echo local-prep",
            "postinstall": "echo local-post",
        }),
        false,
        true,
    );
    assert!(manifests.workspaces.is_empty());

    let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
    let root = Manifest::default();
    let git = BTreeSet::new();
    let lock_raw = r#"{"lockfileVersion":3,"packages":{}}"#;
    let timings = PhaseTimings::default();

    let policy_10 = ScriptPolicy::resolve(10, &root, &config, &["--ignore-scripts"]);
    let outcome_10 = resolve_plan_scripts(
        tmp.path(),
        &plan,
        lock_raw,
        &git,
        &manifests,
        &entries,
        &store,
        &policy_10,
        10,
        &config,
        false,
    )
    .unwrap();
    let ScriptPlanOutcome::Ready(resolved_10) = outcome_10 else {
        panic!("expected Ready on npm 10");
    };
    assert_eq!(resolved_10.script_plan.len(), 1);
    assert_eq!(resolved_10.script_plan[0].cwd_rel, "local");
    assert_eq!(resolved_10.script_plan[0].location, "node_modules/local");
    assert_eq!(resolved_10.script_plan[0].event, LifecycleEvent::Prepare);
    assert!(resolved_10.script_plan[0].is_workspace);
    assert!(resolved_10.mutable_paths.is_empty());

    let policy_11 = ScriptPolicy::resolve(11, &root, &config, &["--ignore-scripts"]);
    let outcome_11 = resolve_plan_scripts(
        tmp.path(),
        &plan,
        lock_raw,
        &git,
        &manifests,
        &entries,
        &store,
        &policy_11,
        11,
        &config,
        false,
    )
    .unwrap();
    let ScriptPlanOutcome::Ready(resolved_11) = outcome_11 else {
        panic!("expected Ready on npm 11");
    };
    assert!(resolved_11.script_plan.is_empty());

    let res_10 = build_noop_or_fallback(
        &opts_for(tmp.path(), 10),
        &plan,
        "",
        &manifests,
        &policy_10,
        10,
        &timings,
        Instant::now(),
        None,
    )
    .unwrap();
    assert_eq!(res_10.status, FastPathStatus::Noop);
    assert_eq!(res_10.script_plan.len(), 1);
    assert_eq!(res_10.script_plan[0].cwd_rel, "local");
    assert_eq!(res_10.script_plan[0].location, "node_modules/local");
    assert_eq!(res_10.script_plan[0].event, LifecycleEvent::Prepare);
    assert!(res_10.script_plan[0].is_workspace);

    let res_11 = build_noop_or_fallback(
        &opts_for(tmp.path(), 11),
        &plan,
        "",
        &manifests,
        &policy_11,
        11,
        &timings,
        Instant::now(),
        None,
    )
    .unwrap();
    assert_eq!(res_11.status, FastPathStatus::Noop);
    assert!(res_11.script_plan.is_empty());

    assert!(!can_stage_early(tmp.path(), &plan, &manifests, 10));
    assert!(can_stage_early(tmp.path(), &plan, &manifests, 11));

    let tmp_post = TempDir::new().unwrap();
    let (plan_post, manifests_post, _store_post, _entries_post) = linked_fixture(
        &tmp_post,
        "local",
        "local",
        serde_json::json!({ "postinstall": "echo local-post" }),
        false,
        false,
    );
    assert!(can_stage_early(
        tmp_post.path(),
        &plan_post,
        &manifests_post,
        10
    ));

    let materializer = RecordingMaterializer::new(true);
    let err_10 = plan_in_place(&opts_for(tmp.path(), 10), &plan, &manifests, &materializer)
        .err()
        .unwrap();
    assert!(err_10.contains("`prepare` in linked folders"), "{err_10}");

    let err_11 = plan_in_place(&opts_for(tmp.path(), 11), &plan, &manifests, &materializer)
        .err()
        .unwrap();
    assert!(err_11.contains("lock-reached"), "{err_11}");
}

#[test]
fn plan_in_place_accepts_root_post_reify_scripts_and_defers_other_project_scripts() {
    let materializer = RecordingMaterializer::new(true);
    let cases = [
        (
            "root-postinstall",
            serde_json::json!({ "postinstall": "true" }),
            false,
            false,
            10,
            true,
        ),
        (
            "root-postinstall-12",
            serde_json::json!({ "postinstall": "true" }),
            false,
            false,
            12,
            true,
        ),
        (
            "root-install",
            serde_json::json!({ "install": "true" }),
            false,
            false,
            11,
            true,
        ),
        (
            "root-prepare",
            serde_json::json!({ "prepare": "true" }),
            false,
            false,
            12,
            true,
        ),
        ("root-gyp", serde_json::json!({}), true, false, 12, true),
        (
            "root-preinstall-10",
            serde_json::json!({ "preinstall": "true" }),
            false,
            false,
            10,
            true,
        ),
        (
            "root-preinstall-11",
            serde_json::json!({ "preinstall": "true" }),
            false,
            false,
            11,
            true,
        ),
        (
            "root-preinstall-12",
            serde_json::json!({ "preinstall": "true" }),
            false,
            false,
            12,
            false,
        ),
        (
            "root-dependencies",
            serde_json::json!({ "dependencies": "true" }),
            false,
            false,
            11,
            false,
        ),
        (
            "root-predependencies",
            serde_json::json!({ "predependencies": "true" }),
            false,
            false,
            11,
            false,
        ),
        (
            "root-postdependencies",
            serde_json::json!({ "postdependencies": "true" }),
            false,
            false,
            11,
            false,
        ),
        (
            "workspace-postinstall",
            serde_json::json!({}),
            false,
            true,
            11,
            false,
        ),
    ];
    for (case, root_scripts, gyp, ws_script, npm_major, accepted) in cases {
        let tmp = TempDir::new().unwrap();
        let ws_scripts = if ws_script {
            serde_json::json!({ "postinstall": "true" })
        } else {
            serde_json::json!({})
        };
        let (mut plan, mut manifests, _store, _entries) = ws_fixture(&tmp, ws_scripts, false);
        plan.ignore_scripts = false;
        let root_manifest = serde_json::json!({
            "name": "root",
            "version": "1.0.0",
            "scripts": root_scripts,
        });
        manifests.root = Manifest::parse(&root_manifest.to_string())
            .unwrap()
            .into_owned();
        if gyp {
            fs::write(tmp.path().join("binding.gyp"), "{}\n").unwrap();
        }
        let err = plan_in_place(
            &opts_for(tmp.path(), npm_major),
            &plan,
            &manifests,
            &materializer,
        )
        .err()
        .unwrap();
        assert_eq!(
            err.contains("lock-reached"),
            accepted,
            "{case}: unexpected plan_in_place outcome `{err}`"
        );
    }
}
