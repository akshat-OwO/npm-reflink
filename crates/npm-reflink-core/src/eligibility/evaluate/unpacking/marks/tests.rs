use serde_json::{Value, json};

use super::*;

const OUTER: &str = "node_modules/outer";
const INNER: &str = "node_modules/inner";

#[test]
fn marks_that_follow_the_projects_own_bundles_still_count_as_changes() {
    let plain = || {
        json!({
            OUTER: { "version": "1.0.0", "dependencies": { "inner": "1.0.0" } },
            INNER: { "version": "1.0.0" },
        })
    };
    let marked = || {
        let mut packages = plain();
        packages[OUTER]["inBundle"] = json!(true);
        packages[INNER]["inBundle"] = json!(true);
        packages
    };
    let member_copy = |fields: Value, bundles: Value| {
        json!({
            "member": { "version": "1.0.0", "bundleDependencies": bundles },
            "member/node_modules/outer": fields,
        })
    };
    for (case, installed, locked, root_bundles) in [
        (
            "the project starts to bundle a package",
            plain(),
            marked(),
            json!(["outer"]),
        ),
        (
            "the project stops to bundle a package",
            marked(),
            plain(),
            json!([]),
        ),
        (
            "a workspace starts to bundle a package",
            member_copy(json!({}), json!([])),
            member_copy(json!({ "inBundle": true }), json!(["outer"])),
            json!([]),
        ),
        (
            "a workspace stops to bundle a package",
            member_copy(json!({ "inBundle": true }), json!(["outer"])),
            member_copy(json!({}), json!([])),
            json!([]),
        ),
    ] {
        let before = packages_of(&installed);
        let mut after = before.clone();
        let mut locked = locked;
        locked[""] = json!({ "bundleDependencies": root_bundles });
        let reinstalled = mark_bundles_as_planned(&mut after, &plan_of(&packages_of(&locked)));
        assert_eq!(after, before, "{case}");
        assert!(reinstalled.is_empty(), "{case}");
    }
}

#[test]
fn a_mark_that_a_left_out_package_changes_matches_the_plan() {
    let listed = json!({
        "": { "dependencies": { "host": "1.0.0" } },
        "node_modules/host": {
            "dependencies": { "inner": "1.0.0" },
            "bundleDependencies": ["inner"],
        },
        "node_modules/host/node_modules/inner": {
            "inBundle": true,
            "optionalDependencies": { "host": "0.3.0" },
        },
        "node_modules/host/node_modules/host": {
            "version": "0.3.0",
            "inBundle": true,
            "dependencies": { "leaf": "1.0.0" },
        },
        "node_modules/host/node_modules/leaf": { "version": "1.0.0", "inBundle": true },
    });
    let mut installed = packages_of(&listed);
    installed.remove("");
    installed.remove("node_modules/host/node_modules/host");
    let leaf = "node_modules/host/node_modules/leaf";
    installed.get_mut(leaf).unwrap().in_bundle = false;

    let reinstalled = mark_bundles_as_planned(&mut installed, &plan_of(&packages_of(&listed)));
    assert!(installed[leaf].in_bundle);
    assert!(reinstalled.is_empty());
}

#[test]
fn a_left_out_package_matters_only_when_an_installed_one_can_reach_it() {
    let listed = |needed: &str| {
        json!({
            "": { "dependencies": { "wasm": "1.0.0", "host": "1.0.0" } },
            "node_modules/helper": { "version": "2.0.0" },
            "node_modules/wasm": { "bundleDependencies": ["core", "helper"] },
            "node_modules/wasm/node_modules/core": {
                "inBundle": true,
                "dependencies": { needed: "1.0.0" },
            },
            "node_modules/wasm/node_modules/helper": { "version": "1.0.0", "inBundle": true },
            "node_modules/dev-tool": { "dependencies": { "helper": "1.0.0" } },
            "node_modules/dev-tool/node_modules/helper": { "version": "1.0.0" },
            "node_modules/host": { "bundleDependencies": ["inner"] },
            "node_modules/host/node_modules/inner": { "inBundle": true },
            "node_modules/host/node_modules/helper": { "version": "1.0.0" },
        })
    };
    let bundle = "node_modules/wasm";
    let tool = "node_modules/dev-tool";
    let copy = "node_modules/host/node_modules/helper";
    for (case, needed, left_out, matters) in [
        ("a bundle that needs only itself", "helper", bundle, false),
        ("a bundle that needs the bundler", "host", bundle, true),
        ("a bundle that lacks a package", "absent", bundle, false),
        ("a copy in a left-out package", "helper", tool, false),
        ("a copy in an installed package", "helper", copy, true),
    ] {
        let listed = listed(needed);
        let listed = listed.as_object().unwrap();
        let mut installed = listed.clone();
        installed.retain(|loc, _| !loc.is_empty() && !loc.starts_with(left_out));
        let moved = packages_with_moved_edges(listed, &installed);
        assert_eq!(!moved.is_empty(), matters, "{case}");
    }
}

#[test]
fn a_left_out_package_changes_the_marks_below_the_project_and_its_workspaces() {
    let listed = |project: &str| {
        let folder = |name: &str| format!("{project}node_modules/{name}");
        let top = project.trim_end_matches('/');
        let mut packages = json!({ "": {} });
        packages[top] = json!({
            "dependencies": { "host": "1.0.0", "leaf": "1.0.0", "other": "1.0.0" },
            "bundleDependencies": ["host"],
        });
        packages[folder("host")] = json!({
            "inBundle": true,
            "dependencies": { "kept": "1.0.0" },
            "optionalDependencies": { "skipped": "1.0.0" },
        });
        packages[folder("skipped")] = json!({
            "inBundle": true,
            "dependencies": { "leaf": "1.0.0", "kept": "1.0.0" },
        });
        packages[folder("leaf")] = json!({
            "inBundle": true,
            "dependencies": { "twig": "1.0.0" },
        });
        packages[folder("twig")] = json!({ "inBundle": true });
        packages[folder("kept")] = json!({ "inBundle": true });
        packages[folder("other")] = json!({});
        packages
    };
    for project in ["", "member/"] {
        let listed = listed(project);
        let listed = listed.as_object().unwrap();
        let mut installed = listed.clone();
        installed.remove("");
        installed.remove(&format!("{project}node_modules/skipped"));
        assert_eq!(
            marks_changed_by_left_out(listed, &installed, false),
            BTreeMap::from([
                (format!("{project}node_modules/leaf"), false),
                (format!("{project}node_modules/twig"), false),
            ]),
            "below `{project}`"
        );
    }
}

fn packages_of(packages: &Value) -> Packages<'_> {
    with_root(packages.as_object().unwrap(), None).unwrap()
}

fn plan_of(packages: &Packages<'_>) -> Plan {
    let platform = Platform::new("linux", "x64", None::<String>);
    let lockfile = json!({ "lockfileVersion": 3, "packages": { "": {} } }).to_string();
    let manifests = ProjectManifests {
        root: Manifest::default(),
        root_format: Default::default(),
        workspaces: BTreeMap::new(),
        raw_text: BTreeMap::new(),
    };
    let evaluated = Eligibility::evaluate(
        "ci",
        &[],
        &NpmConfig::new(platform),
        &Lockfile::parse(&lockfile).unwrap(),
        &manifests,
    );
    let Eligibility::Eligible(mut plan) = evaluated else {
        panic!("{evaluated:?}");
    };
    plan.unpack_skips.project_bundles = project_bundles(packages);
    plan.nodes = packages
        .iter()
        .filter(|(loc, _)| is_inside_node_modules(loc))
        .map(|(loc, entry)| PlannedNode {
            path: loc.to_string(),
            name: location_folder_name(loc).to_owned(),
            version: None,
            kind: PlannedNodeKind::Package {
                integrity: String::new(),
                resolved: None,
                derived: None,
            },
            mutable: false,
            in_bundle: entry.in_bundle,
            has_bundle_dependencies: entry.has_bundle_dependencies(),
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        })
        .collect();
    *plan
}
