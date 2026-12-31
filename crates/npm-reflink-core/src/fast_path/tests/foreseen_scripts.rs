use std::collections::BTreeSet;

use npm_reflink_testing::TempDir;
use serde_json::json;

use super::ignored_prepare::linked_fixture;
use crate::{
    eligibility::{NpmConfig, Platform},
    fast_path::{
        run::foreseen_scripts::a_new_tree_runs_scripts,
        scripts::{ScriptPlanOutcome, plan::resolve_plan_scripts},
    },
    policy::ScriptPolicy,
};

#[test]
fn scripts_are_foreseen_as_the_install_later_plans_them() {
    let ignored = &["--ignore-scripts"][..];
    for (npm_major, flags, script, is_workspace, has_dependency_script, runs) in [
        (10, ignored, "prepare", true, false, true),
        (10, ignored, "postinstall", true, true, false),
        (11, ignored, "prepare", true, true, false),
        (12, ignored, "prepare", true, true, false),
        (10, &[], "test", true, false, false),
        (11, &[], "test", true, true, true),
        (11, &[], "postinstall", true, false, true),
        (12, &[], "test", true, true, false),
        (
            12,
            &["--dangerously-allow-all-scripts"],
            "test",
            true,
            true,
            true,
        ),
        (10, ignored, "prepare", false, false, true),
        (11, ignored, "prepare", false, false, false),
        (10, &[], "postinstall", false, false, true),
        (11, &[], "prepare", false, false, true),
        (11, &[], "test", false, false, false),
        (12, &[], "postinstall", false, false, false),
        (
            12,
            &["--dangerously-allow-all-scripts"],
            "postinstall",
            false,
            false,
            true,
        ),
    ] {
        let case =
            format!("npm {npm_major} {flags:?} {script} {is_workspace} {has_dependency_script}");
        let tmp = TempDir::new().unwrap();
        let (mut plan, manifests, store, entries) = linked_fixture(
            &tmp,
            "packages/ws",
            "ws",
            json!({ script: "echo" }),
            is_workspace,
            has_dependency_script,
        );
        plan.ignore_scripts = flags == ignored;
        let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
        let policy = ScriptPolicy::resolve(npm_major, &manifests.root, &config, flags);
        assert_eq!(
            a_new_tree_runs_scripts(tmp.path(), &plan, &manifests, &policy, npm_major),
            runs,
            "{case}"
        );
        let outcome = resolve_plan_scripts(
            tmp.path(),
            &plan,
            r#"{"lockfileVersion":3,"packages":{}}"#,
            &BTreeSet::new(),
            &manifests,
            &entries,
            &store,
            &policy,
            npm_major,
            &|| true,
            false,
        )
        .unwrap();
        let ScriptPlanOutcome::Ready(planned) = outcome else {
            panic!("{case}: expected scripts to be planned");
        };
        assert_eq!(planned.runs_scripts(), runs, "{case}");
    }
}
