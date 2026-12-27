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
                tree.forget_detached();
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

fn entry_at<'l>(lockfile: &'l Value, location: &str) -> Option<&'l Value> {
    lockfile["packages"].get(location)
}

#[test]
fn a_package_only_an_optional_peer_wants_stays_until_a_lockfile_exists() {
    const UNNEEDED: &str = "node_modules/tool/node_modules/yaml";
    let cache = NpmCache::holding(&json!({
        "tool": { "1.0.0": { "dependencies": { "loader": "*" } } },
        "loader": { "1.0.0": {
            "peerDependencies": { "yaml": "^2.0.0" },
            "peerDependenciesMeta": { "yaml": { "optional": true } },
        } },
        "yaml": { "1.0.0": {}, "2.0.0": {} },
        "other": { "1.0.0": {} },
    }));
    let root = json!({ "dependencies": { "tool": "*", "yaml": "^1.0.0" } });
    let fresh = cache.resolve(&root, None).unwrap();
    let written: Value = serde_json::from_str(&fresh).unwrap();
    let kept = entry_at(&written, UNNEEDED).unwrap();
    assert_eq!(kept["extraneous"], true);
    assert_eq!(kept.get("peer"), None);

    let added = json!({ "dependencies": { "tool": "*", "yaml": "^1.0.0", "other": "*" } });
    let updated = cache.resolve(&added, Some(&fresh)).unwrap();
    let written: Value = serde_json::from_str(&updated).unwrap();
    assert_eq!(entry_at(&written, UNNEEDED), None);
    assert!(entry_at(&written, "node_modules/other").is_some());
}

#[test]
fn a_package_that_lost_every_dependent_is_left_to_an_npm_that_skips_it() {
    let mut cache = NpmCache::holding(&json!({
        "app": { "1.0.0": { "dependencies": { "plugin": "1.0.0", "user": "1.0.0" } } },
        "plugin": { "1.0.0": { "peerDependencies": { "lib": "*" } }, "2.0.0": {} },
        "user": { "1.0.0": { "dependencies": { "lib": "1.0.0" } }, "2.0.0": {} },
        "lib": { "1.0.0": {}, "2.0.0": {} },
    }));
    let root = json!({ "dependencies": { "app": "*", "plugin": "2.0.0", "user": "2.0.0" } });
    let written: Value = serde_json::from_str(&cache.resolve(&root, None).unwrap()).unwrap();
    let lost = entry_at(&written, "node_modules/lib").unwrap();
    assert_eq!(lost["extraneous"], true, "{written}");

    cache.downloads_without_dependents = false;
    let left = cache.resolve(&root, None);
    let why = left.map_err(|why| why.to_string()).unwrap_err();
    assert!(why.contains("no dependents left"), "{why}");
}

#[test]
fn a_peer_npm_puts_into_a_removed_package_is_placed_again() {
    let cache = NpmCache::holding(&json!({
        "app": {
            "1.0.0": { "peerDependencies": { "kit": "*" } },
            "2.0.0": { "dependencies": { "plugin": "*" } },
        },
        "plugin": { "1.0.0": { "peerDependencies": { "app": "1.0.0" } } },
        "kit": { "1.0.0": {} },
    }));
    let root = json!({ "dependencies": { "app": "1.0.0 || 2.0.0" } });
    assert_eq!(
        listed(&cache.resolve(&root, None).unwrap()),
        expected(&[("app", "1.0.0"), ("kit", "1.0.0")])
    );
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
