use serde_json::{Value, json};

use super::*;
use crate::lockfile::Lockfile;

const BUNDLER: &str = "node_modules/host";
const UNNEEDED: &str = "node_modules/host/node_modules/unneeded";

#[test]
fn only_a_plain_copy_in_an_installed_bundler_comes_back() {
    let both = |bundler: Value, unneeded: Value| {
        let mut packages = json!({
            BUNDLER: { "version": "1.0.0", "bundleDependencies": ["unneeded"] },
            UNNEEDED: { "version": "1.0.0", "inBundle": true, "extraneous": true },
        });
        for (loc, fields) in [(BUNDLER, bundler), (UNNEEDED, unneeded)] {
            for (key, value) in fields.as_object().unwrap() {
                packages[loc][key] = value.clone();
            }
        }
        packages
    };
    let host = |fields: Value| both(fields, json!({}));
    let unneeded = |fields: Value| both(json!({}), fields);
    for (case, packages, comes_back) in [
        ("a plain copy", host(json!({})), true),
        (
            "a bundler for development",
            host(json!({ "dev": true })),
            true,
        ),
        (
            "a bundler without the name",
            host(json!({ "bundleDependencies": ["other"] })),
            false,
        ),
        (
            "an extraneous bundler",
            host(json!({ "extraneous": true })),
            false,
        ),
        (
            "an optional bundler",
            host(json!({ "optional": true })),
            false,
        ),
        (
            "a bundler only optional packages need",
            host(json!({ "devOptional": true })),
            false,
        ),
        (
            "a bundler in a bundle",
            host(json!({ "inBundle": true })),
            false,
        ),
        ("a linked bundler", host(json!({ "link": true })), false),
        (
            "a copy outside the bundle",
            unneeded(json!({ "inBundle": false })),
            false,
        ),
        (
            "a copy from the registry",
            unneeded(json!({ "resolved": "https://r/u.tgz" })),
            false,
        ),
        (
            "a copy with a dependency",
            unneeded(json!({ "dependencies": { "a": "1" } })),
            false,
        ),
        (
            "a copy with a peer",
            unneeded(json!({ "peerDependencies": { "a": "1" } })),
            false,
        ),
        (
            "a copy with a bundle",
            unneeded(json!({ "bundleDependencies": ["a"] })),
            false,
        ),
        (
            "a copy with a script",
            unneeded(json!({ "hasInstallScript": true })),
            false,
        ),
        (
            "a copy with another flag",
            unneeded(json!({ "peer": true })),
            false,
        ),
    ] {
        let raw = json!({ "lockfileVersion": 3, "packages": packages }).to_string();
        let lockfile = Lockfile::parse(&raw).unwrap();
        let packages = lockfile.packages.as_ref().unwrap();
        assert_eq!(
            comes_back_with_its_bundler(packages, UNNEEDED),
            comes_back,
            "{case}"
        );
    }
}
