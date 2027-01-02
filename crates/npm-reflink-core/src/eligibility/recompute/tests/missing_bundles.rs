use super::*;

#[test]
fn a_bundler_without_its_bundle_still_unsets_flags() {
    let root = json!({
        "name": "project",
        "devDependencies": {"extra": "1.0.0"}, "dependencies": {"needs": "1.0.0"},
    });
    let peer = json!({
        "bundleDependencies": ["inner"], "optional": true,
        "peerDependencies": {"extra": "2.0.0"}, "peerDependenciesMeta": {"extra": {"optional": true}},
    });
    let packages = json!({
        "": root,
        HOST: entry("host", peer),
        "node_modules/extra": entry("extra", json!({"dev": true, "optionalDependencies": {"middle": "1.0.0"}})),
        "node_modules/middle": entry("middle", json!({"optional": true, "dependencies": {"host": "1.0.0"}})),
        "node_modules/needs": entry("needs", json!({"optionalDependencies": {"middle": "1.0.0"}})),
    });
    let dir = TempDir::new().unwrap();
    let lock =
        json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    write(dir.path(), "package.json", &root);
    write(dir.path(), "package-lock.json", &lock);
    let resolved = IntegrityDirs {
        resolved_lockfile: Some(lock.to_string().into()),
        ..IntegrityDirs::default()
    };
    let plan = planned_with(dir.path(), NPM_10, "install", &resolved);
    let mut hidden = packages["node_modules/extra"].clone();
    plan.recomputed
        .apply("node_modules/extra", hidden.as_object_mut().unwrap());
    let hidden = json!({"packages": {"extra": hidden}});
    assert_eq!(flags(&hidden, "extra"), ["devOptional"]);
}

#[test]
fn a_package_keeps_its_flags_when_the_tarball_has_its_own_copy() {
    const OUTER: &str = "node_modules/leaf";
    let root = json!({
        "name": "project",
        "dependencies": {"asks": "1.0.0", "host": "1.0.0", "inner": "1.0.0"},
    });
    let needs_leaf = json!({"dependencies": {"leaf": "1.0.0"}});
    let asks = json!({
        "peerDependencies": {"leaf": "1.0.0"}, "peerDependenciesMeta": {"leaf": {"optional": true}},
    });
    let unread = json!({
        "": root,
        HOST: entry("host", json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}})),
        "node_modules/inner": entry("inner", needs_leaf.clone()),
        OUTER: entry("leaf", json!({"peer": true})),
        "node_modules/asks": entry("asks", asks),
    });
    let bundled = json!({"version": "1.0.0", "inBundle": true});
    let read = with_fields(
        unread.clone(),
        json!({
            INNER: with_fields(bundled.clone(), needs_leaf),
            "node_modules/host/node_modules/leaf": bundled,
        }),
    );
    let dir = TempDir::new().unwrap();
    write(dir.path(), "package.json", &root);
    for npm in ["11.6.1", NPM_11_6_2] {
        let [mut recomputed, replanned] = [&unread, &read].map(|packages| {
            let lock = json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
            write(dir.path(), "package-lock.json", &lock);
            planned(dir.path(), npm, "install").recomputed
        });
        recomputed.add_bundled(replanned);
        let mut outer = read[OUTER].clone();
        recomputed.apply(OUTER, outer.as_object_mut().unwrap());
        assert_eq!(outer, read[OUTER], "npm {npm}");
    }
}

#[test]
fn npm_keeps_the_tarball_fields_of_a_package_the_skipped_bundle_does_not_ship() {
    const BESIDE: &str = "node_modules/host/node_modules/beside";
    let root = json!({"name": "project", "optionalDependencies": {"unfit": "1.0.0"}});
    let optional = |name: &str, fields| with_flags(entry(name, fields), &["optional"]);
    let packages = json!({
        "": root,
        "node_modules/unfit": optional("unfit", json!({
            "os": ["win32"], "dependencies": {"host": "1.0.0"},
        })),
        HOST: optional("host", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        INNER: {
            "version": "1.0.0", "inBundle": true, "optional": true,
            "optionalDependencies": {"beside": "1.0.0"},
        },
        BESIDE: with_flags(optional("beside", json!({})), &["inBundle"]),
    });
    for (omits_resolved, ships_beside) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let mut packages = packages.clone();
        if omits_resolved {
            packages[BESIDE].as_object_mut().unwrap().remove("resolved");
        }
        let dir = TempDir::new().unwrap();
        let dir = dir.path();
        let store = Store::new(dir.join("store"));
        let integrity: Integrity = packages[HOST]["integrity"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let shipped = ["inner", "beside"]
            .into_iter()
            .take(1 + usize::from(ships_beside));
        for name in shipped {
            write(
                &store.entry_path(&integrity),
                &format!("node_modules/{name}/package.json"),
                &json!({"name": name, "version": "1.0.0", "optionalDependencies": {}}),
            );
        }
        let lock = json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
        write(dir, "package.json", &root);
        write(dir, "package-lock.json", &lock);
        let dirs = IntegrityDirs {
            store_dir: Some(store.root().to_owned()),
            ..IntegrityDirs::default()
        };
        let plan = planned_with(dir, NPM_10, "install", &dirs);
        assert_eq!(
            plan.recomputed.read_from_disk.contains(BESIDE),
            ships_beside,
            "omit-lockfile-registry-resolved: {omits_resolved}, the tarball ships it: {ships_beside}"
        );
    }
}

#[test]
fn bundles_load_by_depth_and_reverse_name_on_npm_11_6_1() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"alpha": "1.0.0", "zeta": "1.0.0", "target": "1.0.0"},
    });
    let same_depth = json!({
        "": root,
        "node_modules/alpha": entry("alpha", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0", "target": "1.0.0"},
        })),
        "node_modules/alpha/node_modules/inner": {"version": "1.0.0", "inBundle": true},
        "node_modules/zeta": entry("zeta", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        "node_modules/zeta/node_modules/inner": {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"target": "1.0.0"},
            "peerDependenciesMeta": {"target": {"optional": true}},
        },
        "node_modules/target": entry("target", json!({})),
    });
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": same_depth}),
    );
    let plan = planned(dir, "11.6.1", "ci");
    assert_eq!(plan.recomputed.flags.get("node_modules/target"), None);

    let root = json!({"name": "project", "dependencies": {"alpha": "1.0.0", "zeta": "1.0.0"}});
    let by_depth = json!({
        "": root,
        "node_modules/alpha": entry("alpha", json!({"dependencies": {"deep": "1.0.0"}})),
        "node_modules/alpha/node_modules/deep": entry("deep", json!({
            "bundleDependencies": ["leaf"], "dependencies": {"leaf": "1.0.0"},
        })),
        "node_modules/alpha/node_modules/deep/node_modules/leaf": {"version": "1.0.0", "inBundle": true},
        "node_modules/zeta": entry("zeta", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        "node_modules/zeta/node_modules/inner": {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"alpha": "1.0.0"},
        },
    });
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": by_depth}),
    );
    let plan = planned(dir, "11.6.1", "ci");
    assert_eq!(plan.recomputed.flags.get("node_modules/alpha"), None);
}

#[test]
fn unpacked_skipped_bundler_suppresses_its_unlisted_bundled_edges() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({"name": "project", "dependencies": {"target": "1.0.0"}});
    let optional = |name: &str, fields| with_flags(entry(name, fields), &["optional"]);
    let packages = json!({
        "": root,
        "node_modules/target": entry("target", json!({
            "peer": true,
            "dependencies": {"holder": "1.0.0"},
            "optionalDependencies": {"unfit": "1.0.0"},
        })),
        "node_modules/unfit": optional("unfit", json!({
            "cpu": ["arm64"], "bundleDependencies": ["missing"],
            "dependencies": {"target": "1.0.0"},
        })),
        "node_modules/holder": entry("holder", json!({"optionalDependencies": {"win": "1.0.0"}})),
        "node_modules/win": optional("win", json!({
            "os": ["win32"], "optionalDependencies": {"mid": "1.0.0"},
        })),
        "node_modules/win/node_modules/mid": optional("mid", json!({
            "dependencies": {"target": "1.0.0", "peerer": "1.0.0"},
        })),
        "node_modules/win/node_modules/peerer": optional("peerer", json!({
            "optionalDependencies": {"deep": "1.0.0"},
            "peerDependencies": {"target": "1.0.0"},
            "peerDependenciesMeta": {"target": {"optional": true}},
        })),
        "node_modules/win/node_modules/peerer/node_modules/deep": optional("deep", json!({
            "os": ["linux"], "bundleDependencies": ["target"],
            "dependencies": {"target": "1.0.0"},
        })),
    });
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    let plan = planned(dir, "11.6.1", "ci");
    assert_eq!(
        plan.recomputed
            .flags
            .get("node_modules/target")
            .map(|f| f.peer),
        Some(false)
    );
}

#[test]
fn deeper_newly_unpacked_bundles_stay_absent_at_shallower_depths() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"alias": "1.0.0", "holder": "1.0.0"},
        "optionalDependencies": {"target": "1.0.0"},
    });
    let packages = json!({
        "": root,
        "node_modules/target": entry("target", json!({"optional": true, "peer": true})),
        "node_modules/alias": entry("alias", json!({
            "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
        })),
        "node_modules/alias/node_modules/inner": {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"target": "1.0.0", "holder": "1.0.0"},
            "peerDependenciesMeta": {"target": {"optional": true}},
        },
        "node_modules/holder": entry("holder", json!({"dependencies": {"mid": "1.0.0"}})),
        "node_modules/holder/node_modules/mid": entry("mid", json!({
            "bundleDependencies": ["target"], "dependencies": {"target": "1.0.0"},
        })),
        "node_modules/holder/node_modules/mid/node_modules/target": {
            "version": "1.0.0", "inBundle": true,
        },
    });
    let lock =
        json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages})
            .to_string();
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &serde_json::from_str(&lock).unwrap(),
    );
    let npm_dir = dir.join("npm");
    write(
        &npm_dir,
        "package.json",
        &json!({"name": "npm", "version": "11.6.1"}),
    );
    let config = NpmConfig::load(
        dir,
        &BTreeMap::new(),
        None,
        &NpmRuntime {
            node_exec_path: dir.join("node"),
            npm_dir,
            node_version: Some("v22.0.0".to_owned()),
        },
        Platform::new("linux", "x64", Some("glibc")),
    );
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let unpacked: BTreeSet<String> = [
        "node_modules/alias/node_modules/inner".to_owned(),
        "node_modules/holder/node_modules/mid/node_modules/target".to_owned(),
    ]
    .into_iter()
    .collect();
    let eval = |unpacked: &BTreeSet<String>| {
        evaluate_lockfile_raw(
            dir,
            "ci",
            &[],
            &config,
            &manifests,
            &lock,
            &BTreeMap::new(),
            None,
            &IntegrityDirs::default(),
            None,
            unpacked,
            None,
        )
        .unwrap()
    };
    assert_eq!(
        eval(&BTreeSet::new())
            .recomputed
            .flags
            .get("node_modules/target"),
        None
    );
    let plan = eval(&unpacked);
    assert_eq!(
        plan.recomputed
            .flags
            .get("node_modules/target")
            .map(|f| f.peer),
        Some(false)
    );
}

#[test]
fn depth_walk_respects_resolved_key_order_on_npm_11_6_1() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({"name": "project", "dependencies": {"host": "1.0.0"}});
    let packages = json!({
        "": root,
        HOST: entry("host", json!({
            "bundleDependencies": ["a_dep", "z_peer_back"],
            "dependencies": {"a_dep": "1.0.0", "z_peer_back": "1.0.0"},
        })),
        "node_modules/host/node_modules/a_dep": {"version": "1.0.0", "inBundle": true},
        "node_modules/host/node_modules/z_peer_back": {
            "version": "1.0.0", "inBundle": true,
            "peerDependencies": {"host": "1.0.0"},
        },
    });
    let lock =
        json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages})
            .to_string();
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &serde_json::from_str(&lock).unwrap(),
    );
    let sorted = planned(dir, "11.6.1", "ci");
    assert_eq!(sorted.recomputed.flags.get(HOST), None);

    let mut orders = BTreeMap::new();
    orders.insert(
        HOST.to_owned(),
        crate::linked::ManifestKeyOrder {
            dependencies: vec!["z_peer_back".to_owned(), "a_dep".to_owned()],
            ..Default::default()
        },
    );
    let dirs = IntegrityDirs {
        resolved_key_orders: Some(Arc::new(orders)),
        ..IntegrityDirs::default()
    };
    let ordered = planned_with(dir, "11.6.1", "ci", &dirs);
    assert_eq!(
        ordered.recomputed.flags.get(HOST).map(|f| f.peer),
        Some(true)
    );
}

#[test]
fn earlier_skipped_bundler_keeps_its_unlisted_edge_hidden_for_deeper_walks() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"asks": "1.0.0"},
        "optionalDependencies": {"unfit": "1.0.0"},
    });
    let optional = |name: &str, fields| with_flags(entry(name, fields), &["optional"]);
    let packages = json!({
        "": root,
        "node_modules/asks": entry("asks", json!({
            "peerDependencies": {"target": "1.0.0"},
            "peerDependenciesMeta": {"target": {"optional": true}},
        })),
        "node_modules/target": entry("target", json!({"peer": true})),
        "node_modules/unfit": optional("unfit", json!({
            "os": ["win32"],
            "dependencies": {"host": "1.0.0", "mid": "1.0.0"},
        })),
        "node_modules/host": optional("host", json!({
            "bundleDependencies": ["target"],
            "dependencies": {"target": "1.0.0"},
        })),
        "node_modules/mid": optional("mid", json!({
            "dependencies": {"deep": "1.0.0"},
        })),
        "node_modules/mid/node_modules/deep": optional("deep", json!({
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0", "host": "1.0.0"},
        })),
        "node_modules/mid/node_modules/deep/node_modules/inner": {
            "version": "1.0.0", "inBundle": true, "optional": true,
        },
    });
    let store = Store::new(dir.join("store"));
    let integrity: Integrity = packages["node_modules/host"]["integrity"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    write(
        &store.entry_path(&integrity),
        "node_modules/target/package.json",
        &json!({"name": "target", "version": "1.0.0"}),
    );
    write(dir, "package.json", &root);
    write(
        dir,
        "package-lock.json",
        &json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages}),
    );
    let dirs = IntegrityDirs {
        store_dir: Some(store.root().to_owned()),
        ..IntegrityDirs::default()
    };
    let plan = planned_with(dir, "11.6.1", "ci", &dirs);
    assert_eq!(plan.recomputed.flags.get("node_modules/target"), None);
}

#[test]
fn packages_inside_a_skipped_bundler_use_the_copy_it_ships() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"target": "1.0.0"},
        "optionalDependencies": {"unfit": "1.0.0"},
    });
    let optional = |name: &str, fields| with_flags(entry(name, fields), &["optional"]);
    let packages = json!({
        "": root,
        "node_modules/target": entry("target", json!({})),
        "node_modules/unfit": optional("unfit", json!({
            "os": ["win32"],
            "dependencies": {"host": "1.0.0"},
        })),
        HOST: optional("host", json!({
            "bundleDependencies": ["target"],
            "dependencies": {"kid": "1.0.0", "target": "1.0.0"},
        })),
        "node_modules/host/node_modules/kid": optional("kid", json!({
            "peerDependencies": {"target": "1.0.0"},
        })),
    });
    let store = Store::new(dir.join("store"));
    let integrity: Integrity = packages[HOST]["integrity"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    write(
        &store.entry_path(&integrity),
        "node_modules/target/package.json",
        &json!({"name": "target", "version": "1.0.0"}),
    );
    let lock =
        json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    write(dir, "package.json", &root);
    write(dir, "package-lock.json", &lock);
    let dirs = IntegrityDirs {
        store_dir: Some(store.root().to_owned()),
        ..IntegrityDirs::default()
    };
    let plan = planned_with(dir, "11.6.1", "ci", &dirs);
    assert_eq!(plan.recomputed.flags.get("node_modules/target"), None);
}

#[test]
fn bundles_load_in_reverse_lockfile_and_diff_order_on_npm_11_6_1() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"a_b": "1.0.0", "a-b": "1.0.0", "target": "1.0.0"},
    });
    let a_underscore = entry(
        "a_b",
        json!({
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0", "target": "1.0.0"},
        }),
    );
    let a_dash = entry(
        "a-b",
        json!({
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0"},
        }),
    );
    let inner_plain = json!({"version": "1.0.0", "inBundle": true});
    let inner_peer = json!({
        "version": "1.0.0", "inBundle": true,
        "peerDependencies": {"target": "1.0.0"},
        "peerDependenciesMeta": {"target": {"optional": true}},
    });
    let target = entry("target", json!({}));
    let lock = format!(
        "{{\"name\":\"project\",\"lockfileVersion\":3,\"requires\":true,\"packages\":{{\
        \"\":{root},\
        \"node_modules/a_b\":{a_underscore},\
        \"node_modules/a_b/node_modules/inner\":{inner_plain},\
        \"node_modules/a-b\":{a_dash},\
        \"node_modules/a-b/node_modules/inner\":{inner_peer},\
        \"node_modules/target\":{target}\
        }}}}"
    );
    write(dir, "package.json", &root);
    fs::write(dir.join("package-lock.json"), &lock).unwrap();
    let lockfile_order = planned(dir, "11.6.1", "ci");
    assert_eq!(
        lockfile_order.recomputed.flags.get("node_modules/target"),
        None
    );

    let dirs = IntegrityDirs {
        resolved_bundle_order: Some(Arc::new(vec![
            "node_modules/a_b".to_owned(),
            "node_modules/a-b".to_owned(),
        ])),
        ..IntegrityDirs::default()
    };
    let diff_order = planned_with(dir, "11.6.1", "ci", &dirs);
    assert_eq!(
        diff_order
            .recomputed
            .flags
            .get("node_modules/target")
            .map(|f| f.peer),
        Some(true)
    );
}

#[test]
fn repeat_install_with_kept_bundle_replays_skipped_bundlers_in_order_and_hides_unlisted_edges() {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    let root = json!({
        "name": "project",
        "dependencies": {"kept": "1.0.0", "asks": "1.0.0", "target": "1.0.0"},
        "optionalDependencies": {"unfit": "1.0.0"},
    });
    let optional = |name: &str, fields| with_flags(entry(name, fields), &["optional"]);
    let packages = json!({
        "": root,
        "node_modules/kept": entry("kept", json!({
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0"},
        })),
        "node_modules/kept/node_modules/inner": {"version": "1.0.0", "inBundle": true},
        "node_modules/asks": entry("asks", json!({
            "peerDependencies": {"shadowed": "1.0.0"},
            "peerDependenciesMeta": {"shadowed": {"optional": true}},
        })),
        "node_modules/shadowed": entry("shadowed", json!({"peer": true})),
        "node_modules/target": entry("target", json!({})),
        "node_modules/unfit": optional("unfit", json!({
            "os": ["win32"],
            "dependencies": {"alpha": "1.0.0", "zeta": "1.0.0", "host": "1.0.0"},
        })),
        "node_modules/alpha": optional("alpha", json!({
            "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0"},
        })),
        "node_modules/alpha/node_modules/inner": {
            "version": "1.0.0", "inBundle": true, "optional": true,
            "peerDependencies": {"target": "1.0.0"},
            "peerDependenciesMeta": {"target": {"optional": true}},
        },
        "node_modules/zeta": optional("zeta", json!({
            "integrity": "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA==",
            "bundleDependencies": ["inner"],
            "dependencies": {"inner": "1.0.0", "target": "1.0.0"},
        })),
        "node_modules/zeta/node_modules/inner": {
            "version": "1.0.0", "inBundle": true, "optional": true,
        },
        "node_modules/host": optional("host", json!({
            "integrity": "sha512-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA==",
            "bundleDependencies": ["shadowed"],
            "dependencies": {"shadowed": "1.0.0"},
        })),
    });
    let mut installed = packages.clone();
    for missing in [
        "",
        "node_modules/unfit",
        "node_modules/alpha",
        "node_modules/alpha/node_modules/inner",
        "node_modules/zeta",
        "node_modules/zeta/node_modules/inner",
        "node_modules/host",
    ] {
        installed.as_object_mut().unwrap().remove(missing);
    }
    let store = Store::new(dir.join("store"));
    for (loc, bundled, manifest) in [
        (
            "node_modules/alpha",
            "node_modules/inner/package.json",
            json!({
                "name": "inner", "version": "1.0.0",
                "peerDependencies": {"target": "1.0.0"},
                "peerDependenciesMeta": {"target": {"optional": true}},
            }),
        ),
        (
            "node_modules/zeta",
            "node_modules/inner/package.json",
            json!({"name": "inner", "version": "1.0.0"}),
        ),
        (
            "node_modules/host",
            "node_modules/shadowed/package.json",
            json!({"name": "shadowed", "version": "1.0.0"}),
        ),
    ] {
        let integrity: Integrity = packages[loc]["integrity"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        write(&store.entry_path(&integrity), bundled, &manifest);
    }
    let lock = json!({
        "name": "project", "lockfileVersion": 3, "requires": true, "packages": packages,
    });
    let hidden = json!({
        "name": "project", "lockfileVersion": 3, "packages": installed,
    });
    write(dir, "package.json", &root);
    write(dir, "package-lock.json", &lock);
    write(dir, "node_modules/.package-lock.json", &hidden);
    let lock_raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let replay_with_order = |npm: &str,
                             force_replay: bool,
                             start_peer: Option<bool>,
                             order: &[&str]| {
        let dirs = IntegrityDirs {
            store_dir: Some(store.root().to_owned()),
            resolved_lockfile: Some(lock_raw.clone().into()),
            resolved_bundle_order: Some(Arc::new(order.iter().map(|s| (*s).to_owned()).collect())),
            ..IntegrityDirs::default()
        };
        let mut plan = planned_with(dir, npm, "install", &dirs);
        if force_replay {
            plan.recomputed.forgets_skipped = true;
        }
        plan.recomputed.changed_by_loading.clear();
        match start_peer {
            Some(peer) => {
                plan.recomputed.flags.insert(
                    "node_modules/target".to_owned(),
                    crate::ideal_tree::DepFlags {
                        dev: false,
                        optional: false,
                        dev_optional: false,
                        peer,
                        extraneous: false,
                    },
                );
            }
            None => {
                plan.recomputed.flags.remove("node_modules/target");
            }
        }
        plan.use_installed_bundles(dir, &lock_raw, &manifests, Some(&BTreeSet::new()))
            .unwrap();
        plan
    };

    let npm10 = replay_with_order(
        NPM_10,
        false,
        None,
        &[
            "node_modules/zeta",
            "node_modules/alpha",
            "node_modules/host",
            "node_modules/kept",
        ],
    );
    assert!(npm10.recomputed.forgets_skipped);
    assert_eq!(npm10.recomputed.flags.get("node_modules/shadowed"), None);

    let zeta_then_alpha = replay_with_order(
        "11.6.1",
        true,
        None,
        &[
            "node_modules/zeta",
            "node_modules/alpha",
            "node_modules/host",
            "node_modules/kept",
        ],
    );
    assert_eq!(
        zeta_then_alpha
            .recomputed
            .flags
            .get("node_modules/target")
            .map(|f| f.peer),
        Some(true)
    );
    assert_eq!(
        zeta_then_alpha
            .recomputed
            .flags
            .get("node_modules/shadowed"),
        None
    );

    let alpha_then_zeta = replay_with_order(
        "11.6.1",
        true,
        Some(true),
        &[
            "node_modules/alpha",
            "node_modules/zeta",
            "node_modules/host",
            "node_modules/kept",
        ],
    );
    assert_eq!(
        alpha_then_zeta
            .recomputed
            .flags
            .get("node_modules/target")
            .map(|f| f.peer),
        Some(false)
    );
    assert_eq!(
        alpha_then_zeta
            .recomputed
            .flags
            .get("node_modules/shadowed"),
        None
    );
}
