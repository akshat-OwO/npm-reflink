use std::collections::BTreeSet;

use npm_reflink_testing::TempDir;

use super::*;
use crate::eligibility::{InstallCommand, InstallStrategy, Platform};

fn make_plan(nodes: Vec<PlannedNode>) -> Plan {
    Plan {
        command: InstallCommand::Ci,
        lockfile_version: 3,
        install_strategy: InstallStrategy::Hoisted,
        ignore_scripts: false,
        rebuild_bundle: true,
        foreground_scripts: false,
        strict_allow_scripts: false,
        dangerously_allow_all_scripts: false,
        color: true,
        loglevel: "notice".to_owned(),
        progress: true,
        timing: false,
        script_shell: None,
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        nodes,
        linked: None,
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        omitted: Default::default(),
        skipped_parent_dirs: Default::default(),
        skipped_bundlers: Default::default(),
        inert: Default::default(),
        deprecations: BTreeMap::new(),
        funding: crate::eligibility::FundingCount::default(),
        engine_warnings: Vec::new(),
        config_warnings: Vec::new(),
        lockfile_save: None,
        noop_lockfile_save: None,
        has_unnormalized_bins: false,
        node_constructor_normalizes_bin: false,
        raw_bin_diff_checks: Box::default(),
        orphaned_extraneous: Vec::new(),
        materialize_bin_edits: BTreeMap::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        recomputed_flags: BTreeMap::new(),
        top_entries: BTreeMap::new(),
        workspace_entry_text: Default::default(),
    }
}

#[test]
fn dep_nodes_win_bin_conflicts_before_links_and_by_locale_order() {
    let mut a_bins = BTreeMap::new();
    a_bins.insert("tool".to_owned(), "bin/a.js".to_owned());
    let mut b_bins = BTreeMap::new();
    b_bins.insert("tool".to_owned(), "bin/b.js".to_owned());
    let mut ws_bins = BTreeMap::new();
    ws_bins.insert("tool".to_owned(), "bin/ws.js".to_owned());
    ws_bins.insert("ws-only".to_owned(), "bin/only.js".to_owned());

    let plan = make_plan(vec![
        PlannedNode {
            path: "node_modules/@aaa/ws".to_owned(),
            name: "@aaa/ws".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Link {
                link_target: "packages/ws".to_owned(),
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: ws_bins,
        },
        PlannedNode {
            path: "node_modules/zeta".to_owned(),
            name: "zeta".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: Some("https://registry.npmjs.org/zeta/-/zeta-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: b_bins,
        },
        PlannedNode {
            path: "node_modules/alpha".to_owned(),
            name: "alpha".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-y".to_owned(),
                resolved: Some("https://registry.npmjs.org/alpha/-/alpha-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: a_bins,
        },
    ]);

    let planned = plan_bin_links(&plan).unwrap();
    assert_eq!(planned.len(), 2);
    assert_eq!(planned[0].link_rel_path, "node_modules/.bin/tool");
    assert_eq!(planned[0].symlink_target, "../alpha/bin/a.js");
    assert_eq!(planned[1].link_rel_path, "node_modules/.bin/ws-only");
    assert_eq!(planned[1].symlink_target, "../@aaa/ws/bin/only.js");

    let pkg = |name: &str| PlannedNode {
        path: format!("node_modules/{name}"),
        name: name.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity: "sha512-x".to_owned(),
            resolved: Some(format!(
                "https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"
            )),
            derived: None,
        },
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
    let locale_plan = make_plan(vec![pkg("foo-bar"), pkg("foo_bar")]);
    let locale_planned = plan_bin_links(&locale_plan).unwrap();
    assert_eq!(locale_planned.len(), 1);
    assert_eq!(locale_planned[0].symlink_target, "../foo_bar/cli.js");
}

#[test]
fn relink_bins_rejects_links_it_would_never_plan() {
    let tmp = TempDir::new().unwrap();
    let planned = PlannedBinLink {
        link_rel_path: "node_modules/.bin/tool".to_owned(),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: "../ws/cli.js".to_owned(),
        node_path: "node_modules/ws".to_owned(),
        target_rel_in_pkg: "cli.js".to_owned(),
        workspace_target: Some("packages/ws".to_owned()),
        store_target: None,
    };
    let umask = Umask::new(0o022);
    assert_eq!(
        relink_bins(tmp.path(), std::slice::from_ref(&planned), umask).unwrap(),
        0
    );
    for forged in [
        PlannedBinLink {
            symlink_target: "../../../etc/passwd".to_owned(),
            ..planned.clone()
        },
        PlannedBinLink {
            link_rel_path: "node_modules/.bin/../../outside".to_owned(),
            ..planned.clone()
        },
        PlannedBinLink {
            bin_dir_rel: "../node_modules/.bin".to_owned(),
            link_rel_path: "../node_modules/.bin/tool".to_owned(),
            symlink_target: "../../node_modules/ws/cli.js".to_owned(),
            ..planned.clone()
        },
        PlannedBinLink {
            workspace_target: Some("/tmp".to_owned()),
            ..planned.clone()
        },
        PlannedBinLink {
            target_rel_in_pkg: "../cli.js".to_owned(),
            symlink_target: "../cli.js".to_owned(),
            ..planned.clone()
        },
    ] {
        assert!(
            matches!(
                relink_bins(tmp.path(), std::slice::from_ref(&forged), umask),
                Err(BinLinksError::UnsafeTarget { .. })
            ),
            "{forged:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn manifest_bins_become_executable_only_without_resolved_and_never_in_the_store() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

    let tmp = TempDir::new().unwrap();
    let store_file = tmp.path().join("store-cli.js");
    fs::write(&store_file, "#!/usr/bin/env node\n").unwrap();
    fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

    let staged_nm = tmp.path().join("node_modules.tmp");
    for name in ["by-manifest", "by-url"] {
        let dir = staged_nm.join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::hard_link(&store_file, dir.join("cli.js")).unwrap();
        fs::write(dir.join("bin/own.js"), "#!/usr/bin/env node\n").unwrap();
        fs::set_permissions(dir.join("bin/own.js"), fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&store_file, dir.join("link.js")).unwrap();
        for own in ["own-only.js", "lockfile-only.js"] {
            fs::write(dir.join(own), "#!/usr/bin/env node\n").unwrap();
            fs::set_permissions(dir.join(own), fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let node = |name: &str, resolved: Option<&str>| PlannedNode {
        path: format!("node_modules/{name}"),
        name: name.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity: "sha512-x".to_owned(),
            resolved: resolved.map(str::to_owned),
            derived: None,
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: BTreeMap::from([
            ("a".to_owned(), "cli.js".to_owned()),
            ("b".to_owned(), "bin/own.js".to_owned()),
            ("c".to_owned(), "link.js".to_owned()),
            ("d".to_owned(), "lockfile-only.js".to_owned()),
        ]),
    };
    let plan = make_plan(vec![
        node("by-manifest", None),
        node(
            "by-url",
            Some("https://registry.example/by-url/-/by-url-1.0.0.tgz"),
        ),
    ]);
    let roots = BTreeMap::from([("node_modules".to_owned(), staged_nm.clone())]);

    let manifest_bins: BTreeMap<String, BTreeSet<String>> = ["by-manifest", "by-url"]
        .into_iter()
        .map(|name| {
            let targets = [
                "cli.js",
                "bin/own.js",
                "link.js",
                "own-only.js",
                "missing.js",
            ];
            (
                format!("node_modules/{name}"),
                targets.into_iter().map(str::to_owned).collect(),
            )
        })
        .collect();
    mark_manifest_bins_executable(tmp.path(), &plan, &roots, &manifest_bins, Umask::new(0o022))
        .unwrap();

    let meta = |p: PathBuf| fs::symlink_metadata(p).unwrap();
    let mode = |p: PathBuf| meta(p).permissions().mode() & 0o7777;
    let manifest = staged_nm.join("by-manifest");
    assert_eq!(mode(manifest.join("cli.js")), 0o755);
    assert_eq!(meta(manifest.join("cli.js")).nlink(), 1, "a private copy");
    assert_eq!(mode(manifest.join("bin/own.js")), 0o755);
    assert!(meta(manifest.join("link.js")).file_type().is_symlink());
    assert_eq!(mode(manifest.join("own-only.js")), 0o755);
    assert_eq!(mode(manifest.join("lockfile-only.js")), 0o644);

    let url = staged_nm.join("by-url");
    assert_eq!(mode(url.join("cli.js")), 0o444);
    assert_eq!(meta(url.join("cli.js")).nlink(), 2, "still the Store file");
    assert_eq!(mode(url.join("bin/own.js")), 0o644);
    assert_eq!(mode(url.join("own-only.js")), 0o644);

    assert_eq!(mode(store_file), 0o444, "the Store file keeps its mode");
}

#[cfg(unix)]
#[test]
fn materialize_rejects_symlink_escaping_package_and_fixes_crlf_hashbang() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let tmp = TempDir::new().unwrap();
    let outside = tmp.path().join("secret.sh");
    fs::write(&outside, "#!/bin/sh\necho secret\n").unwrap();

    let staged_nm = tmp.path().join("node_modules.tmp");
    let pkg_dir = staged_nm.join("evil");
    fs::create_dir_all(&pkg_dir).unwrap();
    symlink(&outside, pkg_dir.join("escape.sh")).unwrap();

    let mut evil_bins = BTreeMap::new();
    evil_bins.insert("evil".to_owned(), "escape.sh".to_owned());
    let evil_plan = make_plan(vec![PlannedNode {
        path: "node_modules/evil".to_owned(),
        name: "evil".to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity: "sha512-x".to_owned(),
            resolved: Some("https://registry.npmjs.org/evil/-/evil-1.0.0.tgz".to_owned()),
            derived: None,
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: evil_bins,
    }]);
    let mut roots = BTreeMap::new();
    roots.insert("node_modules".to_owned(), staged_nm.clone());

    let umask = Umask::new(0o027);
    let err = materialize_bin_links(tmp.path(), &evil_plan, &roots, umask, 1).unwrap_err();
    assert!(matches!(err, BinLinksError::UnsafeTarget { .. }), "{err}");

    let good_dir = staged_nm.join("good");
    fs::create_dir_all(good_dir.join("bin")).unwrap();
    let cli_path = good_dir.join("bin/cli.js");
    fs::write(&cli_path, b"#!/usr/bin/env node\r\nconsole.log('ok')\r\n").unwrap();
    fs::set_permissions(&cli_path, fs::Permissions::from_mode(0o644)).unwrap();
    symlink("cli.js", good_dir.join("bin/alias.js")).unwrap();

    let mut good_bins = BTreeMap::new();
    good_bins.insert("good".to_owned(), "bin/cli.js".to_owned());
    good_bins.insert("other".to_owned(), "bin/alias.js".to_owned());
    let good_plan = make_plan(vec![PlannedNode {
        path: "node_modules/good".to_owned(),
        name: "good".to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity: "sha512-y".to_owned(),
            resolved: Some("https://registry.npmjs.org/good/-/good-1.0.0.tgz".to_owned()),
            derived: None,
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: good_bins,
    }]);
    materialize_bin_links(tmp.path(), &good_plan, &roots, umask, 1).unwrap();

    let content = fs::read(&cli_path).unwrap();
    assert_eq!(content, b"#!/usr/bin/env node\nconsole.log('ok')\r\n");
    let mode = fs::metadata(&cli_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750);
    let bin_dir_mode = fs::metadata(staged_nm.join(".bin"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(bin_dir_mode & 0o777, 0o750);
    assert_eq!(
        fs::read_link(staged_nm.join(".bin/good")).unwrap(),
        PathBuf::from("../good/bin/cli.js")
    );
    assert_eq!(
        fs::read_link(good_dir.join("bin/alias.js")).unwrap(),
        PathBuf::from("cli.js"),
        "a bin target that is a symlink to an earlier bin's target stays a symlink"
    );
}

#[cfg(unix)]
#[test]
fn materialize_links_every_store_consumer_of_a_shared_bin_in_parallel() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let staged_nm = tmp.path().join("node_modules.tmp");
    let tool_dir = staged_nm.join(".store/tool@1/node_modules/tool");
    fs::create_dir_all(&tool_dir).unwrap();
    let cli_path = tool_dir.join("cli.js");
    fs::write(&cli_path, b"#!/usr/bin/env node\r\nconsole.log('ok')\r\n").unwrap();
    fs::set_permissions(&cli_path, fs::Permissions::from_mode(0o644)).unwrap();
    let ghost_dir = staged_nm.join(".store/ghost@1/node_modules/ghost");
    fs::create_dir_all(&ghost_dir).unwrap();

    let link_node = |consumer: &str, dep: &str, bins: &[(&str, &str)]| PlannedNode {
        path: format!("node_modules/.store/{consumer}/node_modules/{dep}"),
        name: dep.to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Link {
            link_target: format!("node_modules/.store/{dep}@1/node_modules/{dep}"),
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: bins
            .iter()
            .map(|(name, target)| ((*name).to_owned(), (*target).to_owned()))
            .collect(),
    };
    let consumers: Vec<String> = (0..80).map(|i| format!("c{i:02}@1")).collect();
    let mut nodes: Vec<PlannedNode> = consumers
        .iter()
        .map(|c| link_node(c, "tool", &[("tool", "cli.js"), ("gone", "missing.js")]))
        .collect();
    nodes.push(link_node("lonely@1", "ghost", &[("ghost", "missing.js")]));
    let mut roots = BTreeMap::new();
    roots.insert("node_modules".to_owned(), staged_nm.clone());

    materialize_bin_links(tmp.path(), &make_plan(nodes), &roots, Umask::new(0o022), 4).unwrap();

    for consumer in &consumers {
        let bin_dir = staged_nm.join(format!(".store/{consumer}/node_modules/.bin"));
        assert_eq!(
            fs::read_link(bin_dir.join("tool")).unwrap(),
            PathBuf::from("../tool/cli.js"),
            "case {consumer}"
        );
        assert!(
            fs::symlink_metadata(bin_dir.join("gone")).is_err(),
            "case {consumer}: a bin with a missing target stays unlinked"
        );
    }
    assert!(
        fs::symlink_metadata(staged_nm.join(".store/lonely@1/node_modules/.bin")).is_err(),
        "a consumer whose bins are all missing gets no .bin directory"
    );
    assert_eq!(
        fs::read(&cli_path).unwrap(),
        b"#!/usr/bin/env node\nconsole.log('ok')\r\n"
    );
    assert_eq!(
        fs::metadata(&cli_path).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[test]
fn local_link_symlink_bins_follow_target_and_registry_and_store_links_stay_confined() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    let external = tmp.path().join("external");
    let ws_a = project.join("packages/a");
    let ws_b = project.join("packages/b");
    let staged_nm = project.join("node_modules.tmp");
    let reg_pkg = staged_nm.join("reg");
    let store_pkg = staged_nm.join(".store/s@1/node_modules/s");
    for dir in [&ws_a, &ws_b, &external, &reg_pkg, &store_pkg] {
        fs::create_dir_all(dir).unwrap();
    }

    let tool_in_project = project.join("tool.js");
    fs::write(
        &tool_in_project,
        b"#!/usr/bin/env node\r\nconsole.log('in')\r\n",
    )
    .unwrap();
    fs::set_permissions(&tool_in_project, fs::Permissions::from_mode(0o644)).unwrap();

    let tool_outside = external.join("ext.js");
    fs::write(
        &tool_outside,
        b"#!/usr/bin/env node\r\nconsole.log('out')\r\n",
    )
    .unwrap();
    fs::set_permissions(&tool_outside, fs::Permissions::from_mode(0o644)).unwrap();

    symlink("../../tool.js", ws_a.join("cli.js")).unwrap();
    symlink("../../tool.js", ws_b.join("alias.js")).unwrap();
    symlink(&tool_outside, ws_a.join("ext.js")).unwrap();
    symlink(&tool_in_project, reg_pkg.join("escape.js")).unwrap();
    symlink(&tool_in_project, store_pkg.join("escape.js")).unwrap();

    let reg_real = reg_pkg.join("real.js");
    fs::write(&reg_real, b"#!/usr/bin/env node\r\nconsole.log('reg')\r\n").unwrap();
    fs::set_permissions(&reg_real, fs::Permissions::from_mode(0o644)).unwrap();
    symlink("real.js", reg_pkg.join("a-alias.js")).unwrap();

    let link_node = |node_path: &str, target: &str, bins: &[(&str, &str)]| PlannedNode {
        path: node_path.to_owned(),
        name: node_path.rsplit('/').next().unwrap().to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Link {
            link_target: target.to_owned(),
        },
        mutable: false,
        in_bundle: false,
        has_bundle_dependencies: false,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_set: Vec::new(),
        bins: bins
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    };
    let mut plan = make_plan(vec![
        link_node(
            "node_modules/a",
            "packages/a",
            &[("a", "cli.js"), ("ext", "ext.js")],
        ),
        link_node("node_modules/b", "packages/b", &[("b", "alias.js")]),
        PlannedNode {
            path: "node_modules/reg".to_owned(),
            name: "reg".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-r".to_owned(),
                resolved: Some("https://registry.npmjs.org/reg/-/reg-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([
                ("aaa-alias".to_owned(), "a-alias.js".to_owned()),
                ("zzz-real".to_owned(), "real.js".to_owned()),
            ]),
        },
    ]);
    let mut roots = BTreeMap::new();
    roots.insert("node_modules".to_owned(), staged_nm.clone());
    let umask = Umask::new(0o022);

    materialize_bin_links(&project, &plan, &roots, umask, 2).unwrap();

    for (name, target) in [
        ("a", "../a/cli.js"),
        ("ext", "../a/ext.js"),
        ("b", "../b/alias.js"),
        ("aaa-alias", "../reg/a-alias.js"),
        ("zzz-real", "../reg/real.js"),
    ] {
        assert_eq!(
            fs::read_link(staged_nm.join(".bin").join(name)).unwrap(),
            PathBuf::from(target)
        );
    }
    assert_eq!(
        fs::read_link(ws_a.join("cli.js")).unwrap(),
        PathBuf::from("../../tool.js")
    );
    assert_eq!(
        fs::read_link(ws_b.join("alias.js")).unwrap(),
        PathBuf::from("../../tool.js")
    );
    assert_eq!(fs::read_link(ws_a.join("ext.js")).unwrap(), tool_outside);
    assert_eq!(
        fs::read_link(reg_pkg.join("a-alias.js")).unwrap(),
        PathBuf::from("real.js")
    );
    for (file, expected) in [
        (
            &tool_in_project,
            &b"#!/usr/bin/env node\nconsole.log('in')\r\n"[..],
        ),
        (
            &tool_outside,
            &b"#!/usr/bin/env node\nconsole.log('out')\r\n"[..],
        ),
        (
            &reg_real,
            &b"#!/usr/bin/env node\nconsole.log('reg')\r\n"[..],
        ),
    ] {
        assert_eq!(fs::read(file).unwrap(), expected);
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    let nm_live = project.join("node_modules");
    fs::create_dir_all(&nm_live).unwrap();
    symlink("../packages/a", nm_live.join("a")).unwrap();
    fs::write(
        &tool_in_project,
        b"#!/usr/bin/env node\r\nconsole.log('re')\r\n",
    )
    .unwrap();
    fs::set_permissions(&tool_in_project, fs::Permissions::from_mode(0o644)).unwrap();
    let ws_bin = PlannedBinLink {
        link_rel_path: "node_modules/.bin/a".to_owned(),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: "../a/cli.js".to_owned(),
        node_path: "node_modules/a".to_owned(),
        target_rel_in_pkg: "cli.js".to_owned(),
        workspace_target: Some("packages/a".to_owned()),
        store_target: None,
    };
    assert_eq!(
        bins_to_relink(&project, std::slice::from_ref(&ws_bin))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        relink_bins(&project, std::slice::from_ref(&ws_bin), umask).unwrap(),
        1
    );
    assert_eq!(
        fs::read_link(ws_a.join("cli.js")).unwrap(),
        PathBuf::from("../../tool.js")
    );
    assert_eq!(
        fs::read(&tool_in_project).unwrap(),
        b"#!/usr/bin/env node\nconsole.log('re')\r\n"
    );
    assert_eq!(
        fs::metadata(&tool_in_project).unwrap().permissions().mode() & 0o777,
        0o755
    );
    fs::write(
        &tool_in_project,
        b"#!/usr/bin/env node\r\nconsole.log('fx')\r\n",
    )
    .unwrap();
    fs::set_permissions(&tool_in_project, fs::Permissions::from_mode(0o644)).unwrap();
    fix_bin_targets(&project, std::slice::from_ref(&ws_bin), umask).unwrap();
    assert_eq!(
        fs::read_link(ws_a.join("cli.js")).unwrap(),
        PathBuf::from("../../tool.js")
    );
    assert_eq!(
        fs::read(&tool_in_project).unwrap(),
        b"#!/usr/bin/env node\nconsole.log('fx')\r\n"
    );

    plan.nodes = vec![link_node(
        "node_modules/s",
        "node_modules/.store/s@1/node_modules/s",
        &[("s", "escape.js")],
    )];
    let store_err = materialize_bin_links(&project, &plan, &roots, umask, 1).unwrap_err();
    assert!(
        matches!(store_err, BinLinksError::UnsafeTarget { .. }),
        "{store_err}"
    );

    let store_bin = PlannedBinLink {
        link_rel_path: "node_modules/.bin/s".to_owned(),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: "../s/escape.js".to_owned(),
        node_path: "node_modules/s".to_owned(),
        target_rel_in_pkg: "escape.js".to_owned(),
        workspace_target: None,
        store_target: Some("node_modules/.store/s@1/node_modules/s".to_owned()),
    };
    let live_store_pkg = nm_live.join(".store/s@1/node_modules/s");
    fs::create_dir_all(&live_store_pkg).unwrap();
    symlink(&tool_in_project, live_store_pkg.join("escape.js")).unwrap();
    assert!(matches!(
        bins_to_relink(&project, std::slice::from_ref(&store_bin)),
        Err(BinLinksError::UnsafeTarget { .. })
    ));
    assert!(matches!(
        fix_bin_targets(&project, std::slice::from_ref(&store_bin), umask),
        Err(BinLinksError::UnsafeTarget { .. })
    ));
}

#[cfg(unix)]
#[test]
fn workspace_bin_into_node_modules_follows_the_staged_tree() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let mode = |file: &Path| fs::metadata(file).unwrap().permissions().mode() & 0o777;
    for replaces_a_tree in [false, true] {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path();
        let live = project.join("node_modules/reg/script.js");
        let staged_nm = project.join("node_modules.tmp");
        let staged = staged_nm.join("reg/script.js");
        let mut scripts = vec![&staged];
        scripts.extend(replaces_a_tree.then_some(&live));
        for script in scripts {
            fs::create_dir_all(script.parent().unwrap()).unwrap();
            fs::write(script, b"console.log('reg')\n").unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let workspace = project.join("packages/a");
        fs::create_dir_all(&workspace).unwrap();
        symlink(
            "../../node_modules/reg/script.js",
            workspace.join("file.js"),
        )
        .unwrap();
        symlink("../../node_modules/reg", workspace.join("dir")).unwrap();
        symlink("../../node_modules/.bin/reg", workspace.join("command")).unwrap();

        let workspace_node = PlannedNode {
            path: "node_modules/a".to_owned(),
            name: "a".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Link {
                link_target: "packages/a".to_owned(),
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([
                ("file".to_owned(), "file.js".to_owned()),
                ("dir".to_owned(), "dir/script.js".to_owned()),
                ("command".to_owned(), "command".to_owned()),
                ("unbuilt".to_owned(), "dist/unbuilt.js".to_owned()),
            ]),
        };
        let package_node = PlannedNode {
            path: "node_modules/reg".to_owned(),
            name: "reg".to_owned(),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-reg".to_owned(),
                resolved: None,
                derived: None,
            },
            bins: BTreeMap::from([("reg".to_owned(), "script.js".to_owned())]),
            ..workspace_node.clone()
        };
        let plan = make_plan(vec![workspace_node, package_node]);
        let roots = BTreeMap::from([("node_modules".to_owned(), staged_nm.clone())]);

        materialize_bin_links(project, &plan, &roots, Umask::new(0o022), 2).unwrap();

        for (name, target) in [
            ("file", "../a/file.js"),
            ("dir", "../a/dir/script.js"),
            ("command", "../a/command"),
        ] {
            assert_eq!(
                fs::read_link(staged_nm.join(".bin").join(name)).unwrap(),
                Path::new(target)
            );
        }
        assert!(fs::symlink_metadata(staged_nm.join(".bin/unbuilt")).is_err());
        assert_eq!(mode(&staged), 0o755);
        if replaces_a_tree {
            assert_eq!(mode(&live), 0o644, "the old tree stays as it was");
        }

        let tool = project.join("tool.js");
        fs::write(&tool, b"console.log('tool')\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir_all(workspace.join("node_modules/old")).unwrap();
        symlink(&tool, workspace.join("node_modules/old/cli.js")).unwrap();
        for lost in ["../../node_modules/reg/gone.js", "node_modules/old/cli.js"] {
            fs::remove_dir_all(staged_nm.join(".bin")).unwrap();
            fs::remove_file(workspace.join("file.js")).unwrap();
            symlink(lost, workspace.join("file.js")).unwrap();
            let err = materialize_bin_links(project, &plan, &roots, Umask::new(0o022), 2);
            assert!(matches!(err, Err(BinLinksError::UnsafeTarget { .. })));
        }
        assert_eq!(mode(&tool), 0o644);
    }
}
