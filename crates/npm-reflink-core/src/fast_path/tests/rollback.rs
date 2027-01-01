use std::collections::BTreeMap;

use crate::{
    eligibility::{PlannedNode, PlannedNodeKind},
    fast_path::publish::rollback::PublishedTree,
};

fn node(path: &str, kind: PlannedNodeKind) -> PlannedNode {
    PlannedNode {
        path: path.to_owned(),
        name: path.rsplit('/').next().unwrap().to_owned(),
        version: Some("1.0.0".to_owned()),
        kind,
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

fn package(path: &str) -> PlannedNode {
    node(
        path,
        PlannedNodeKind::Package {
            integrity: "sha512-AAAA".to_owned(),
            resolved: None,
            derived: None,
        },
    )
}

fn link(path: &str) -> PlannedNode {
    node(
        path,
        PlannedNodeKind::Link {
            link_target: "shared".to_owned(),
        },
    )
}

fn removed_after_a_failure(trees: &[(&str, bool)], nodes: &[PlannedNode]) -> Vec<String> {
    let mut trees: Vec<PublishedTree> = trees
        .iter()
        .map(|(path, existed)| PublishedTree {
            path: (*path).to_owned(),
            existed: *existed,
            was_non_directory: false,
            identity: None,
            lockfile: None,
        })
        .collect();
    PublishedTree::keep_what_npm_keeps(&mut trees, nodes);
    trees.into_iter().map(|tree| tree.path).collect()
}

#[test]
fn a_rollback_keeps_folders_that_hold_only_links() {
    let nodes = [
        package("node_modules/a"),
        link("ws/node_modules/shared"),
        package("ws/sub/node_modules/a"),
        link("fresh/links/node_modules/shared"),
        package("made/deep/y/node_modules/a"),
        link("made/z/node_modules/shared"),
        package("outer/node_modules/b"),
        link("outer/node_modules/b/node_modules/shared"),
    ];
    let trees = [
        ("ws/node_modules", false),
        ("ws/sub/node_modules", true),
        ("fresh", false),
        ("made", false),
        ("outer/node_modules", false),
        ("node_modules", true),
    ];
    assert_eq!(
        removed_after_a_failure(&trees, &nodes),
        ["ws/sub/node_modules", "made", "node_modules"]
    );
}
