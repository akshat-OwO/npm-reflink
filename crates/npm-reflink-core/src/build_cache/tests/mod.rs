use serde_json::json;

use super::*;
use crate::{
    eligibility::{InstallCommand, Platform},
    fast_path::LifecycleEvent,
};

fn secret() -> KeySecret {
    KeySecret::from_bytes(&[7; 32]).unwrap()
}

fn sri(seed: u8) -> String {
    Integrity::from_sha512_bytes([seed; 64]).to_sri()
}

fn config() -> Value {
    json!({
        "default": {
            "registry": ["string", "https://registry.npmjs.org/"],
            "progress": ["boolean", true],
            "before": ["null"],
        },
        "builtin": {},
        "global": {"save-exact": ["boolean", true]},
        "user": {
            "@fixture:registry": ["string", "https://one.example/"],
            "//one.example/:_authToken": ["string", "tok-secret-value"],
        },
        "project": {"legacy-peer-deps": ["boolean", true]},
        "env": {"local-prefix": ["string", "/work/tree-a"]},
        "cli": {"audit": ["boolean", false]},
        "rawEnv": {
            "npm_config_audit": "",
            "npm_config_legacy_peer_deps": "true",
            "npm_config_local_prefix": "/work/tree-a",
            "npm_config_node_gyp": "/npm/node_modules/node-gyp/bin/node-gyp.js",
        },
    })
}

fn inputs() -> BuildKeyInputs {
    BuildKeyInputs {
        package: BuildPackageKey {
            integrity: sri(1),
            lockfile_integrity: Some(sri(1)),
            resolved: Some("https://user:hunter2@one.example/pkg/-/pkg-1.0.0.tgz".to_owned()),
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            unlinked_bins: Vec::new(),
            subtree: "a".repeat(64),
        },
        toolchain: Toolchain {
            npm_version: "11.6.2".to_owned(),
            node_version: "22.11.0".to_owned(),
            node_abi: "127".to_owned(),
            platform: "darwin".to_owned(),
            arch: "arm64".to_owned(),
            libc: None,
            node_env: None,
        },
        config: Some(config()),
    }
}

fn id(inputs: &BuildKeyInputs) -> Integrity {
    inputs.prepare().unwrap().entry_integrity(&secret())
}

fn with_config(edit: impl FnOnce(&mut Value)) -> Integrity {
    let mut changed = inputs();
    edit(changed.config.as_mut().unwrap());
    id(&changed)
}

#[test]
fn saved_builds_keep_their_store_addresses() {
    let key = inputs().prepare().unwrap();
    let secret = secret();
    assert_eq!(
        [
            key.entry_integrity(&secret).to_sri(),
            key.linkable_entry_integrity(&secret).to_sri(),
            key.lost_link_note_integrity(&secret).to_sri(),
        ],
        [
            "sha512-L4julej+UB11CTELzh9BxtX9z7WmJDDW4NB5lhdjDvepGdrChhPv9P0ZAQdqsv4fx8ArzqKD6bnL7PHrdChQlQ==",
            "sha512-FftODsdi+AkNwq7I8VXoOwqtcVA1H1o6Yxl85GGSmBhSG+dUOu4L+HWf9RKgdrIoskyD6iNIlJSE9GK5tgtCiA==",
            "sha512-PxsWddSzybLKEinHqWi54obELW9afN6ThmmIa/Vx6oVQ2VlF7sNIdymY6FrGxuyr9VfqocREkhrBU5E+bZ6N5g==",
        ]
    );
}

#[test]
fn every_input_changes_the_key() {
    let mut variants: Vec<(&str, Integrity)> = Vec::new();
    let mut push = |name, edit: &dyn Fn(&mut BuildKeyInputs)| {
        let mut changed = inputs();
        edit(&mut changed);
        variants.push((name, id(&changed)));
    };
    push("integrity", &|i| i.package.integrity = sri(2));
    push("subtree", &|i| i.package.subtree = "b".repeat(64));
    push("lockfile integrity", &|i| {
        i.package.lockfile_integrity = Some("sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned())
    });
    push("no lockfile integrity", &|i| {
        i.package.lockfile_integrity = None
    });
    push("resolved", &|i| {
        i.package.resolved = Some("https://two.example/pkg/-/pkg-1.0.0.tgz".to_owned())
    });
    push("no resolved", &|i| i.package.resolved = None);
    push("optional", &|i| i.package.optional = true);
    push("dev", &|i| i.package.dev = true);
    push("peer", &|i| i.package.peer = true);
    push("devOptional", &|i| i.package.dev_optional = true);
    push("a command npm doesn't link", &|i| {
        i.package.unlinked_bins = vec![":bin/run.js".to_owned()]
    });
    push("npm", &|i| i.toolchain.npm_version = "11.6.3".to_owned());
    push("node patch", &|i| {
        i.toolchain.node_version = "22.11.1".to_owned()
    });
    push("node major", &|i| {
        i.toolchain.node_version = "24.0.0".to_owned()
    });
    push("abi", &|i| i.toolchain.node_abi = "131".to_owned());
    push("platform", &|i| i.toolchain.platform = "linux".to_owned());
    push("arch", &|i| i.toolchain.arch = "x64".to_owned());
    push("libc", &|i| i.toolchain.libc = Some("musl".to_owned()));
    push("NODE_ENV", &|i| {
        i.toolchain.node_env = Some("production".to_owned())
    });
    push("NODE_ENV empty", &|i| {
        i.toolchain.node_env = Some(String::new())
    });
    for (name, edit) in [
        (
            "default",
            (|c: &mut Value| c["default"]["progress"] = json!(["boolean", false]))
                as fn(&mut Value),
        ),
        ("builtin", |c| {
            c["builtin"]["fund"] = json!(["boolean", false])
        }),
        ("global", |c| {
            c["global"]["save-exact"] = json!(["boolean", false])
        }),
        ("user token", |c| {
            c["user"]["//one.example/:_authToken"] = json!(["string", "tok-other-value"])
        }),
        ("user undefined", |c| {
            c["user"]["@other:registry"] = json!(["undefined"])
        }),
        ("user null", |c| {
            c["user"]["@other:registry"] = json!(["null"])
        }),
        ("user string undefined", |c| {
            c["user"]["@other:registry"] = json!(["string", "undefined"])
        }),
        ("user string null", |c| {
            c["user"]["@other:registry"] = json!(["string", "null"])
        }),
        ("default date", |c| {
            c["default"]["before"] = json!(["date", "0"])
        }),
        ("default other date", |c| {
            c["default"]["before"] = json!(["date", "1000"])
        }),
        ("default invalid date", |c| {
            c["default"]["before"] = json!(["date", "NaN"])
        }),
        ("project", |c| {
            c["project"]["legacy-peer-deps"] = json!(["boolean", false])
        }),
        ("project nodedir", |c| {
            c["project"]["nodedir"] = json!(["string", "/opt/node"])
        }),
        ("env", |c| {
            c["env"]["registry"] = json!(["string", "https://env.example/"])
        }),
        ("cli", |c| c["cli"]["audit"] = json!(["boolean", true])),
        ("cli added", |c| {
            c["cli"]["foreground-scripts"] = json!(["boolean", true])
        }),
        ("raw env value", |c| {
            c["rawEnv"]["npm_config_audit"] = json!("false")
        }),
        ("raw env added", |c| {
            c["rawEnv"]["npm_config_python"] = json!("/usr/bin/python3")
        }),
        ("raw env node-gyp", |c| {
            c["rawEnv"]["npm_config_node_gyp"] = json!("/other/node-gyp.js")
        }),
        ("user agent", |c| {
            c["default"]["user-agent"] = json!(["string", "npm/{npm-version}"])
        }),
    ] {
        let mut changed = inputs();
        edit(changed.config.as_mut().unwrap());
        variants.push((name, id(&changed)));
    }
    let mut seen = BTreeMap::new();
    seen.insert(id(&inputs()), "base");
    for (name, key) in variants {
        if let Some(previous) = seen.insert(key, name) {
            panic!("{name} keys like {previous}");
        }
    }
}

#[test]
fn only_the_project_location_is_left_out() {
    let base = id(&inputs());
    for edit in [
        (|c: &mut Value| c["env"]["local-prefix"] = json!(["string", "/work/tree-b"]))
            as fn(&mut Value),
        |c| c["rawEnv"]["npm_config_local_prefix"] = json!("/work/tree-b"),
        |c| {
            c["env"].as_object_mut().unwrap().remove("local-prefix");
            c["rawEnv"]
                .as_object_mut()
                .unwrap()
                .remove("npm_config_local_prefix");
        },
        |c| c["cli"]["LOCAL_PREFIX"] = json!(["string", "/x"]),
    ] {
        assert_eq!(with_config(edit), base);
    }
    for spelling in ["NPM_CONFIG_LOCAL_PREFIX", "npm_config_LOCAL_PREFIX"] {
        let first = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-a"));
        let second = with_config(|c| c["rawEnv"][spelling] = json!("/work/tree-b"));
        assert_ne!(first, base, "{spelling}");
        assert_ne!(first, second, "{spelling}");
    }
}

#[test]
fn secrets_reach_the_key_only_as_a_keyed_digest() {
    let rendered = inputs().prepare().unwrap().render(&secret());
    for leak in [
        "tok-secret-value",
        "hunter2",
        "one.example",
        "legacy",
        "node-gyp",
    ] {
        assert!(!rendered.contains(leak), "{leak} in {rendered}");
    }
    let other = KeySecret::from_bytes(&[8; 32]).unwrap();
    let prepared = inputs().prepare().unwrap();
    assert_ne!(prepared.entry_integrity(&other), id(&inputs()));
    assert_ne!(id(&inputs()).to_sri(), inputs().package.integrity);
}

fn node(path: &str, integrity: String) -> PlannedNode {
    PlannedNode {
        path: path.to_owned(),
        name: path.rsplit('/').next().unwrap().to_owned(),
        version: Some("1.0.0".to_owned()),
        kind: PlannedNodeKind::Package {
            integrity,
            resolved: None,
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
        bins: BTreeMap::new(),
    }
}

fn plan(nodes: Vec<PlannedNode>) -> Plan {
    Plan {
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
        npm_umask: 0,
        legacy_peer_deps: false,
        omit: BTreeSet::new(),
        platform: Platform::new("darwin", "arm64", None::<String>),
        nodes,
        linked: None,
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        edge_names: BTreeMap::new(),
        omitted: Default::default(),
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

fn packages(
    entries: &[(&str, &[&str], &[&str])],
) -> BTreeMap<Cow<'static, str>, LockfilePackage<'static>> {
    entries
        .iter()
        .map(|(path, deps, peers)| {
            let range = |names: &[&str]| -> BTreeMap<Cow<'static, str>, Cow<'static, str>> {
                names
                    .iter()
                    .map(|n| (Cow::Owned((*n).to_owned()), Cow::Borrowed("*")))
                    .collect()
            };
            let pkg = LockfilePackage {
                dependencies: range(deps).into(),
                peer_dependencies: range(peers).into(),
                ..LockfilePackage::default()
            };
            (Cow::Owned((*path).to_owned()), pkg)
        })
        .collect()
}

fn script(location: &str) -> PlannedScript {
    PlannedScript {
        location: location.to_owned(),
        cwd_rel: location.to_owned(),
        bundled_manifest_dir: None,
        event: LifecycleEvent::Install,
        is_workspace: false,
        links_pass: false,
        resolved: None,
        resolved_unset: false,
        integrity: None,
        optional: false,
        dev: false,
        peer: false,
        dev_optional: false,
        optional_remove_paths: Vec::new(),
        optional_remove_uncounted_paths: Vec::new(),
        optional_remove_bins: Vec::new(),
        node_path: None,
    }
}

fn digest(
    nodes: Vec<PlannedNode>,
    entries: &[(&str, &[&str], &[&str])],
    runs: &[&str],
) -> Option<String> {
    let (plan, packages) = (plan(nodes), packages(entries));
    let scripts: Vec<_> = runs.iter().map(|loc| script(loc)).collect();
    plan_build_candidates(&plan, &packages, &scripts, &[], Path::new("/nonexistent"))
        .into_iter()
        .find(|c| c.location.ends_with("node_modules/p"))
        .map(|c| c.key.subtree)
}

#[test]
fn subtree_digest_follows_the_resolved_graph() {
    let base_nodes = || {
        vec![
            node("node_modules/p", sri(1)),
            node("node_modules/d", sri(2)),
            node("node_modules/e", sri(3)),
        ]
    };
    let base_entries: &[(&str, &[&str], &[&str])] = &[
        ("node_modules/p", &["d"], &["missing-peer"]),
        ("node_modules/d", &["e"], &[]),
        ("node_modules/e", &[], &[]),
    ];
    let base = digest(base_nodes(), base_entries, &["node_modules/p"]).unwrap();
    assert_eq!(
        base,
        "bd45670e45bf859d877a1899c1bc509098daaeaf2d1382adddc0ce81bf834004"
    );

    let nested = digest(
        vec![
            node("node_modules/x", sri(9)),
            node("node_modules/x/node_modules/p", sri(1)),
            node("node_modules/x/node_modules/d", sri(2)),
            node("node_modules/e", sri(3)),
        ],
        &[
            ("node_modules/x", &[], &[]),
            ("node_modules/x/node_modules/p", &["d"], &["missing-peer"]),
            ("node_modules/x/node_modules/d", &["e"], &[]),
            ("node_modules/e", &[], &[]),
        ],
        &["node_modules/x/node_modules/p"],
    )
    .unwrap();
    assert_eq!(nested, base);
    let mut with_unrelated = base_nodes();
    with_unrelated.push(node("node_modules/unrelated", sri(8)));
    let mut entries = base_entries.to_vec();
    entries.push(("node_modules/unrelated", &[], &[]));
    assert_eq!(
        digest(with_unrelated, &entries, &["node_modules/p"]).unwrap(),
        base
    );

    let mut differ: Vec<(&str, String)> = Vec::new();
    let mut nodes = base_nodes();
    nodes[2] = node("node_modules/e", sri(4));
    differ.push((
        "transitive",
        digest(nodes, base_entries, &["node_modules/p"]).unwrap(),
    ));
    differ.push((
        "dependency scripts",
        digest(
            base_nodes(),
            base_entries,
            &["node_modules/p", "node_modules/d"],
        )
        .unwrap(),
    ));
    let mut nodes = base_nodes();
    nodes.push(node("node_modules/missing-peer", sri(5)));
    let mut entries = base_entries.to_vec();
    entries.push(("node_modules/missing-peer", &[], &[]));
    differ.push((
        "installed peer",
        digest(nodes, &entries, &["node_modules/p"]).unwrap(),
    ));
    let mut nodes = base_nodes();
    nodes.push(node("node_modules/d/node_modules/e", sri(6)));
    let mut entries = base_entries.to_vec();
    entries.push(("node_modules/d/node_modules/e", &[], &[]));
    differ.push((
        "shadowed",
        digest(nodes, &entries, &["node_modules/p"]).unwrap(),
    ));
    let entries: &[(&str, &[&str], &[&str])] = &[
        ("node_modules/p", &["d"], &["missing-peer"]),
        ("node_modules/d", &["e", "p"], &[]),
        ("node_modules/e", &[], &[]),
    ];
    differ.push((
        "cycle",
        digest(base_nodes(), entries, &["node_modules/p"]).unwrap(),
    ));

    let mut seen = BTreeMap::new();
    seen.insert(base, "base");
    for (name, value) in differ {
        if let Some(previous) = seen.insert(value, name) {
            panic!("{name} digests like {previous}");
        }
    }
}

#[cfg(unix)]
#[test]
fn only_a_folder_a_hit_reproduces_is_saved() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::ingest::check_built_folder;

    let umask = Umask::new(0o022);
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let pkg = dir.path().join("pkg");
    let set_mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    fs::create_dir_all(pkg.join("build/Release")).unwrap();
    fs::create_dir_all(pkg.join("node_modules/dep")).unwrap();
    for d in ["", "build", "build/Release"] {
        set_mode(&pkg.join(d), 0o755);
    }
    fs::write(pkg.join("package.json"), "{}").unwrap();
    set_mode(&pkg.join("package.json"), 0o644);
    fs::write(pkg.join("build/Release/addon.node"), "bin").unwrap();
    set_mode(&pkg.join("build/Release/addon.node"), 0o755);
    symlink("Release/addon.node", pkg.join("build/link")).unwrap();
    let expected = vec!["dep".to_owned()];
    assert_eq!(check_built_folder(&pkg, &expected, &[], umask), Ok(()));

    fs::create_dir(pkg.join("node_modules/.cache")).unwrap();
    assert!(check_built_folder(&pkg, &expected, &[], umask).is_err());
    fs::remove_dir(pkg.join("node_modules/.cache")).unwrap();
    set_mode(&pkg.join("package.json"), 0o600);
    assert!(check_built_folder(&pkg, &expected, &[], umask).is_err());
    set_mode(&pkg.join("package.json"), 0o644);
    set_mode(&pkg.join("build"), 0o700);
    assert!(check_built_folder(&pkg, &expected, &[], umask).is_err());
    set_mode(&pkg.join("build"), 0o755);
    symlink("/usr/bin/python3", pkg.join("build/python3")).unwrap();
    assert!(check_built_folder(&pkg, &expected, &[], umask).is_err());
    fs::remove_file(pkg.join("build/python3")).unwrap();
    symlink("missing", pkg.join("build/dangling")).unwrap();
    assert!(check_built_folder(&pkg, &expected, &[], umask).is_err());
    fs::remove_file(pkg.join("build/dangling")).unwrap();
    assert_eq!(check_built_folder(&pkg, &expected, &[], umask), Ok(()));
}

#[test]
fn bundlers_and_bundled_children_are_not_build_candidates_and_dependents_hash_bundled_subtrees() {
    let mut bundler = node("node_modules/bundler", sri(1));
    bundler.has_bundle_dependencies = true;
    let bundled = PlannedNode {
        kind: PlannedNodeKind::Bundled {
            bundler: bundler.path.clone(),
        },
        mutable: true,
        in_bundle: true,
        ..node("node_modules/bundler/node_modules/inner", sri(7))
    };
    let consumer = node("node_modules/consumer", sri(2));
    let p1 = plan(vec![bundler.clone(), bundled.clone(), consumer.clone()]);
    let pkgs = packages(&[
        ("node_modules/bundler", &["inner"], &[]),
        ("node_modules/bundler/node_modules/inner", &[], &[]),
        ("node_modules/consumer", &["bundler"], &[]),
    ]);
    let root = npm_reflink_testing::TempDir::new().unwrap();
    let scripts = [
        script(&bundler.path),
        script(&bundled.path),
        script(&consumer.path),
    ];
    let c1 = plan_build_candidates(&p1, &pkgs, &scripts, &[], root.path());
    assert_eq!(
        c1.iter().map(|c| c.location.as_str()).collect::<Vec<_>>(),
        ["node_modules/consumer"]
    );

    let scripts_no_inner = [script(&bundler.path), script(&consumer.path)];
    let c2 = plan_build_candidates(&p1, &pkgs, &scripts_no_inner, &[], root.path());
    assert_eq!(c2.len(), 1);
    assert_ne!(c1[0].key.subtree, c2[0].key.subtree);

    let replaced = |seed| {
        let mut p = p1.clone();
        p.unpack_skips.registry_copies.insert(
            bundled.path.clone(),
            Integrity::from_sha512_bytes([seed; 64]),
        );
        plan_build_candidates(&p, &pkgs, &scripts, &[], root.path())[0]
            .key
            .subtree
            .clone()
    };
    assert_ne!(c1[0].key.subtree, replaced(3));
    assert_ne!(replaced(3), replaced(4));

    bundler.kind = node(&bundler.path, sri(9)).kind;
    let p2 = plan(vec![bundler, bundled, consumer]);
    let c3 = plan_build_candidates(&p2, &pkgs, &scripts, &[], root.path());
    assert_eq!(c3.len(), 1);
    assert_ne!(c1[0].key.subtree, c3[0].key.subtree);
}

#[test]
fn a_candidate_lists_direct_dependencies_whose_files_no_script_changes() {
    let bundled = PlannedNode {
        kind: PlannedNodeKind::Bundled {
            bundler: "node_modules/bundler".to_owned(),
        },
        ..node("node_modules/bundler/node_modules/inner", sri(7))
    };
    let with_bins = |node: PlannedNode, bins: &[(&str, &str)]| PlannedNode {
        bins: bins
            .iter()
            .map(|&(name, target)| (name.to_owned(), target.to_owned()))
            .collect(),
        ..node
    };
    let plan = plan(vec![
        node("node_modules/bundler", sri(7)),
        bundled,
        node("node_modules/bundler/node_modules/placed", sri(8)),
        with_bins(
            node("node_modules/built", sri(1)),
            &[("taken", "bin/run.js")],
        ),
        node("node_modules/built/node_modules/nested", sri(2)),
        with_bins(
            node("node_modules/hoisted", sri(3)),
            &[
                ("hoisted", "cli.js"),
                ("alias", "cli.js"),
                ("other", "other.js"),
            ],
        ),
        node("node_modules/scripted", sri(5)),
        node("node_modules/transitive", sri(6)),
    ]);
    let packages = packages(&[
        (
            "node_modules/built",
            &["nested", "hoisted", "scripted", "absent"],
            &[],
        ),
        ("node_modules/built/node_modules/nested", &[], &[]),
        ("node_modules/hoisted", &["transitive"], &[]),
        ("node_modules/scripted", &[], &[]),
        ("node_modules/transitive", &[], &[]),
        ("node_modules/bundler", &["inner", "placed"], &[]),
        ("node_modules/bundler/node_modules/inner", &[], &[]),
        ("node_modules/bundler/node_modules/placed", &["inner"], &[]),
    ]);
    let scripts = [
        script("node_modules/built"),
        script("node_modules/bundler/node_modules/placed"),
        script("node_modules/scripted"),
    ];
    let bin = PlannedBinLink {
        link_rel_path: "node_modules/.bin/hoisted".to_owned(),
        bin_dir_rel: "node_modules/.bin".to_owned(),
        symlink_target: "../hoisted/cli.js".to_owned(),
        node_path: "node_modules/hoisted".to_owned(),
        target_rel_in_pkg: "cli.js".to_owned(),
        workspace_target: None,
        store_target: None,
    };
    let candidates = plan_build_candidates(
        &plan,
        &packages,
        &scripts,
        &[bin],
        Path::new("/nonexistent"),
    );
    let dependency = |name: &str, location: &str, integrity: String| BuildDependency {
        name: name.to_owned(),
        location: location.to_owned(),
        integrity,
        bundle_path: None,
        bins: Vec::new(),
    };
    assert_eq!(
        candidates[0].dependencies,
        [
            BuildDependency {
                bins: vec!["cli.js".to_owned()],
                ..dependency("hoisted", "node_modules/hoisted", sri(3))
            },
            dependency("nested", "node_modules/built/node_modules/nested", sri(2)),
        ]
    );
    assert_eq!(
        candidates[1].dependencies,
        [BuildDependency {
            bundle_path: Some("node_modules/inner".to_owned()),
            ..dependency("inner", "node_modules/bundler/node_modules/inner", sri(7))
        }]
    );
    assert_eq!(
        candidates[0].key.unlinked_bins,
        [":bin/run.js", "hoisted:other.js"],
        "files npm leaves without the execute bit, as another package has their command"
    );
    assert!(candidates[1].key.unlinked_bins.is_empty());
}

#[test]
fn dev_optional_is_normalized_when_dev_or_optional_is_set() {
    let secret = secret();
    let render = |edit: &dyn Fn(&mut BuildKeyInputs)| {
        let mut input = inputs();
        edit(&mut input);
        input.prepare().unwrap().render(&secret)
    };

    assert_eq!(
        render(&|i| {
            i.package.dev = true;
            i.package.dev_optional = true;
        }),
        render(&|i| {
            i.package.dev = true;
            i.package.dev_optional = false;
        }),
    );
    assert_eq!(
        render(&|i| {
            i.package.optional = true;
            i.package.dev_optional = true;
        }),
        render(&|i| {
            i.package.optional = true;
            i.package.dev_optional = false;
        }),
    );
    assert_ne!(render(&|i| i.package.dev_optional = true), render(&|_| {}),);

    let mut dev_node = node("node_modules/dev-pkg", sri(1));
    dev_node.dev = true;
    dev_node.dev_optional = true;
    let mut opt_node = node("node_modules/opt-pkg", sri(2));
    opt_node.optional = true;
    opt_node.dev_optional = true;
    let mut both_node = node("node_modules/dev-opt-pkg", sri(3));
    both_node.dev_optional = true;

    let p = plan(vec![dev_node, opt_node, both_node]);
    let pkgs = packages(&[
        ("node_modules/dev-pkg", &[], &[]),
        ("node_modules/opt-pkg", &[], &[]),
        ("node_modules/dev-opt-pkg", &[], &[]),
    ]);
    let scripts = vec![
        script("node_modules/dev-pkg"),
        script("node_modules/opt-pkg"),
        script("node_modules/dev-opt-pkg"),
    ];
    let root = npm_reflink_testing::TempDir::new().unwrap();
    let candidates = plan_build_candidates(&p, &pkgs, &scripts, &[], root.path());
    let by_loc: BTreeMap<&str, &BuildCandidate> = candidates
        .iter()
        .map(|c| (c.location.as_str(), c))
        .collect();
    assert_eq!(by_loc.len(), 3);
    let c_dev = by_loc["node_modules/dev-pkg"];
    assert!(!c_dev.key.dev_optional && c_dev.key.dev);
    let c_both = by_loc["node_modules/dev-opt-pkg"];
    assert!(c_both.key.dev_optional && !c_both.key.dev && !c_both.key.optional);
    let c_opt = by_loc["node_modules/opt-pkg"];
    assert!(!c_opt.key.dev_optional && c_opt.key.optional);
}

#[test]
fn the_key_secret_is_created_by_one_thread_per_store() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let creating = secret::start_creating_secret(&store).unwrap();
    assert!(secret::start_creating_secret(&store.clone()).is_none());
    let saved_with = secret::secret_or_create(&store).unwrap();
    creating.join().unwrap();
    let kept = GitMemo::new(store.root()).secret().unwrap();
    assert_eq!(kept, Some(saved_with));
}

#[test]
fn a_half_written_key_secret_is_waited_for() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let path = dir.path().join("v2/git/hmac-key");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, [7; 16]).unwrap();
    let writing = store.secret_creation.running.lock().unwrap();
    let read = std::thread::scope(|scope| {
        let read = scope.spawn(|| secret::secret_or_create(&store));
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&path, [7; 32]).unwrap();
        drop(writing);
        read.join().unwrap()
    });
    assert_eq!(read.unwrap(), secret());

    fs::write(&path, [7; 16]).unwrap();
    let broken = secret::secret_or_create(&store).unwrap_err();
    assert_eq!(broken.kind(), io::ErrorKind::InvalidData);
}

#[cfg(unix)]
mod hardlink_mutation;
#[cfg(unix)]
mod repair;
