use std::collections::BTreeMap;

use crate::{
    eligibility::{PlannedNode, PlannedNodeKind},
    fast_path::prefetch_session::{
        early_staging::{Parent, StagedNode},
        fit::{parent_of, staged_under, unfit_nodes},
    },
    store::Integrity,
    umask::Umask,
};

fn node(path: &str, kind: PlannedNodeKind) -> PlannedNode {
    PlannedNode {
        path: path.to_owned(),
        name: path.rsplit('/').next().unwrap_or(path).to_owned(),
        version: None,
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

fn package_with(path: &str, integrity: &Integrity) -> PlannedNode {
    node(
        path,
        PlannedNodeKind::Package {
            integrity: integrity.to_sri(),
            resolved: None,
            derived: None,
        },
    )
}

#[test]
fn staged_packages_fit_only_the_same_package_at_the_same_path() {
    let a = Integrity::from_sha512_bytes([1; 64]);
    let b = Integrity::from_sha512_bytes([2; 64]);
    let staged = |integrity: Integrity| StagedNode::Package {
        integrity,
        mutable: false,
        npm_umask: Umask::new(0o022),
    };
    let done: BTreeMap<String, StagedNode> = [
        ("node_modules/a".to_owned(), staged(a)),
        ("node_modules/a/node_modules/b".to_owned(), staged(b)),
    ]
    .into();
    let fits = |nodes: &[PlannedNode]| {
        let planned: BTreeMap<&str, &PlannedNode> =
            nodes.iter().map(|n| (n.path.as_str(), n)).collect();
        unfit_nodes(&done, &planned, |_, _| true)
    };
    let same = [
        package_with("node_modules/a", &a),
        package_with("node_modules/a/node_modules/b", &b),
        package_with("node_modules/c", &b),
    ];
    assert_eq!(fits(&same), Vec::<String>::new());
    assert_eq!(
        fits(&[
            package_with("node_modules/a", &b),
            package_with("node_modules/a/node_modules/b", &b),
        ]),
        ["node_modules/a", "node_modules/a/node_modules/b"]
    );
    assert_eq!(
        fits(&[package_with("node_modules/a", &a)]),
        ["node_modules/a/node_modules/b"]
    );
    let nested: BTreeMap<String, StagedNode> =
        [("node_modules/a/node_modules/b".to_owned(), staged(b))].into();
    let outer = [
        package_with("node_modules/a", &a),
        package_with("node_modules/a/node_modules/b", &b),
    ];
    let planned: BTreeMap<&str, &PlannedNode> =
        outer.iter().map(|n| (n.path.as_str(), n)).collect();
    assert_eq!(
        unfit_nodes(&nested, &planned, |_, _| true),
        ["node_modules/a/node_modules/b"]
    );
    let planned: BTreeMap<&str, &PlannedNode> =
        outer[1..].iter().map(|n| (n.path.as_str(), n)).collect();
    assert!(unfit_nodes(&nested, &planned, |_, _| true).is_empty());
    assert_eq!(
        fits(&[
            node(
                "node_modules/a",
                PlannedNodeKind::Link {
                    link_target: "packages/a".to_owned(),
                },
            ),
            package_with("node_modules/a/node_modules/b", &b),
        ]),
        ["node_modules/a", "node_modules/a/node_modules/b"]
    );
    let planned: BTreeMap<&str, &PlannedNode> = same.iter().map(|n| (n.path.as_str(), n)).collect();
    assert_eq!(
        unfit_nodes(&done, &planned, |node, staged| {
            (node.path == "node_modules/a")
                == matches!(staged, StagedNode::Package { mutable: true, .. })
        }),
        ["node_modules/a", "node_modules/a/node_modules/b"]
    );
}

#[test]
fn staged_packages_fit_only_the_same_npm_umask() {
    let a = Integrity::from_sha512_bytes([1; 64]);
    let b = Integrity::from_sha512_bytes([2; 64]);
    let staged = |integrity: Integrity, umask: u32| StagedNode::Package {
        integrity,
        mutable: false,
        npm_umask: Umask::new(umask),
    };
    let done: BTreeMap<String, StagedNode> = [
        ("node_modules/a".to_owned(), staged(a, 0o000)),
        ("node_modules/a/node_modules/b".to_owned(), staged(b, 0o077)),
        (
            "node_modules/l".to_owned(),
            StagedNode::Link {
                target: "packages/l".to_owned(),
            },
        ),
    ]
    .into();
    let nodes = [
        package_with("node_modules/a", &a),
        package_with("node_modules/a/node_modules/b", &b),
        node(
            "node_modules/l",
            PlannedNodeKind::Link {
                link_target: "packages/l".to_owned(),
            },
        ),
    ];
    let planned: BTreeMap<&str, &PlannedNode> =
        nodes.iter().map(|n| (n.path.as_str(), n)).collect();
    let under = |umask: u32| {
        unfit_nodes(&done, &planned, |_, node| {
            staged_under(node, Umask::new(umask))
        })
    };
    assert_eq!(
        under(0o000),
        ["node_modules/a/node_modules/b"],
        "b was staged under another umask"
    );
    assert_eq!(
        under(0o077),
        ["node_modules/a", "node_modules/a/node_modules/b"],
        "b goes with a"
    );
    assert_eq!(
        under(0o022),
        ["node_modules/a", "node_modules/a/node_modules/b"]
    );
}

#[test]
fn parent_of_finds_the_nearest_planned_node() {
    let nodes = [
        package("node_modules/a"),
        package("node_modules/a/node_modules/b/node_modules/c"),
        node(
            "node_modules/ws",
            PlannedNodeKind::Link {
                link_target: "packages/ws".to_owned(),
            },
        ),
        package("packages/ws/node_modules/d"),
        package("node_modules/.store/e@1/node_modules/e"),
    ];
    let planned: BTreeMap<&str, &PlannedNode> =
        nodes.iter().map(|n| (n.path.as_str(), n)).collect();
    assert_eq!(parent_of("node_modules/a", &planned), Parent::None);
    assert_eq!(
        parent_of("node_modules/a/node_modules/b/node_modules/c", &planned),
        Parent::Package("node_modules/a".to_owned())
    );
    assert_eq!(
        parent_of("node_modules/ws/node_modules/x", &planned),
        Parent::Other
    );
    assert_eq!(
        parent_of("packages/ws/node_modules/d", &planned),
        Parent::None
    );
    assert_eq!(
        parent_of("node_modules/.store/e@1/node_modules/e", &planned),
        Parent::None
    );
}
