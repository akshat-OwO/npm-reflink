use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

use super::{
    hoisted::{Relink, relink_in_place},
    *,
};
use crate::{
    eligibility::{InstallCommand, LeftOutPackage, Plan, PlannedNode, PlannedNodeKind},
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, is_tree_up_to_date},
    lockfile::{Lockfile, Manifest, ProjectManifests},
};

mod npm_tree;

mod linked {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::{
        eligibility::{InstallStrategy, Platform},
        linked::{LinkedPlanMeta, LinkedWorkspaceMeta},
    };

    const A: &str = "node_modules/.store/a@1.0.0-AAA/node_modules/a";
    const B: &str = "node_modules/.store/@s/b@1.0.0-BBB/node_modules/@s/b";
    const A_DEP: &str = "node_modules/.store/a@1.0.0-AAA/node_modules/@s/b";

    fn bins(names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .map(|name| ((*name).to_owned(), "cli.js".to_owned()))
            .collect()
    }

    fn node(path: &str, kind: PlannedNodeKind, bin_names: &[&str]) -> PlannedNode {
        PlannedNode {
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
            bins: bins(bin_names),
        }
    }

    pub(super) fn package(path: &str, bin_names: &[&str]) -> PlannedNode {
        node(
            path,
            PlannedNodeKind::Package {
                integrity: "sha512-AAAA".to_owned(),
                resolved: Some(format!("https://registry.test/{path}.tgz")),
                derived: None,
            },
            bin_names,
        )
    }

    fn link(path: &str, target: &str, bin_names: &[&str]) -> PlannedNode {
        node(
            path,
            PlannedNodeKind::Link {
                link_target: target.to_owned(),
            },
            bin_names,
        )
    }

    pub(super) fn plan() -> Plan {
        let nodes = vec![
            package(A, &["a"]),
            package(B, &[]),
            link("node_modules/a", A, &["a"]),
            link("node_modules/@s/b", B, &[]),
            link(A_DEP, B, &[]),
            link("node_modules/ws", "packages/ws", &["ws-tool"]),
        ];
        let linked = LinkedPlanMeta {
            store_containers: [
                "node_modules/.store/a@1.0.0-AAA",
                "node_modules/.store/@s/b@1.0.0-BBB",
            ]
            .map(str::to_owned)
            .into(),
            source_lockfile_paths: BTreeMap::new(),
            store_node_modules_dirs: BTreeMap::new(),
            store_links: ["node_modules/a", "node_modules/@s/b", A_DEP]
                .map(str::to_owned)
                .into(),
            store_package_link_paths: [
                (A.to_owned(), vec!["node_modules/a".to_owned()]),
                (
                    B.to_owned(),
                    vec![A_DEP.to_owned(), "node_modules/@s/b".to_owned()],
                ),
            ]
            .into(),
            shared_source_paths: BTreeMap::new(),
            store_integrity: BTreeMap::new(),
            store_install_script: BTreeMap::new(),
            workspaces: [(
                "packages/ws".to_owned(),
                LinkedWorkspaceMeta {
                    name: "ws".to_owned(),
                    version: Some("1.0.0".to_owned()),
                    declared_at_root: true,
                    rebuild_link_location: "node_modules/ws".to_owned(),
                },
            )]
            .into(),
        };
        Plan {
            command: InstallCommand::Install,
            lockfile_version: 3,
            install_strategy: InstallStrategy::Linked,
            ignore_scripts: false,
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
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: Some(Box::new(linked)),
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
            recomputed: Default::default(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
            built_with_gyp: Default::default(),
        }
    }

    pub(super) fn write_package(dir: &Path, rel: &str) {
        let pkg = dir.join(rel);
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("package.json"), "{}").unwrap();
        fs::write(pkg.join("cli.js"), "#!/usr/bin/env node\n").unwrap();
    }

    fn write_link(dir: &Path, rel: &str, target: &str) {
        let parent = rel.rsplit_once('/').map_or("", |(parent, _)| parent);
        fs::create_dir_all(dir.join(parent)).unwrap();
        let text = crate::bin_links::relative_posix_path(parent, target);
        symlink(text, dir.join(rel)).unwrap();
    }

    fn write_tree(dir: &Path) {
        write_package(dir, A);
        write_package(dir, B);
        write_package(dir, "packages/ws");
        write_link(dir, "node_modules/a", A);
        write_link(dir, "node_modules/@s/b", B);
        write_link(dir, A_DEP, B);
        write_link(dir, "node_modules/ws", "packages/ws");
        write_link(dir, "node_modules/.bin/a", "node_modules/a/cli.js");
        write_link(dir, "node_modules/.bin/ws-tool", "node_modules/ws/cli.js");
        write_link(
            dir,
            "node_modules/.store/a@1.0.0-AAA/node_modules/.bin/a",
            &format!("{A}/cli.js"),
        );
    }

    pub(super) fn strings(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn leaves_trees_it_would_write_through_or_strategy_switches_to_npm() {
        type BreakTree = fn(&Path);
        let cases: [(&str, BreakTree); 7] = [
            ("`node_modules/.store/@zz` is a symlink", |dir| {
                fs::create_dir(dir.join("zz")).unwrap();
                symlink(dir.join("zz"), dir.join("node_modules/.store/@zz")).unwrap();
            }),
            ("node_modules is not a folder", |dir| {
                let elsewhere = dir.join("elsewhere");
                fs::rename(dir.join("node_modules"), &elsewhere).unwrap();
                symlink(&elsewhere, dir.join("node_modules")).unwrap();
            }),
            ("`node_modules/a` is not a link", |dir| {
                fs::remove_file(dir.join("node_modules/a")).unwrap();
                write_package(dir, "node_modules/a");
            }),
            (
                "`node_modules/hoisted` is a package folder npm removes",
                |dir| {
                    write_package(dir, "node_modules/hoisted");
                },
            ),
            ("`node_modules/.store/@s` is not a folder", |dir| {
                let store = dir.join("node_modules/.store");
                fs::rename(store.join("@s"), dir.join("scope")).unwrap();
                symlink(dir.join("scope"), store.join("@s")).unwrap();
            }),
            (
                "`node_modules/.store/a@1.0.0-AAA/node_modules` is not a folder",
                |dir| {
                    let nm = dir.join("node_modules/.store/a@1.0.0-AAA/node_modules");
                    fs::rename(&nm, dir.join("a-nm")).unwrap();
                    symlink(dir.join("a-nm"), &nm).unwrap();
                },
            ),
            ("`node_modules/.bin/a` is a folder", |dir| {
                fs::remove_file(dir.join("node_modules/.bin/a")).unwrap();
                fs::create_dir(dir.join("node_modules/.bin/a")).unwrap();
            }),
        ];
        for (want, break_tree) in cases {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            write_tree(dir);
            plan_linked_reconcile(dir, &plan()).unwrap();
            break_tree(dir);
            let err = plan_linked_reconcile(dir, &plan()).unwrap_err();
            assert!(err.contains(want), "expected `{want}`, got `{err}`");
        }
    }

    #[test]
    fn normalized_bins_update_in_place_but_raw_bin_checks_go_to_npm() {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let dir = tmp.path();
        write_tree(dir);
        let mut unnormalized = plan();
        unnormalized.has_unnormalized_bins = true;
        plan_linked_reconcile(dir, &unnormalized).unwrap();

        let mut raw_checks = plan();
        raw_checks.raw_bin_diff_checks =
            vec![("node_modules/.bin".to_owned(), "./a".to_owned())].into_boxed_slice();
        let err = plan_linked_reconcile(dir, &raw_checks).unwrap_err();
        assert!(err.contains("raw `bin` keys"), "{err}");

        let mut edited = plan();
        edited
            .materialize_bin_edits
            .insert("node_modules/a".to_owned(), Some(bins(&["a"])));
        let err = plan_linked_reconcile(dir, &edited).unwrap_err();
        assert!(err.contains("package-lock.json differently"), "{err}");
    }

    #[test]
    fn hoisted_orphans_stay_out_of_the_update() {
        const ORPHAN: &str = "node_modules/lost/node_modules/orphan";
        let mut hoisted = plan();
        hoisted.install_strategy = InstallStrategy::Hoisted;
        hoisted.linked = None;
        hoisted.nodes = vec![package("node_modules/a", &[])];
        hoisted.orphaned_extraneous = vec![ORPHAN.to_owned()];
        let entry = |version: &str| {
            serde_json::json!({
                "version": version,
                "resolved": "https://registry.test/node_modules/a.tgz",
                "integrity": "sha512-AAAA",
            })
        };
        for listed in [false, true] {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            write_package(dir, "node_modules/a");
            let mut packages = serde_json::Map::new();
            packages.insert("node_modules/a".to_owned(), entry("0.9.0"));
            if listed {
                packages.insert(ORPHAN.to_owned(), entry("1.0.0"));
            }
            let hidden = serde_json::json!({
                "name": "p",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            });
            fs::write(
                dir.join(HIDDEN_LOCKFILE_REL),
                serde_json::to_string_pretty(&hidden).unwrap(),
            )
            .unwrap();
            let result = plan_reconcile(dir, &hoisted);
            if listed {
                let err = result.unwrap_err();
                assert!(err.contains("doesn't match its Hidden Lockfile"), "{err}");
            } else {
                let delta = result.unwrap();
                assert_eq!(delta.changed, strings(&["node_modules/a"]));
                assert!(delta.added.is_empty() && delta.removed.is_empty());
            }
        }
    }

    #[test]
    fn packages_npm_leaves_out_but_keeps_in_its_tree_do_not_count_as_removed() {
        const GONE: &str = "node_modules/gone";
        let left_out = |version: &str, bin: &str| LeftOutPackage {
            version: Some(version.to_owned()),
            integrity: Some("sha512-AAAA".to_owned()),
            resolved: None,
            bins: vec![bin.to_owned()],
        };
        for (case, in_tree, counted_removed, changed_then_removed) in [
            ("not in npm's tree", None, &[GONE][..], &[][..]),
            ("same version", Some(left_out("1.0.0", "gone")), &[], &[]),
            (
                "other version",
                Some(left_out("2.0.0", "gone")),
                &[],
                &[GONE],
            ),
            (
                "missing bin",
                Some(left_out("1.0.0", "unlinked")),
                &[],
                &[GONE],
            ),
        ] {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            write_package(dir, GONE);
            write_link(dir, "node_modules/.bin/gone", "node_modules/gone/cli.js");
            let hidden = serde_json::json!({
                "name": "p",
                "lockfileVersion": 3,
                "requires": true,
                "packages": { GONE: { "version": "1.0.0", "integrity": "sha512-AAAA" } },
            });
            fs::write(dir.join(HIDDEN_LOCKFILE_REL), hidden.to_string()).unwrap();
            let mut hoisted = plan();
            hoisted.install_strategy = InstallStrategy::Hoisted;
            hoisted.linked = None;
            hoisted.nodes = Vec::new();
            hoisted.left_out_in_tree = in_tree
                .map(|package| (GONE.to_owned(), package))
                .into_iter()
                .collect();
            let delta = plan_reconcile(dir, &hoisted).unwrap();
            assert_eq!(delta.removed, strings(&[GONE]), "{case}");
            let counted: BTreeSet<String> = delta.counted_removed().cloned().collect();
            assert_eq!(counted, strings(counted_removed), "{case}");
            assert_eq!(
                delta.changed_then_removed,
                strings(changed_then_removed),
                "{case}"
            );
        }
    }

    #[test]
    fn a_new_skipped_bundler_changes_packages_whose_bin_an_update_moves() {
        const SKIPPED: &str = "node_modules/skipped";
        let shares_tool = "node_modules/shares-tool";
        let keeps_own = "node_modules/keeps-own";
        let changes = "node_modules/changes";
        let entry = |path: &str, version: &str, bin: &str| {
            serde_json::json!({
                "version": version,
                "resolved": format!("https://registry.test/{path}.tgz"),
                "integrity": "sha512-AAAA",
                "bin": { bin: "cli.js" },
            })
        };
        for (case, skipped_bundler, on_disk, changed) in [
            ("nothing skipped", false, None, &[changes][..]),
            ("absent", true, None, &[changes, shares_tool]),
            ("on disk", true, Some("1.0.0"), &[changes]),
            (
                "another version on disk",
                true,
                Some("0.9.0"),
                &[changes, shares_tool],
            ),
        ] {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            let mut packages = serde_json::json!({
                changes: entry(changes, "0.9.0", "tool"),
                keeps_own: entry(keeps_own, "1.0.0", "own"),
                shares_tool: entry(shares_tool, "1.0.0", "tool"),
            });
            for path in [changes, keeps_own, shares_tool] {
                write_package(dir, path);
            }
            if let Some(version) = on_disk {
                write_package(dir, SKIPPED);
                packages[SKIPPED] = entry(SKIPPED, version, "skipped");
            }
            write_link(
                dir,
                "node_modules/.bin/tool",
                "node_modules/shares-tool/cli.js",
            );
            write_link(
                dir,
                "node_modules/.bin/own",
                "node_modules/keeps-own/cli.js",
            );
            let hidden = serde_json::json!({
                "name": "p",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            });
            fs::write(dir.join(HIDDEN_LOCKFILE_REL), hidden.to_string()).unwrap();
            let mut hoisted = plan();
            hoisted.install_strategy = InstallStrategy::Hoisted;
            hoisted.linked = None;
            hoisted.nodes = vec![
                package(changes, &["tool"]),
                package(keeps_own, &["own"]),
                package(shares_tool, &["tool"]),
            ];
            if skipped_bundler {
                hoisted.skipped_bundlers = strings(&[SKIPPED]);
                let left_out = LeftOutPackage {
                    version: Some("1.0.0".to_owned()),
                    integrity: Some("sha512-AAAA".to_owned()),
                    resolved: Some(format!("https://registry.test/{SKIPPED}.tgz")),
                    bins: Vec::new(),
                };
                hoisted.left_out_in_tree = [(SKIPPED.to_owned(), left_out)].into();
            }
            let delta = plan_reconcile(dir, &hoisted).unwrap();
            assert_eq!(delta.changed, strings(changed), "{case}");
        }
    }

    #[test]
    fn unchanged_bundles_stay_in_place_but_changed_ones_go_to_npm() {
        const PARENT: &str = "node_modules/parent";
        const BUNDLER: &str = "node_modules/parent/node_modules/bundler";
        const BUNDLED: &str = "node_modules/parent/node_modules/bundler/node_modules/bundled";
        const EXTRA: &str = "node_modules/parent/node_modules/bundler/node_modules/extra";
        const ADDED: &str = "node_modules/added";
        let bundled = |path: &str| PlannedNode {
            in_bundle: true,
            ..node(
                path,
                PlannedNodeKind::Bundled {
                    bundler: BUNDLER.to_owned(),
                },
                &[],
            )
        };
        let base = || {
            let mut hoisted = plan();
            hoisted.install_strategy = InstallStrategy::Hoisted;
            hoisted.linked = None;
            hoisted.nodes = vec![
                package(PARENT, &[]),
                PlannedNode {
                    has_bundle_dependencies: true,
                    ..package(BUNDLER, &[])
                },
                bundled(BUNDLED),
                package(ADDED, &[]),
            ];
            hoisted
        };
        let set_version = |plan: &mut Plan, path: &str| {
            for node in plan.nodes.iter_mut().filter(|node| node.path == path) {
                node.version = Some("2.0.0".to_owned());
            }
        };
        let registry_entry = |path: &str| {
            serde_json::json!({
                "version": "1.0.0",
                "resolved": format!("https://registry.test/{path}.tgz"),
                "integrity": "sha512-AAAA",
            })
        };
        let mut bundler_entry = registry_entry(BUNDLER);
        bundler_entry["bundleDependencies"] = serde_json::json!(["bundled"]);
        let hidden = serde_json::json!({
            "name": "p",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                PARENT: registry_entry(PARENT),
                BUNDLER: bundler_entry,
                BUNDLED: { "version": "1.0.0", "inBundle": true },
            },
        });

        type Edit = Box<dyn Fn(&mut Plan)>;
        let unlinked_bundled_bin = |plan: &mut Plan, rebuild_bundle: bool, target: &str| {
            plan.rebuild_bundle = rebuild_bundle;
            for node in plan.nodes.iter_mut().filter(|node| node.path == BUNDLED) {
                node.bins = BTreeMap::from([("bundled".to_owned(), target.to_owned())]);
            }
        };
        let cases: [(&str, Edit, Result<(), &str>); 9] = [
            ("kept", Box::new(|_| {}), Ok(())),
            (
                "bundler changes",
                Box::new(move |plan| set_version(plan, BUNDLER)),
                Err("bundled dependency `node_modules/parent/node_modules/bundler` changes"),
            ),
            (
                "bundled child changes",
                Box::new(move |plan| set_version(plan, BUNDLED)),
                Err("bundled dependency \
                     `node_modules/parent/node_modules/bundler/node_modules/bundled` changes"),
            ),
            (
                "bundled child added",
                Box::new(move |plan| plan.nodes.push(bundled(EXTRA))),
                Err("bundled dependency \
                     `node_modules/parent/node_modules/bundler/node_modules/extra` changes"),
            ),
            (
                "bundler goes",
                Box::new(|plan| plan.nodes.retain(|node| !node.path.starts_with(BUNDLER))),
                Err("bundled dependency `node_modules/parent/node_modules/bundler` changes"),
            ),
            (
                "ancestor changes",
                Box::new(move |plan| set_version(plan, PARENT)),
                Err("is kept inside a package that changes or goes"),
            ),
            (
                "bundled bin left unlinked by --no-rebuild-bundle",
                Box::new(move |plan| unlinked_bundled_bin(plan, false, "cli.js")),
                Ok(()),
            ),
            (
                "bundled command omitted from the tarball",
                Box::new(move |plan| unlinked_bundled_bin(plan, true, "absent.js")),
                Ok(()),
            ),
            (
                "bundled bin missing with rebuild-bundle",
                Box::new(move |plan| unlinked_bundled_bin(plan, true, "cli.js")),
                Err("bundled dependency \
                     `node_modules/parent/node_modules/bundler/node_modules/bundled` changes"),
            ),
        ];
        for (case, edit, want) in cases {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            for path in [PARENT, BUNDLER, BUNDLED] {
                write_package(dir, path);
            }
            fs::write(
                dir.join(HIDDEN_LOCKFILE_REL),
                serde_json::to_string_pretty(&hidden).unwrap(),
            )
            .unwrap();
            let mut plan = base();
            edit(&mut plan);
            match (plan_reconcile(dir, &plan), want) {
                (Ok(delta), Ok(())) => {
                    assert_eq!(delta.added, strings(&[ADDED]), "{case}");
                    assert!(
                        delta.changed.is_empty() && delta.removed.is_empty(),
                        "{case}: {delta:?}"
                    );
                }
                (Err(err), Err(want)) => assert!(err.contains(want), "{case}: {err}"),
                (got, want) => panic!("{case}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn a_newer_workspace_folder_keeps_the_tree_only_while_installed_packages_match() {
        const KEPT: &str = "node_modules/kept";
        const ADDED: &str = "node_modules/added";
        const WS: &str = "packages/ws";
        let hidden = serde_json::json!({
            "name": "p",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                KEPT: {
                    "version": "1.0.0",
                    "resolved": format!("https://registry.test/{KEPT}.tgz"),
                    "integrity": "sha512-AAAA",
                },
                "node_modules/ws": { "resolved": WS, "link": true },
                WS: { "version": "1.0.0", "bin": { "ws": "cli.js" } },
            },
        });
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: Manifest::parse(r#"{"name":"p"}"#).unwrap().into_owned(),
            workspaces: BTreeMap::new(),
        };
        let manifest_in = |rel: &'static str, text: &'static str| {
            move |dir: &Path| fs::write(dir.join(rel).join("package.json"), text).unwrap()
        };
        let manifest = |text| manifest_in(KEPT, text);
        let hidden_text = hidden.to_string();
        let locked_bits = hidden_text.replace("sha512-AAAA", "sha512-BBBB");
        type Edit = Box<dyn Fn(&Path)>;
        let cases: [(&str, Edit, bool); 9] = [
            ("same packages", Box::new(|_| {}), true),
            (
                "other workspace bin",
                Box::new(manifest_in(WS, r#"{"name":"ws","bin":"two.js"}"#)),
                true,
            ),
            (
                "version npm cleans up",
                Box::new(manifest(r#"{"name":"kept","version":"v1.0.0"}"#)),
                true,
            ),
            (
                "other version",
                Box::new(manifest(r#"{"name":"kept","version":"1.0.1"}"#)),
                false,
            ),
            (
                "other name",
                Box::new(manifest(r#"{"name":"other","version":"1.0.0"}"#)),
                false,
            ),
            (
                "no package.json",
                Box::new(|dir| fs::remove_file(dir.join(KEPT).join("package.json")).unwrap()),
                false,
            ),
            (
                "other integrity in package-lock.json",
                Box::new(move |dir| {
                    fs::write(dir.join("package-lock.json"), &locked_bits).unwrap()
                }),
                false,
            ),
            (
                "no package-lock.json",
                Box::new(|dir| fs::remove_file(dir.join("package-lock.json")).unwrap()),
                false,
            ),
            (
                "newer installed package",
                Box::new(|dir| fs::create_dir(dir.join(KEPT).join("node_modules")).unwrap()),
                false,
            ),
        ];
        for (case, edit, keeps) in cases {
            let tmp = npm_reflink_testing::TempDir::new().unwrap();
            let dir = tmp.path();
            write_package(dir, KEPT);
            write_package(dir, WS);
            write_link(dir, "node_modules/ws", WS);
            manifest(r#"{"name":"kept","version":"1.0.0"}"#)(dir);
            manifest_in(WS, r#"{"name":"ws","bin":"cli.js"}"#)(dir);
            fs::write(dir.join("package-lock.json"), &hidden_text).unwrap();
            fs::write(dir.join(HIDDEN_LOCKFILE_REL), &hidden_text).unwrap();
            let set_mtime = |rel: &str, time: SystemTime| {
                fs::File::open(dir.join(rel))
                    .unwrap()
                    .set_modified(time)
                    .unwrap();
            };
            let written = SystemTime::now() - Duration::from_secs(60);
            for rel in ["node_modules", KEPT] {
                set_mtime(rel, written - Duration::from_secs(60));
            }
            set_mtime(HIDDEN_LOCKFILE_REL, written);
            edit(dir);
            if case != "newer installed package" {
                set_mtime(KEPT, written - Duration::from_secs(60));
            }

            let mut plan = plan();
            plan.install_strategy = InstallStrategy::Hoisted;
            plan.linked = None;
            plan.nodes = vec![package(KEPT, &[]), link("node_modules/ws", WS, &[])];
            assert_eq!(is_tree_up_to_date(dir, &plan, &manifests), keeps, "{case}");
            plan.nodes.push(package(ADDED, &[]));
            assert_eq!(plan_reconcile(dir, &plan).is_ok(), keeps, "{case}: update");
        }
    }

    #[test]
    fn a_link_changed_for_a_missing_bin_relinks_in_place() {
        const WS: &str = "node_modules/ws";
        let hidden = |target_bin: &str| {
            format!(
                r#"{{"lockfileVersion":3,"packages":{{
                        "node_modules/ws":{{"resolved":"packages/ws","link":true}},
                        "packages/ws":{{"version":"1.0.0"{target_bin}}}}}}}"#
            )
        };
        let check = |dir: &Path, lock: &str, node: &PlannedNode| {
            let lock = Lockfile::parse(lock).unwrap();
            let old = lock.packages.as_ref().unwrap();
            relink_in_place(dir, old, node, "packages/ws")
        };
        let kept = |bins: &[&str], rewrite: bool| {
            Ok(Relink {
                retired_bins: bins.iter().map(|bin| (*bin).to_owned()).collect(),
                rewrite,
            })
        };

        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let dir = tmp.path();
        write_package(dir, "packages/ws");
        write_link(dir, WS, "packages/ws");
        let dropped = hidden(r#","bin":{"old":"cli.js"}"#);
        assert_eq!(
            check(dir, &dropped, &link(WS, "packages/ws", &[])),
            kept(&["node_modules/.bin/old"], false)
        );
        write_link(dir, "node_modules/.bin/tool", "packages/ws/cli.js");
        assert_eq!(
            check(
                dir,
                &hidden(r#","bin":{"tool":"cli.js"}"#),
                &link(WS, "packages/ws", &["tool"])
            ),
            kept(&["node_modules/.bin/tool"], false)
        );
        write_link(dir, "node_modules/.bin/old", "node_modules/other/cli.js");
        write_package(dir, "node_modules/other");
        assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
        fs::remove_file(dir.join("node_modules/.bin/old")).unwrap();

        assert!(check(dir, &dropped, &link(WS, "packages/other", &[])).is_err());

        let real = fs::canonicalize(dir).unwrap();
        for text in [
            real.join("packages/ws").into_os_string(),
            "../packages/./ws".into(),
            "../packages/ws/".into(),
            "./../packages/ws".into(),
            "../node_modules/../packages/ws".into(),
        ] {
            fs::remove_file(dir.join(WS)).unwrap();
            symlink(&text, dir.join(WS)).unwrap();
            assert_eq!(
                check(dir, &dropped, &link(WS, "packages/ws", &[])),
                kept(&["node_modules/.bin/old"], true),
                "{text:?}"
            );
        }
        fs::remove_file(dir.join(WS)).unwrap();
        write_link(dir, WS, "packages/ws");

        fs::remove_file(dir.join(WS)).unwrap();
        write_link(dir, WS, "node_modules/other");
        assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
        fs::remove_file(dir.join(WS)).unwrap();
        write_package(dir, WS);
        assert!(check(dir, &dropped, &link(WS, "packages/ws", &[])).is_err());
    }
}
