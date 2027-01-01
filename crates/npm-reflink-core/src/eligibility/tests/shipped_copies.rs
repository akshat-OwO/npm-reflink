use serde_json::json;

use super::{unread_bundles::npm_at, *};
use crate::store::{Integrity, Store};

const HOST: &str = "node_modules/host";
const UNNEEDED: &str = "node_modules/host/node_modules/unneeded";

const AS_LISTED: &str = r#"{
    "name": "unneeded", "version": "1.0.0", "license": "MIT", "bin": "cli.js",
    "funding": "https://example.com", "devDependencies": { "tap": "1.0.0" }
}"#;
const WITHOUT_LICENSE: &str = r#"{
    "name": "unneeded", "version": "1.0.0", "bin": "cli.js", "funding": "https://example.com"
}"#;
const WITH_ENGINES: &str = r#"{
    "name": "unneeded", "version": "1.0.0", "license": "MIT", "bin": "cli.js",
    "funding": "https://example.com", "engines": { "node": ">=1" }
}"#;
const ANOTHER_VERSION: &str = r#"{
    "name": "unneeded", "version": "1.0.1", "license": "MIT", "bin": "cli.js",
    "funding": "https://example.com"
}"#;

enum Host {
    Absent,
    Ships(&'static str),
    Lacks(&'static str),
    Describes(&'static str, &'static str),
}

impl Host {
    fn write(&self, folder: &Path) {
        let (version, shipped) = match self {
            Self::Absent => return,
            Self::Ships(version) => (version, Some(AS_LISTED)),
            Self::Lacks(version) => (version, None),
            Self::Describes(version, unneeded) => (version, Some(*unneeded)),
        };
        let bundled = folder.join("node_modules/unneeded");
        fs::create_dir_all(&bundled).unwrap();
        let manifest = json!({ "name": "host", "version": version });
        fs::write(folder.join("package.json"), manifest.to_string()).unwrap();
        if let Some(manifest) = shipped {
            fs::write(bundled.join("package.json"), manifest).unwrap();
        }
    }
}

#[test]
fn a_bundled_package_nothing_needs_stays_only_if_the_bundler_has_it() {
    use Host::{Absent, Describes, Lacks, Ships};
    for (case, args, installed, stored, stays, reads) in [
        ("unknown contents", &["ci"][..], Absent, Absent, false, true),
        ("shipped", &["ci"], Absent, Ships("1.0.0"), true, false),
        ("not shipped", &["ci"], Absent, Lacks("1.0.0"), false, false),
        (
            "npm ci unpacks the bundler again",
            &["ci"],
            Ships("1.0.0"),
            Lacks("1.0.0"),
            false,
            false,
        ),
        ("install", &["install"], Absent, Ships("1.0.0"), true, false),
        (
            "an installed copy",
            &["install"],
            Ships("1.0.0"),
            Absent,
            true,
            false,
        ),
        (
            "a deleted copy",
            &["install"],
            Lacks("1.0.0"),
            Ships("1.0.0"),
            false,
            false,
        ),
        (
            "another installed bundler",
            &["install"],
            Lacks("0.9.0"),
            Ships("1.0.0"),
            true,
            false,
        ),
        (
            "listed fields the shipped copy lacks",
            &["ci"],
            Absent,
            Describes("1.0.0", WITHOUT_LICENSE),
            false,
            false,
        ),
        (
            "listed fields the installed copy lacks",
            &["install"],
            Describes("1.0.0", WITHOUT_LICENSE),
            Ships("1.0.0"),
            false,
            false,
        ),
        (
            "fields the lockfile lacks",
            &["install"],
            Describes("1.0.0", WITH_ENGINES),
            Absent,
            false,
            false,
        ),
        (
            "another shipped version",
            &["ci"],
            Absent,
            Describes("1.0.0", ANOTHER_VERSION),
            false,
            false,
        ),
        (
            "something is omitted",
            &["ci", "--omit=dev"],
            Absent,
            Ships("1.0.0"),
            false,
            false,
        ),
    ] {
        let dir = npm_reflink_testing::TempDir::new().unwrap();
        let dir = dir.path();
        let root =
            json!({ "name": "root", "version": "1.0.0", "dependencies": { "host": "1.0.0" } });
        let integrity = format!("sha512-{}==", "A".repeat(86));
        let lockfile = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": root,
                HOST: {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/host/-/host-1.0.0.tgz",
                    "integrity": integrity,
                    "bundleDependencies": ["unneeded"],
                },
                UNNEEDED: {
                    "version": "1.0.0", "extraneous": true, "inBundle": true, "license": "MIT",
                    "bin": { "unneeded": "cli.js" }, "funding": { "url": "https://example.com" },
                },
            },
        });
        fs::write(dir.join("package.json"), root.to_string()).unwrap();
        fs::write(dir.join("package-lock.json"), lockfile.to_string()).unwrap();
        installed.write(&dir.join(HOST));
        let store = Store::new(dir.join("store"));
        stored.write(&store.entry_path(&Integrity::parse(&integrity).unwrap()));
        let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let decision = evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &argv,
            test_platform(),
            &BTreeMap::new(),
            None,
            Some(&npm_at(dir, "12.2.3")),
            &IntegrityDirs {
                store_dir: Some(store.root().to_owned()),
                ..IntegrityDirs::default()
            },
        )
        .decision;
        let Eligibility::Eligible(plan) = decision else {
            unreachable!("{case}: {decision:?}")
        };
        let is_planned = plan.nodes.iter().any(|node| node.path == UNNEEDED);
        let unread = &plan.unpack_skips.unread_bundlers;
        assert_eq!(
            (is_planned, unread.contains(HOST)),
            (stays, reads),
            "{case}"
        );
    }
}
