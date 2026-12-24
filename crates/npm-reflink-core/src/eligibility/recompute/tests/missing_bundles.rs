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
