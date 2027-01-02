use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    bin_links::{PlannedBinLink, plan_bin_links},
    eligibility::{InstallCommand, Plan, PlannedNode, PlannedNodeKind, Platform},
    fast_path::{
        in_place::CreatedDirs,
        materializer::{PackageMaterializer, SwapHandle, SwapHandleKind},
        noop::link_noop_bins,
        publish::{publish_hidden_lockfile_in, relink_bins_in, transaction::PublishTransaction},
        result::FastPathResult,
        scripts::{
            LifecycleEvent, NodeScriptInfo,
            rebuild_order::{BinPhaseSlots, assemble_rebuild_ordered_scripts, noop_bin_phases},
        },
    },
    store::StoreEntry,
    umask::Umask,
};

#[cfg(unix)]
#[test]
fn noop_relinks_competing_bins_at_their_pass_bin_phase() {
    let node = |path: &str, kind: PlannedNodeKind| PlannedNode {
        path: path.to_owned(),
        name: path.rsplit('/').next().unwrap_or_default().to_owned(),
        version: Some("1.0.0".to_owned()),
        kind,
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: BTreeMap::from([("tool".to_owned(), "cli.js".to_owned())]),
    };
    let plan = Plan {
        command: InstallCommand::Install,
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
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        nodes: vec![
            node(
                "node_modules/ws",
                PlannedNodeKind::Link {
                    link_target: "packages/ws".to_owned(),
                },
            ),
            node(
                "node_modules/zz",
                PlannedNodeKind::Package {
                    integrity: "sha512-x".to_owned(),
                    resolved: None,
                    derived: None,
                },
            ),
        ],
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
    let run = |location: &str, cwd_rel: &str, events: &[LifecycleEvent]| NodeScriptInfo {
        location: location.to_owned(),
        node: None,
        cwd_rel: cwd_rel.to_owned(),
        manifest: None,
        is_workspace: true,
        omitted_link: false,
        events: events.iter().map(|ev| (*ev, "true".to_owned())).collect(),
    };
    let all = [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Prepare,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ];
    let slots_for = |deps: &[LifecycleEvent], links: &[LifecycleEvent]| {
        let mut dep_runs: Vec<NodeScriptInfo<'_>> = Vec::new();
        if !deps.is_empty() {
            dep_runs.push(run("node_modules/zz", "node_modules/zz", deps));
        }
        let mut link_runs = vec![run("node_modules/ws", "packages/ws", links)];
        let planned = plan_bin_links(&plan).unwrap();
        let (_, script_plan, slots) =
            assemble_rebuild_ordered_scripts(&plan, &mut dep_runs, &mut link_runs, &planned);
        (script_plan.len(), slots)
    };
    let passes_for = |deps: &[LifecycleEvent], links: &[LifecycleEvent]| {
        let mut dep_runs = vec![run("node_modules/zz", "node_modules/zz", deps)];
        let mut link_runs = vec![run("node_modules/ws", "packages/ws", links)];
        let planned = plan_bin_links(&plan).unwrap();
        let (_, script_plan, _) =
            assemble_rebuild_ordered_scripts(&plan, &mut dep_runs, &mut link_runs, &planned);
        script_plan
            .iter()
            .map(|script| (script.event, script.links_pass))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        passes_for(&[LifecycleEvent::Install], &[LifecycleEvent::Install]),
        [
            (LifecycleEvent::Install, false),
            (LifecycleEvent::Install, true)
        ],
        "a dependency phase and a link phase of the same event stay separate passes"
    );
    assert_eq!(
        slots_for(&[], &all),
        (4, BinPhaseSlots { deps: 0, links: 2 })
    );
    assert_eq!(
        slots_for(&[], &[LifecycleEvent::Preinstall]),
        (1, BinPhaseSlots { deps: 0, links: 1 })
    );
    assert_eq!(
        slots_for(&[], &[LifecycleEvent::Install]),
        (1, BinPhaseSlots { deps: 0, links: 0 })
    );
    assert_eq!(
        slots_for(&[LifecycleEvent::Postinstall], &[LifecycleEvent::Install]),
        (2, BinPhaseSlots { deps: 0, links: 1 })
    );
    assert_eq!(
        slots_for(&[LifecycleEvent::Preinstall], &[]),
        (1, BinPhaseSlots { deps: 1, links: 1 })
    );

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path();
    fs::create_dir_all(cwd.join("packages/ws")).unwrap();
    fs::write(cwd.join("packages/ws/cli.js"), "#!/usr/bin/env node\n").unwrap();
    fs::create_dir_all(cwd.join("node_modules/zz")).unwrap();
    fs::write(cwd.join("node_modules/zz/cli.js"), "#!/usr/bin/env node\n").unwrap();
    fs::create_dir_all(cwd.join("node_modules/.bin")).unwrap();
    std::os::unix::fs::symlink("../packages/ws", cwd.join("node_modules/ws")).unwrap();
    std::os::unix::fs::symlink("../zz/cli.js", cwd.join("node_modules/.bin/tool")).unwrap();
    let tool = || fs::read_link(cwd.join("node_modules/.bin/tool")).unwrap();
    let umask = Umask::new(0o022);

    let slots = BinPhaseSlots { deps: 0, links: 2 };
    let mut res = FastPathResult::fallback("", Duration::ZERO);
    res.bin_phases = noop_bin_phases(cwd, &plan, slots).unwrap();
    link_noop_bins(cwd, &mut res, umask, false).unwrap();
    assert_eq!(tool(), Path::new("../zz/cli.js"));
    assert_eq!(res.bin_phases.len(), 1);
    assert_eq!(res.bin_phases[0].before, 2);
    assert_eq!(res.bin_phases[0].links[0].symlink_target, "../ws/cli.js");

    let slots = BinPhaseSlots { deps: 0, links: 0 };
    res.bin_phases = noop_bin_phases(cwd, &plan, slots).unwrap();
    link_noop_bins(cwd, &mut res, umask, false).unwrap();
    assert_eq!(tool(), Path::new("../ws/cli.js"));
    assert!(res.bin_phases.is_empty());

    assert!(
        noop_bin_phases(cwd, &plan, BinPhaseSlots { deps: 0, links: 0 })
            .unwrap()
            .is_empty()
    );
    let deferred = noop_bin_phases(cwd, &plan, BinPhaseSlots { deps: 0, links: 2 }).unwrap();
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].before, 2);
    assert_eq!(deferred[0].links[0].symlink_target, "../ws/cli.js");
}

#[cfg(unix)]
#[test]
fn rollback_restores_bin_targets_outside_swapped_trees() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    struct Renames {
        fail: bool,
    }

    impl PackageMaterializer for Renames {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            _dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> io::Result<()> {
            unreachable!()
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
            unreachable!()
        }
        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            _preserve_dot_entries: bool,
            _touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            if self.fail {
                return Err(io::Error::other("Hidden Lockfile swap failed"));
            }
            fs::rename(staging, target)?;
            Ok(SwapHandle {
                target: target.to_path_buf(),
                kind: SwapHandleKind::Created {
                    staging: staging.to_path_buf(),
                },
            })
        }
        fn stage_remove(
            &self,
            _target: &Path,
            _preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            unreachable!()
        }
        fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
            match handle.kind {
                SwapHandleKind::DisplacedForRemoval { displaced } => fs::remove_file(displaced),
                _ => Ok(()),
            }
        }
        fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
            match handle.kind {
                SwapHandleKind::Created { .. } => {
                    if fs::symlink_metadata(&handle.target)?.is_dir() {
                        fs::remove_dir_all(&handle.target)
                    } else {
                        fs::remove_file(&handle.target)
                    }
                }
                SwapHandleKind::DisplacedForRemoval { displaced } => {
                    fs::rename(displaced, &handle.target)
                }
                SwapHandleKind::Replaced { .. } => unreachable!(),
            }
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

    const CRLF: &[u8] = b"#!/usr/bin/env node\r\nconsole.log('ws');\r\n";
    const FIXED_CRLF: &[u8] = b"#!/usr/bin/env node\nconsole.log('ws');\r\n";
    const LF: &[u8] = b"#!/usr/bin/env node\nconsole.log('kept');\n";
    let umask = Umask::new(0o022);
    let bin = |name: &str, node_path: &str, workspace: Option<&str>| PlannedBinLink {
        link_rel_path: format!("node_modules/.bin/{name}"),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: format!("../{}/cli.js", &node_path["node_modules/".len()..]),
        node_path: node_path.to_owned(),
        target_rel_in_pkg: "cli.js".to_owned(),
        workspace_target: workspace.map(str::to_owned),
        store_target: None,
    };
    let bins = [
        bin("ws-tool", "node_modules/ws", Some("packages/ws")),
        bin("kept", "node_modules/kept", None),
        bin("fresh", "node_modules/fresh", None),
    ];
    let leftovers = |dir: &Path| -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".npm-reflink-"))
            .collect()
    };

    for commit in [false, true] {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let cwd = tmp.path();
        let nm = cwd.join("node_modules");
        let ws = cwd.join("packages/ws");
        for dir in [&ws, &nm.join(".bin"), &nm.join("kept"), &nm.join("fresh")] {
            fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink("../packages/ws", nm.join("ws")).unwrap();
        for (path, bytes) in [
            (ws.join("cli.js"), CRLF),
            (nm.join("kept/cli.js"), LF),
            (nm.join("fresh/cli.js"), CRLF),
        ] {
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::os::unix::fs::symlink("../gone/cli.js", nm.join(".bin/ws-tool")).unwrap();
        let ws_ino = fs::metadata(ws.join("cli.js")).unwrap().ino();

        let m = Renames { fail: !commit };
        let mut created = CreatedDirs {
            dirs: Vec::new(),
            armed: true,
        };
        let mut tx = PublishTransaction::new(&m, tmp.path());
        tx.push(SwapHandle {
            target: nm.join("fresh"),
            kind: SwapHandleKind::Created {
                staging: nm.join(".fresh-staging"),
            },
        });
        relink_bins_in(cwd, &bins, umask, &mut created, &mut tx).unwrap();
        for (path, bytes) in [
            (ws.join("cli.js"), FIXED_CRLF),
            (nm.join("kept/cli.js"), LF),
            (nm.join("fresh/cli.js"), FIXED_CRLF),
        ] {
            assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o755,
                "{}",
                path.display()
            );
        }
        assert_eq!(leftovers(&nm.join("fresh")), Vec::<String>::new());

        let hidden = publish_hidden_lockfile_in(&m, &mut tx, &nm, "{}\n", umask);
        if commit {
            hidden.unwrap();
            tx.commit(None, false);
            assert_eq!(fs::read(ws.join("cli.js")).unwrap(), FIXED_CRLF);
            assert_eq!(
                fs::read_link(nm.join(".bin/ws-tool")).unwrap(),
                Path::new("../ws/cli.js")
            );
        } else {
            assert!(hidden.is_err());
            drop(tx);
            assert_eq!(
                fs::read_link(nm.join(".bin/ws-tool")).unwrap(),
                Path::new("../gone/cli.js"),
                "the replaced `.bin` entry is back"
            );
            assert!(fs::symlink_metadata(nm.join(".bin/kept")).is_err());
            for (path, bytes) in [(ws.join("cli.js"), CRLF), (nm.join("kept/cli.js"), LF)] {
                assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                    0o644,
                    "{}",
                    path.display()
                );
            }
            assert_eq!(fs::metadata(ws.join("cli.js")).unwrap().ino(), ws_ino);
            assert!(!nm.join("fresh").exists());
        }
        for dir in [&ws, &nm.join("kept"), &nm.join(".bin"), &nm] {
            assert_eq!(leftovers(dir), Vec::<String>::new(), "{}", dir.display());
        }
    }

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let ws = tmp.path().join("packages/ws");
    let nm = tmp.path().join("node_modules");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&nm).unwrap();
    let cli = ws.join("cli.js");
    fs::write(&cli, CRLF).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o644)).unwrap();
    let cli_ino = fs::metadata(&cli).unwrap().ino();
    let m = Renames { fail: true };
    let mut tx = PublishTransaction::new(&m, tmp.path());
    tx.guard_bin_target(&cli, &BTreeSet::new(), umask).unwrap();
    assert_eq!(leftovers(&nm).len(), 1, "backup hardlink was created");
    drop(tx);
    assert_eq!(
        leftovers(&nm),
        Vec::<String>::new(),
        "same-inode backup must be removed on rollback"
    );
    assert_eq!(fs::read(&cli).unwrap(), CRLF);
    assert_eq!(fs::metadata(&cli).unwrap().ino(), cli_ino);
    assert_eq!(
        fs::metadata(&cli).unwrap().permissions().mode() & 0o7777,
        0o644
    );
}

#[cfg(unix)]
#[test]
fn relink_bins_in_guards_resolved_target_of_workspace_symlink_bin() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    struct Unused;
    impl PackageMaterializer for Unused {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            _dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> io::Result<()> {
            unreachable!()
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
            unreachable!()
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
        fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
            match handle.kind {
                SwapHandleKind::Created { .. } => fs::remove_file(&handle.target),
                _ => unreachable!(),
            }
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

    const CRLF: &[u8] = b"#!/usr/bin/env node\r\nconsole.log('sym');\r\n";
    const FIXED: &[u8] = b"#!/usr/bin/env node\nconsole.log('sym');\r\n";
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path();
    let ws = cwd.join("packages/ws");
    let nm = cwd.join("node_modules");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(nm.join(".bin")).unwrap();
    std::os::unix::fs::symlink("../packages/ws", nm.join("ws")).unwrap();
    let tool = cwd.join("tool.js");
    fs::write(&tool, CRLF).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink("../../tool.js", ws.join("cli.js")).unwrap();
    let orig_ino = fs::metadata(&tool).unwrap().ino();

    let bin = PlannedBinLink {
        link_rel_path: "node_modules/.bin/ws-tool".to_owned(),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: "../ws/cli.js".to_owned(),
        node_path: "node_modules/ws".to_owned(),
        target_rel_in_pkg: "cli.js".to_owned(),
        workspace_target: Some("packages/ws".to_owned()),
        store_target: None,
    };
    let mut created = CreatedDirs {
        dirs: Vec::new(),
        armed: true,
    };
    let m = Unused;
    let mut tx = PublishTransaction::new(&m, cwd);
    relink_bins_in(cwd, &[bin], Umask::new(0o022), &mut created, &mut tx).unwrap();
    assert_eq!(
        fs::read_link(ws.join("cli.js")).unwrap(),
        Path::new("../../tool.js")
    );
    assert_eq!(fs::read(&tool).unwrap(), FIXED);
    assert_eq!(
        fs::metadata(&tool).unwrap().permissions().mode() & 0o777,
        0o755
    );

    drop(tx);
    assert_eq!(
        fs::read_link(ws.join("cli.js")).unwrap(),
        Path::new("../../tool.js")
    );
    assert_eq!(fs::read(&tool).unwrap(), CRLF);
    assert_eq!(fs::metadata(&tool).unwrap().ino(), orig_ino);
    assert_eq!(
        fs::metadata(&tool).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(fs::symlink_metadata(nm.join(".bin/ws-tool")).is_err());
    for dir in [cwd, &ws, &nm] {
        let leftovers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".npm-reflink-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}

#[test]
fn publish_noop_switches_funding_only_when_listed_skips_stay_in_hidden_lockfile() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = dir.path();
    let lock = r#"{"name":"root","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"root","version":"1.0.0"}}}"#;
    let hidden =
        r#"{"name":"root","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{}}"#;
    fs::create_dir_all(cwd.join("node_modules")).unwrap();
    fs::write(
        cwd.join("package.json"),
        r#"{"name":"root","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(cwd.join("node_modules/.package-lock.json"), hidden).unwrap();
    let manifests = crate::lockfile::ProjectManifests::load_from_dir(cwd).unwrap();
    let opts = crate::fast_path::FastPathOptions {
        cwd: cwd.to_path_buf(),
        npm_major: Some(11),
        npm_argv: vec!["install".to_owned()],
        command: Some("install".to_owned()),
        platform: Platform::new("linux", "x64", Some("glibc")),
        env: BTreeMap::new(),
        home: None,
        store_dir: None,
        cacache_dir: None,
        runtime: None,
        resolved_lockfile: None,
        confirmed_by_npm: false,
        debug: false,
        fallback_on_root_scripts: false,
        git: None,
        defer_delete: false,
        prefetch: false,
    };
    let mut plan = Plan {
        command: InstallCommand::Install,
        lockfile_version: 3,
        install_strategy: crate::eligibility::InstallStrategy::Hoisted,
        ignore_scripts: true,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: crate::eligibility::Colors::default(),
        loglevel: "notice".to_owned(),
        progress: false,
        timing: false,
        script_shell: None,
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("linux", "x64", Some("glibc")),
        nodes: Vec::new(),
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
        funding: crate::eligibility::FundingCount {
            count: 1,
            unchecked: Vec::new(),
        },
        funding_with_listed_skips: Some(crate::eligibility::FundingCount {
            count: 2,
            unchecked: Vec::new(),
        }),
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
    plan.listed_skips.insert("node_modules/skipped".to_owned());

    struct NoopMaterializer;
    impl PackageMaterializer for NoopMaterializer {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            _dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> io::Result<()> {
            unreachable!()
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> io::Result<Box<dyn Send>> {
            unreachable!()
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

    for (skip_entries, expected) in [
        (crate::hidden_lockfile::SkipEntries::NotListed, 1),
        (crate::hidden_lockfile::SkipEntries::Kept, 2),
        (crate::hidden_lockfile::SkipEntries::AddsBundled, 2),
    ] {
        let tree = crate::hidden_lockfile::NoopTree {
            entries: crate::hidden_lockfile::HiddenEntries::Current,
            reread_at: None,
            missing_on_disk: BTreeSet::new(),
            bundle_licenses: BTreeMap::new(),
            installed_bundles_differ: false,
            counted_as_added: 0,
            counted_as_changed: 0,
            skip_entries,
            bin_dirs: BTreeSet::new(),
        };
        let mut res =
            FastPathResult::noop(&plan, Duration::ZERO, Vec::new(), Vec::new(), Vec::new());
        let ok = crate::fast_path::noop::publish_noop(
            &opts,
            lock,
            &plan,
            &manifests,
            &NoopMaterializer,
            tree,
            crate::fast_path::noop::NoopLock::NotNeeded,
            &mut res,
        )
        .unwrap();
        assert!(ok, "{skip_entries:?}");
        assert_eq!(res.funding.count, expected, "{skip_entries:?}");
    }
}
