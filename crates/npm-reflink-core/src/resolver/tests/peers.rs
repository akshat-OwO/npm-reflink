use std::rc::Rc;

use super::*;
use crate::resolver::{dependencies::Dependencies, package::Package};

const DEEP_LEVELS: usize = 1500;

const VISITS: usize = 1024;

const PEERS: PeerRules = PeerRules {
    are_edges: true,
    are_strict: false,
};

fn resolve_with(
    packages: &Value,
    root: &Value,
    are_edges: bool,
    are_strict: bool,
) -> Result<String, LeftToArborist> {
    let mut cache = NpmCache::holding(packages);
    cache.peers = PeerRules {
        are_edges,
        are_strict,
    };
    cache.resolve(root, None)
}

fn world_with_peers() -> Value {
    json!({
        "host": { "1.0.0": {}, "2.0.0": {} },
        "plugin": { "1.0.0": { "peerDependencies": { "host": "^1.0.0" } } },
        "wide-plugin": { "1.0.0": { "peerDependencies": { "host": "*" } } },
        "shy-plugin": { "1.0.0": {
            "peerDependencies": { "host": "^1.0.0" },
            "peerDependenciesMeta": { "host": { "optional": true } },
        } },
        "app": { "1.0.0": { "dependencies": { "plugin": "1.0.0", "host": "^1.0.0" } } },
    })
}

#[test]
fn peers_are_placed_as_npm_places_them() {
    let world = world_with_peers();
    let cases: &[(&str, Value, Installed<'_>)] = &[
        (
            "a missing peer is installed",
            json!({ "dependencies": { "plugin": "1.0.0" } }),
            &[("host", "1.0.0"), ("plugin", "1.0.0")],
        ),
        (
            "two peers agree on the version the narrow one needs",
            json!({ "dependencies": { "plugin": "1.0.0", "wide-plugin": "1.0.0" } }),
            &[
                ("host", "1.0.0"),
                ("plugin", "1.0.0"),
                ("wide-plugin", "1.0.0"),
            ],
        ),
        (
            "a set that conflicts at the top is nested whole",
            json!({ "dependencies": { "app": "1.0.0", "host": "2.0.0" } }),
            &[
                ("app", "1.0.0"),
                ("app/host", "1.0.0"),
                ("app/plugin", "1.0.0"),
                ("host", "2.0.0"),
            ],
        ),
        (
            "a missing optional peer stays missing",
            json!({ "dependencies": { "shy-plugin": "1.0.0" } }),
            &[("shy-plugin", "1.0.0")],
        ),
    ];
    for (case, root, packages) in cases {
        let lockfile = resolve_with(&world, root, true, false).expect(case);
        assert_eq!(listed(&lockfile), expected(packages), "{case}");
    }
}

#[test]
fn a_conflict_npm_reports_is_left_to_npm_unless_peers_are_ignored() {
    let world = world_with_peers();
    let root = json!({ "dependencies": { "plugin": "1.0.0", "host": "2.0.0" } });
    let left = resolve_with(&world, &root, true, false);
    assert!(
        matches!(left, Err(LeftToArborist::PeerConflict { .. })),
        "{left:?}"
    );
    let ignored = resolve_with(&world, &root, false, false).unwrap();
    assert_eq!(
        listed(&ignored),
        expected(&[("host", "2.0.0"), ("plugin", "1.0.0")])
    );
}

fn peers_that_come_back(kappa_for_alpha: &str) -> Value {
    json!({
        "one": { "2.0.0": { "dependencies": { "zeta": "*" } } },
        "zeta": { "0.3.0": { "peerDependencies": { "@one/kappa": "1.2.3", "alpha": "*" } } },
        "alpha": { "0.3.0": { "peerDependencies": { "@one/kappa": kappa_for_alpha } } },
        "@one/kappa": { "1.2.3": {}, "2.0.0": {} },
    })
}

#[test]
fn only_peers_that_repeat_forever_are_called_endless() {
    let root = json!({ "devDependencies": { "one": "2.0.0" } });
    let endless = resolve_with(&peers_that_come_back(">=2.0.0"), &root, true, false);
    let why = endless.unwrap_err().to_string();
    assert!(why.contains("forever"), "{why}");
    let ends = resolve_with(&peers_that_come_back(">=1.0.0"), &root, true, false).unwrap();
    let packages: Installed<'_> = &[
        ("@one/kappa", "1.2.3 dev"),
        ("alpha", "0.3.0 dev"),
        ("one", "2.0.0 dev"),
        ("zeta", "0.3.0 dev"),
    ];
    assert_eq!(listed(&ends), expected(packages));
}

#[test]
fn only_a_tree_whose_whole_state_returns_is_called_endless() {
    let visit_often = |keeps_another_package_each_time: bool| {
        let mut tree = Tree::new(Dependencies::default());
        let mut visits = Visits::default();
        let mut packages: BTreeMap<Rc<str>, Rc<Package>> = BTreeMap::new();
        let (queue, sets) = (BuildQueue::default(), PeerSets::default());
        (0..VISITS).try_for_each(|visit| {
            let round = if keeps_another_package_each_time {
                visit
            } else {
                0
            };
            let name: Rc<str> = format!("package-{}-{round}", visit % 3).into();
            if let Some(old) = tree.child(ROOT, &name) {
                tree.detach(old);
            }
            let package = packages.entry(Rc::clone(&name)).or_insert_with(|| {
                let manifest = manifest(&name, "1.0.0", &json!({}));
                let names = DeclaredNames::default();
                let manifest = manifest.as_object().unwrap();
                Rc::new(Package::from_packument(&name, manifest, &names, PEERS).unwrap())
            });
            tree.attach(ROOT, &name, Rc::clone(package));
            visits.check(&tree, ROOT, &queue, &BTreeSet::new(), &sets)
        })
    };
    let why = visit_often(false).unwrap_err().to_string();
    assert!(why.contains("forever"), "{why}");
    assert!(visit_often(true).is_ok(), "the tree differs by one package");
}

fn nested_peers(levels: usize, peers_of: impl Fn(usize) -> Value) -> Value {
    let levels = (0..levels).map(|level| {
        let peers = if level + 1 < levels {
            peers_of(level)
        } else {
            json!({})
        };
        let package = json!({ "1.0.0": { "peerDependencies": peers } });
        (format!("level-{level}"), package)
    });
    levels.collect::<Map<_, _>>().into()
}

#[test]
fn peers_nest_without_a_limit() {
    let packages = nested_peers(
        DEEP_LEVELS,
        |level| json!({ format!("level-{}", level + 1): "1.0.0" }),
    );
    let root = json!({ "dependencies": { "level-0": "1.0.0" } });
    let lockfile = resolve_with(&packages, &root, true, false).unwrap();
    assert_eq!(listed(&lockfile).len(), DEEP_LEVELS);
}
