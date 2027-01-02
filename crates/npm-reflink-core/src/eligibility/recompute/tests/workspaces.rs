use super::*;

#[test]
fn a_repeat_install_clears_dev_optional_only_on_the_bundled_child() {
    let root = json!({
        "name": "project", "workspaces": ["packages/*"],
        "optionalDependencies": {"host": "1.0.0"},
    });
    let workspace = json!({
        "name": "w", "version": "1.0.0", "devDependencies": {"host": "1.0.0"},
    });
    let host = json!({
        "devOptional": true, "bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"},
    });
    let installed = json!({
        "node_modules/w": {"resolved": "packages/w", "link": true},
        HOST: package("host", host),
        INNER: {"version": "1.0.0", "inBundle": true, "devOptional": true},
    });
    let packages = with_fields(
        installed.clone(),
        json!({"": root, "packages/w": workspace}),
    );
    for npm in ["11.21.3", NPM_12] {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "package.json", &root);
        write(dir.path(), "packages/w/package.json", &workspace);
        let trees = [packages.clone(), installed.clone()];
        for (file, lockfile) in saved_by_install(dir.path(), npm, trees, None) {
            assert_eq!(flags(&lockfile, HOST), ["devOptional"], "npm {npm}, {file}");
            assert!(flags(&lockfile, INNER).is_empty(), "npm {npm}, {file}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_newer_workspace_refreshes_bundled_licenses_in_both_lockfiles() {
    use std::{
        os::unix::fs::symlink,
        time::{Duration, SystemTime},
    };

    use crate::hidden_lockfile::noop_tree_state;

    for (newer, add, hidden_license, license, expected) in [
        (false, false, Some("MIT"), None, json!("MIT")),
        (true, false, Some("MIT"), None, Value::Null),
        (true, false, None, None, Value::Null),
        (true, true, None, None, Value::Null),
        (
            true,
            false,
            Some("MIT"),
            Some(json!({"type":"ISC"})),
            json!("ISC"),
        ),
        (
            true,
            true,
            Some("MIT"),
            Some(json!("Apache-2.0")),
            json!("Apache-2.0"),
        ),
    ] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let mut root =
            json!({"name":"project","workspaces":["packages/*"],"dependencies":{"host":"1.0.0"}});
        let workspace = json!({"name":"w","version":"1.0.0"});
        let host = json!({"bundleDependencies":["inner"],"dependencies":{"inner":"1.0.0"}});
        let mut installed = json!({
            "node_modules/w":{"resolved":"packages/w","link":true},
            "packages/w":workspace,
            HOST:package("host", host.clone()),
            INNER:{"version":"1.0.0","inBundle":true},
        });
        let lock = |packages| json!({"name":"project","lockfileVersion":3,"requires":true,"packages":packages});
        let mut packages = installed.clone();
        packages[INNER]["license"] = json!("MIT");
        if let Some(value) = hidden_license {
            installed[INNER]["license"] = json!(value);
        }
        if add {
            root["dependencies"]["extra"] = json!("1.0.0");
            packages["node_modules/extra"] = package("extra", json!({}));
        }
        write(dir, "package.json", &root);
        write(dir, "packages/w/package.json", &workspace);
        write(
            dir,
            &format!("{HOST}/package.json"),
            &with_fields(host, json!({"name":"host","version":"1.0.0"})),
        );
        symlink("../packages/w", dir.join("node_modules/w")).unwrap();
        write(
            dir,
            "package-lock.json",
            &lock(with_fields(packages, json!({"":root}))),
        );
        let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
        let manifests = ProjectManifests::load_from_dir(dir).unwrap();
        let mut inner = json!({"name":"inner","version":"1.0.0"});
        if let Some(value) = license {
            inner["license"] = value;
        }
        write(dir, &format!("{INNER}/package.json"), &inner);
        write(dir, HIDDEN_LOCKFILE_REL, &lock(installed));
        let mut plan = planned(dir, NPM_12, "install");
        let written = SystemTime::now() + Duration::from_secs(2);
        for (file, time) in [
            (HIDDEN_LOCKFILE_REL, written),
            (
                "packages/w",
                if newer {
                    written + Duration::from_secs(2)
                } else {
                    written - Duration::from_secs(2)
                },
            ),
        ] {
            fs::File::open(dir.join(file))
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        if add {
            let (delta, licenses) =
                crate::reconcile::plan_reconcile_with_licenses(dir, &plan, None).unwrap();
            let staged = delta.staged();
            assert!(staged.contains("node_modules/extra"));
            plan.use_reread_licenses(&licenses, Some(&staged));
            plan.use_installed_bundles(dir, &raw, &manifests, Some(&staged))
                .unwrap();
        } else {
            let tree = noop_tree_state(dir, &plan, &manifests, Some(&raw)).unwrap();
            assert_eq!(tree.reread_at.is_some(), newer);
            if tree.installed_bundles_differ {
                plan.use_reread_licenses(&tree.bundle_licenses, None);
                plan.use_installed_bundles(dir, &raw, &manifests, None)
                    .unwrap();
            }
        }
        plan.write_lockfile_saves(&raw, &manifests.root_format);
        let saved = plan
            .noop_lockfile_save
            .as_ref()
            .map_or(raw.as_str(), |s| s.contents.as_str());
        let hidden =
            format_hidden_lockfile_with_mode(&raw, &plan, &manifests, HiddenBinMode::PreserveRaw)
                .unwrap();
        for text in [saved, &hidden] {
            let lock: Value = serde_json::from_str(text).unwrap();
            let entry = &lock["packages"][INNER];
            assert_eq!(entry["inBundle"], true);
            assert_eq!(
                entry.get("license"),
                (!expected.is_null()).then_some(&expected),
                "newer={newer}, add={add}, hidden_license={hidden_license:?}"
            );
        }
    }
}
