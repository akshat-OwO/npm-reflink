use super::{
    linked::{package, plan, strings, write_package},
    *,
};
use crate::{eligibility::InstallStrategy, fast_path::NpmTree};

const KEPT: &str = "node_modules/kept";
const NEW: &str = "node_modules/@scope/new";
const ADDED: &str = "node_modules/added";

#[test]
fn an_update_from_npms_tree_stops_when_the_folders_changed_after_npm_read_them() {
    type Edit = fn(&Path);
    let cases: [(&str, Edit, bool); 5] = [
        ("same folders", |_| {}, true),
        (
            "new package with old times",
            |dir| {
                write_package(dir, NEW);
                make_old(dir, &["node_modules", "node_modules/@scope", NEW]);
            },
            false,
        ),
        (
            "replaced package",
            |dir| {
                fs::remove_dir_all(dir.join(KEPT)).unwrap();
                write_package(dir, KEPT);
            },
            false,
        ),
        (
            "removed package with old times",
            |dir| {
                fs::remove_dir_all(dir.join(KEPT)).unwrap();
                make_old(dir, &["node_modules"]);
            },
            false,
        ),
        (
            "command folder",
            |dir| {
                fs::create_dir(dir.join("node_modules/.bin")).unwrap();
                make_old(dir, &["node_modules"]);
            },
            true,
        ),
    ];
    for (case, edit, is_planned) in cases {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let dir = tmp.path();
        write_package(dir, KEPT);
        make_old(dir, &["node_modules", KEPT]);
        let read = SystemTime::now() - Duration::from_secs(60);
        let lockfile = serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                KEPT: {
                    "version": "1.0.0",
                    "resolved": format!("https://registry.test/{KEPT}.tgz"),
                    "integrity": "sha512-AAAA",
                },
            },
        });
        let tree = NpmTree {
            lockfile: lockfile.to_string(),
            read_at_ms: read
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis()
                .try_into()
                .unwrap(),
        };
        edit(dir);
        let mut plan = plan();
        plan.install_strategy = InstallStrategy::Hoisted;
        plan.linked = None;
        plan.nodes = vec![package(KEPT, &[]), package(ADDED, &[])];
        let planned = plan_reconcile_with_licenses(dir, &plan, Some(&tree));
        match planned {
            Ok((delta, _)) => {
                assert!(is_planned, "{case}");
                assert_eq!(delta.added, strings(&[ADDED]), "{case}");
            }
            Err(why) => {
                assert!(!is_planned, "{case}: {why}");
                assert_eq!(why, "node_modules changed after npm read it", "{case}");
            }
        }
    }
}

fn make_old(dir: &Path, folders: &[&str]) {
    for rel in folders {
        fs::File::open(dir.join(rel))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .unwrap();
    }
}
