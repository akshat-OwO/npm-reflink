use std::fmt::Write as _;

use super::*;

const TOP_LEVEL_COUNT: usize = 2_000;
const NESTED_COUNT: usize = 1_000;
const DEV_COUNT: usize = 500;
const OPT_MATCH_COUNT: usize = 500;
const OPT_SKIP_COUNT: usize = 500;
const BUNDLER_COUNT: usize = 100;
const BUNDLED_PER_BUNDLER: usize = 4;
const TOTAL_LOCKFILE_PACKAGES: usize = TOP_LEVEL_COUNT
    + NESTED_COUNT
    + DEV_COUNT
    + OPT_MATCH_COUNT
    + OPT_SKIP_COUNT
    + BUNDLER_COUNT
    + BUNDLER_COUNT * BUNDLED_PER_BUNDLER;

fn generate_five_thousand_package_project() -> (String, ProjectManifests<'static>) {
    assert_eq!(TOTAL_LOCKFILE_PACKAGES, 5_000);

    let mut root_deps = String::with_capacity(64 * 1024);
    let mut root_dev_deps = String::with_capacity(16 * 1024);
    let mut root_opt_deps = String::with_capacity(32 * 1024);
    let mut packages = String::with_capacity(1_500_000);

    let push_dep = |buf: &mut String, name: &str| {
        if !buf.is_empty() {
            buf.push(',');
        }
        let _ = write!(buf, "\"{name}\":\"1.0.0\"");
    };

    for i in 0..TOP_LEVEL_COUNT {
        push_dep(&mut root_deps, &format!("pkg-{i:04}"));
    }
    for i in 0..BUNDLER_COUNT {
        push_dep(&mut root_deps, &format!("bundler-{i:03}"));
    }
    for i in 0..DEV_COUNT {
        push_dep(&mut root_dev_deps, &format!("dev-{i:04}"));
    }
    for i in 0..OPT_MATCH_COUNT {
        push_dep(&mut root_opt_deps, &format!("opt-match-{i:04}"));
    }
    for i in 0..OPT_SKIP_COUNT {
        push_dep(&mut root_opt_deps, &format!("opt-skip-{i:04}"));
    }

    let root_manifest_raw = format!(
        "{{\"name\":\"scale-5k\",\"version\":\"1.0.0\",\"dependencies\":{{{root_deps}}},\
         \"devDependencies\":{{{root_dev_deps}}},\"optionalDependencies\":{{{root_opt_deps}}}}}"
    );

    let _ = write!(
        packages,
        "\"\":{{\"name\":\"scale-5k\",\"version\":\"1.0.0\",\"dependencies\":{{{root_deps}}},\
         \"devDependencies\":{{{root_dev_deps}}},\"optionalDependencies\":{{{root_opt_deps}}}}}"
    );

    for i in 0..TOP_LEVEL_COUNT {
        let name = format!("pkg-{i:04}");
        if i < NESTED_COUNT {
            let nested = format!("nested-{i:04}");
            let _ = write!(
                packages,
                ",\"node_modules/{name}\":{{\"version\":\"1.0.0\",\
                 \"resolved\":\"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\
                 \"integrity\":\"{ZERO_SRI}\",\"dependencies\":{{\"{nested}\":\"2.0.0\"}}}}",
            );
            let _ = write!(
                packages,
                ",\"node_modules/{name}/node_modules/{nested}\":{{\"version\":\"2.0.0\",\
                 \"resolved\":\"https://registry.npmjs.org/{nested}/-/{nested}-2.0.0.tgz\",\
                 \"integrity\":\"{SRI_C}\"}}",
            );
        } else {
            let _ = write!(
                packages,
                ",\"node_modules/{name}\":{{\"version\":\"1.0.0\",\
                 \"resolved\":\"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\
                 \"integrity\":\"{ZERO_SRI}\"}}",
            );
        }
    }

    for i in 0..DEV_COUNT {
        let name = format!("dev-{i:04}");
        let _ = write!(
            packages,
            ",\"node_modules/{name}\":{{\"version\":\"1.0.0\",\
             \"resolved\":\"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\
             \"integrity\":\"{ZERO_SRI}\",\"dev\":true}}",
        );
    }

    for i in 0..OPT_MATCH_COUNT {
        let name = format!("opt-match-{i:04}");
        let _ = write!(
            packages,
            ",\"node_modules/{name}\":{{\"version\":\"1.0.0\",\
             \"resolved\":\"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\
             \"integrity\":\"{ZERO_SRI}\",\"optional\":true,\
             \"os\":[\"linux\"],\"cpu\":[\"x64\"]}}",
        );
    }

    for i in 0..OPT_SKIP_COUNT {
        let name = format!("opt-skip-{i:04}");
        let _ = write!(
            packages,
            ",\"node_modules/{name}\":{{\"version\":\"1.0.0\",\
             \"resolved\":\"https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz\",\
             \"integrity\":\"{ZERO_SRI}\",\"optional\":true,\
             \"os\":[\"win32\"],\"cpu\":[\"arm64\"]}}",
        );
    }

    for b in 0..BUNDLER_COUNT {
        let bundler = format!("bundler-{b:03}");
        let mut bdeps = String::new();
        let mut blist = String::new();
        for k in 0..BUNDLED_PER_BUNDLER {
            let child = format!("bundled-{b:03}-{k}");
            if k > 0 {
                bdeps.push(',');
                blist.push(',');
            }
            let _ = write!(bdeps, "\"{child}\":\"1.0.0\"");
            let _ = write!(blist, "\"{child}\"");
        }
        let _ = write!(
            packages,
            ",\"node_modules/{bundler}\":{{\"version\":\"1.0.0\",\
             \"resolved\":\"https://registry.npmjs.org/{bundler}/-/{bundler}-1.0.0.tgz\",\
             \"integrity\":\"{ZERO_SRI}\",\"dependencies\":{{{bdeps}}},\
             \"bundleDependencies\":[{blist}]}}",
        );
        for k in 0..BUNDLED_PER_BUNDLER {
            let child = format!("bundled-{b:03}-{k}");
            let _ = write!(
                packages,
                ",\"node_modules/{bundler}/node_modules/{child}\":\
                 {{\"version\":\"1.0.0\",\"inBundle\":true}}",
            );
        }
    }

    let lock_raw = format!(
        "{{\"name\":\"scale-5k\",\"version\":\"1.0.0\",\"lockfileVersion\":3,\
         \"requires\":true,\"packages\":{{{packages}}}}}"
    );
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: JsonFormat::default(),
        root: Manifest::parse(&root_manifest_raw).unwrap().into_owned(),
        workspaces: BTreeMap::new(),
    };
    (lock_raw, manifests)
}

fn node_modules_depth(path: &str) -> usize {
    path.matches("node_modules/").count()
}

#[test]
fn five_thousand_package_lockfile_plans_omits_and_formats_hidden_lockfile_cleanly() {
    let (lock_raw, manifests) = generate_five_thousand_package_project();
    let lock = Lockfile::parse(&lock_raw).unwrap();
    assert_eq!(
        lock.packages.as_ref().unwrap().len(),
        TOTAL_LOCKFILE_PACKAGES + 1
    );

    let cfg = NpmConfig::new(linux_glibc()).with_npm_major(Some(11));

    let expected_installed = TOTAL_LOCKFILE_PACKAGES - OPT_SKIP_COUNT;
    let expected_bundled = BUNDLER_COUNT * BUNDLED_PER_BUNDLER;
    let expected_registry = expected_installed - expected_bundled;

    for cmd in ["ci", "install"] {
        let Eligibility::Eligible(plan) = Eligibility::evaluate(cmd, &[], &cfg, &lock, &manifests)
        else {
            panic!("expected 5,000-package `{cmd}` to be eligible");
        };

        assert_eq!(plan.nodes.len(), expected_installed, "cmd={cmd}");
        let bundled_count = plan
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, PlannedNodeKind::Bundled { .. }))
            .count();
        let package_count = plan
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, PlannedNodeKind::Package { .. }))
            .count();
        assert_eq!(bundled_count, expected_bundled, "cmd={cmd}");
        assert_eq!(package_count, expected_registry, "cmd={cmd}");

        let mut unique_paths = BTreeSet::new();
        let mut prev_depth = 0usize;
        for node in &plan.nodes {
            let depth = node_modules_depth(&node.path);
            assert!(
                depth >= prev_depth,
                "cmd={cmd}: depth decreased at `{}` ({depth} < {prev_depth})",
                node.path
            );
            prev_depth = depth;
            assert!(
                unique_paths.insert(node.path.as_str()),
                "cmd={cmd}: duplicate planned node `{}`",
                node.path
            );
            assert!(
                !node.path.starts_with("node_modules/opt-skip-"),
                "cmd={cmd}: mismatched optional `{}` must not be planned",
                node.path
            );
        }

        if cmd == "ci" {
            let hidden_raw = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap();
            let hidden: Value = serde_json::from_str(&hidden_raw).unwrap();
            let hidden_pkgs = hidden["packages"].as_object().unwrap();
            assert_eq!(hidden_pkgs.len(), expected_installed);
            assert!(!hidden_pkgs.contains_key(""));
            for path in &unique_paths {
                assert!(
                    hidden_pkgs.contains_key(*path),
                    "hidden lockfile missing `{path}`"
                );
            }
            for b in 0..BUNDLER_COUNT {
                for k in 0..BUNDLED_PER_BUNDLER {
                    let key =
                        format!("node_modules/bundler-{b:03}/node_modules/bundled-{b:03}-{k}");
                    assert_eq!(
                        hidden_pkgs[&key]["inBundle"],
                        Value::Bool(true),
                        "bundled entry `{key}` lost inBundle flag"
                    );
                }
            }
        }
    }

    let Eligibility::Eligible(omit_dev_plan) =
        Eligibility::evaluate("ci", &["--omit=dev"], &cfg, &lock, &manifests)
    else {
        panic!("expected 5,000-package `ci --omit=dev` to be eligible");
    };
    assert_eq!(omit_dev_plan.nodes.len(), expected_installed - DEV_COUNT);
    assert!(
        omit_dev_plan
            .nodes
            .iter()
            .all(|n| !n.path.starts_with("node_modules/dev-"))
    );
}
