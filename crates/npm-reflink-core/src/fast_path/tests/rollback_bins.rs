use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use npm_reflink_testing::TempDir;
use proptest::{prelude::*, strategy::ValueTree as _, test_runner::TestRunner};
use serde_json::{Map, Value, json};

use crate::{
    bin_links::plan_bin_links,
    eligibility::{Eligibility, NpmConfig, Plan, PlannedNodeKind, Platform},
    fast_path::publish::{
        leftovers::{LinkedBins, MadeForPackages, TreeRollback},
        rollback::PublishedTree,
    },
    hidden_lockfile::format_hidden_lockfile,
    lockfile::{Lockfile, Manifest, ProjectManifests},
};

const PROJECTS: usize = 1500;
const LINKED: &str = "--install-strategy=linked";
const TREES: [&str; 2] = ["node_modules", "packages/w/node_modules"];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Required,
    Dev,
    Optional,
    OtherPlatform,
    OtherEngine,
    Extraneous,
    InWorkspace,
}

#[derive(Clone, Debug)]
struct Package {
    name: &'static str,
    kind: Kind,
    bin: Value,
}

#[derive(Clone, Debug)]
struct Project {
    packages: [Package; 5],
    workspace_bin: Value,
    saved_workspace_bin: Value,
    project_bin: Value,
    links_to_itself: bool,
    skipped_ones_link: bool,
    bundles: bool,
    prunes: bool,
    npm: &'static str,
    command: &'static str,
    flag: &'static str,
}

fn bins_of(
    names: &'static [&'static str],
    targets: &'static [&'static str],
) -> impl Strategy<Value = Value> {
    let bins = prop::collection::btree_map(
        prop::sample::select(names),
        prop::sample::select(targets),
        0..3,
    );
    bins.prop_map(|bins| {
        if bins.is_empty() {
            Value::Null
        } else {
            json!(bins)
        }
    })
}

fn normalized_bin() -> impl Strategy<Value = Value> {
    bins_of(&["t", "u", "v"], &["cli.js", "sub/cli.js"])
}

fn any_bin() -> impl Strategy<Value = Value> {
    prop_oneof![
        8 => normalized_bin(),
        1 => Just(json!("./cli.js")),
        1 => bins_of(&["t", "./u", "", ".."], &["cli.js", "sub/../cli.js", "../cli.js", ""]),
    ]
}

fn any_package(name: &'static str) -> impl Strategy<Value = Package> {
    let kind = prop::sample::select(&[
        Kind::Required,
        Kind::Required,
        Kind::Dev,
        Kind::Optional,
        Kind::OtherPlatform,
        Kind::OtherPlatform,
        Kind::OtherEngine,
        Kind::Extraneous,
        Kind::InWorkspace,
    ]);
    (kind, any_bin()).prop_map(move |(kind, bin)| Package { name, kind, bin })
}

fn any_project() -> impl Strategy<Value = Project> {
    let packages = ["a", "@s/b", "B", "t", "z"].map(any_package);
    (
        packages,
        [
            any_bin().boxed(),
            normalized_bin().boxed(),
            normalized_bin().boxed(),
        ],
        any::<[bool; 5]>(),
        prop::sample::select(&[
            "10.9.11", "11.0.0", "11.3.0", "11.6.1", "11.6.2", "11.21.3", "12.2.3",
        ]),
        prop::sample::select(&["ci", "install"]),
        prop::sample::select(&["", "--omit=dev", "--omit=optional", LINKED, LINKED]),
    )
        .prop_map(
            |(
                packages,
                bins,
                [
                    is_stale,
                    links_to_itself,
                    skipped_ones_link,
                    bundles,
                    prunes,
                ],
                npm,
                command,
                flag,
            )| {
                let [workspace_bin, other_bin, project_bin] = bins;
                let saved = if is_stale {
                    other_bin
                } else {
                    workspace_bin.clone()
                };
                Project {
                    packages,
                    workspace_bin,
                    saved_workspace_bin: saved,
                    project_bin,
                    links_to_itself: links_to_itself && flag != LINKED,
                    skipped_ones_link,
                    bundles,
                    prunes,
                    npm,
                    command,
                    flag,
                }
            },
        )
}

fn with_bin(mut entry: Value, bin: &Value) -> Value {
    if !bin.is_null() {
        entry["bin"] = bin.clone();
    }
    entry
}

impl Project {
    fn root(&self) -> Value {
        let mut root = json!({ "name": "me", "version": "1.0.0", "workspaces": ["packages/w"] });
        for package in &self.packages {
            let field = match package.kind {
                Kind::Required => "dependencies",
                Kind::Dev => "devDependencies",
                Kind::Optional | Kind::OtherPlatform | Kind::OtherEngine => "optionalDependencies",
                Kind::Extraneous | Kind::InWorkspace => continue,
            };
            root[field][package.name] = json!("1.0.0");
        }
        if self.links_to_itself {
            root["dependencies"]["me"] = json!("file:.");
        }
        with_bin(root, &self.project_bin)
    }

    fn workspace(&self) -> Value {
        let mut workspace = json!({ "name": "w", "version": "1.0.0" });
        for package in &self.packages {
            if package.kind == Kind::InWorkspace {
                workspace["dependencies"][package.name] = json!("1.0.0");
            }
        }
        with_bin(workspace, &self.workspace_bin)
    }

    fn lockfile(&self) -> String {
        let mut workspace = self.workspace();
        let fields = workspace.as_object_mut().unwrap();
        fields.remove("name");
        fields.remove("bin");
        let mut packages = Map::new();
        packages.insert(String::new(), self.root());
        packages.insert(
            "packages/w".to_owned(),
            with_bin(workspace, &self.saved_workspace_bin),
        );
        packages.insert(
            "node_modules/w".to_owned(),
            json!({ "resolved": "packages/w", "link": true }),
        );
        if self.links_to_itself {
            packages.insert(
                "node_modules/me".to_owned(),
                json!({ "resolved": "", "link": true }),
            );
        }
        for (index, Package { name, kind, bin }) in self.packages.iter().enumerate() {
            let digest = crate::store::Integrity::from_sha512_bytes([index as u8; 64]);
            let base = name.rsplit('/').next().unwrap();
            let mut entry = json!({
                "version": "1.0.0",
                "resolved": format!("https://registry.npmjs.org/{name}/-/{base}-1.0.0.tgz"),
                "integrity": digest.to_sri(),
            });
            match kind {
                Kind::Required | Kind::InWorkspace => {}
                Kind::Dev => entry["dev"] = json!(true),
                Kind::Optional => entry["optional"] = json!(true),
                Kind::OtherPlatform => {
                    if self.skipped_ones_link && *name != "t" {
                        let link = format!("node_modules/{name}/node_modules/t");
                        let target = json!({ "resolved": "node_modules/t", "link": true });
                        packages.insert(link, target);
                        entry["dependencies"] = json!({ "t": "1.0.0" });
                    }
                    entry["optional"] = json!(true);
                    entry["os"] = json!(["nowhere"]);
                }
                Kind::OtherEngine => {
                    entry["optional"] = json!(true);
                    entry["engines"] = json!({ "node": "<1" });
                }
                Kind::Extraneous => entry["extraneous"] = json!(true),
            }
            if self.skipped_ones_link && self.flag == LINKED && *name == "t" {
                let others = ["@s/b", "B", "a", "w", "z"].map(|name| (name, "1.0.0"));
                entry["optionalDependencies"] = json!(BTreeMap::from(others));
            }
            let tree = TREES[usize::from(*kind == Kind::InWorkspace && index % 2 == 0)];
            let location = format!("{tree}/{name}");
            if self.bundles && *kind == Kind::Required {
                entry["dependencies"] = json!({ "inner": "1.0.0" });
                entry["bundleDependencies"] = json!(["inner"]);
                let inner = json!({ "version": "1.0.0", "inBundle": true });
                packages.insert(
                    format!("{location}/node_modules/inner"),
                    with_bin(inner, bin),
                );
            }
            packages.insert(location, with_bin(entry, bin));
        }
        let lockfile =
            json!({ "name": "me", "lockfileVersion": 3, "requires": true, "packages": packages });
        format!("{}\n", serde_json::to_string_pretty(&lockfile).unwrap())
    }
}

impl Project {
    fn plan(&self, lockfile: &str, manifests: &ProjectManifests<'_>) -> Option<Box<Plan>> {
        let config = NpmConfig::new(Platform::new("linux", "x64", None::<String>))
            .with_npm_version(self.npm)
            .with_node_version("24.0.0")
            .with_modern_linked_layout(true)
            .with_ci_prunes_extraneous(self.prunes);
        let flags: Vec<&str> = self.flag.split_whitespace().collect();
        let lockfile = Lockfile::parse(lockfile).unwrap();
        let Eligibility::Eligible(mut plan) =
            Eligibility::evaluate(self.command, &flags, &config, &lockfile, manifests)
        else {
            return None;
        };
        plan.unpack_skips.lists_unsupported = !plan.is_linked() && !plan.listed_skips.is_empty();
        Some(plan)
    }
}

fn links_by_phase(plan: &Plan, tree: &str, linked: LinkedBins) -> BTreeMap<String, String> {
    let bin_dir = format!("{tree}/.bin");
    plan_bin_links(plan)
        .unwrap()
        .into_iter()
        .filter(|bin| bin.bin_dir_rel == bin_dir && !bin.leads_to_the_project())
        .filter(|bin| match linked {
            LinkedBins::Nothing => true,
            LinkedBins::Packages => bin.in_links_pass(plan),
            LinkedBins::Everything => false,
        })
        .map(|bin| {
            let name = bin.link_rel_path.rsplit('/').next().unwrap().to_owned();
            (name, bin.symlink_target)
        })
        .collect()
}

#[test]
fn a_rollback_expects_what_staging_made() {
    let mut runner = TestRunner::deterministic();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for _ in 0..PROJECTS {
        let project = any_project().new_tree(&mut runner).unwrap().current();
        let (root, workspace, lockfile) = (
            project.root().to_string(),
            project.workspace().to_string(),
            project.lockfile(),
        );
        let workspace = Manifest::parse(&workspace).unwrap();
        let manifests = ProjectManifests {
            root: Manifest::parse(&root).unwrap(),
            workspaces: BTreeMap::from([("packages/w".to_owned(), workspace)]),
            ..ProjectManifests::default()
        };
        let Some(plan) = project.plan(&lockfile, &manifests) else {
            continue;
        };
        for (case, happens) in [
            ("planned", true),
            ("linked", plan.is_linked()),
            ("lists skipped", plan.unpack_skips.lists_unsupported),
            ("omits", !plan.omitted.is_empty()),
            ("unlisted", !plan.unlisted.is_empty()),
            ("skips a link", !plan.skipped_link_targets.is_empty()),
            (
                "links unlike lockfile",
                !plan.workspace_link_bins.is_empty(),
            ),
            (
                "links commands in a linked folder",
                plan.linked.iter().any(|linked| {
                    linked.folders.keys().any(|folder| {
                        let tree = format!("{folder}/node_modules");
                        !links_by_phase(&plan, &tree, LinkedBins::Nothing).is_empty()
                    })
                }),
            ),
        ] {
            *seen.entry(case).or_default() += usize::from(happens);
        }
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("package.json"), &root).unwrap();
        for node in &plan.nodes {
            fs::create_dir_all(dir.path().join(&node.path)).unwrap();
        }
        let hidden_lockfile = format_hidden_lockfile(&lockfile, &plan, &manifests).unwrap();
        assert_same_entries(dir.path(), &plan, &hidden_lockfile, &project);
    }
    assert!(seen.values().all(|count| *count >= 10), "{seen:?}");
}

fn assert_same_entries(cwd: &Path, plan: &Plan, hidden_lockfile: &str, project: &Project) {
    let tree = json!({ "path": "node_modules", "existed": true });
    let mut tree: PublishedTree = serde_json::from_value(tree).unwrap();
    tree.describe_plan(plan);
    let made = MadeForPackages::read(cwd, hidden_lockfile, &tree).unwrap();
    let context = || format!("{project:?}\n{hidden_lockfile}");
    let folders: Vec<String> = tree
        .linked_folders
        .iter()
        .map(|folder| format!("{folder}/node_modules"))
        .collect();
    for path in TREES.map(str::to_owned).into_iter().chain(folders) {
        let path = path.as_str();
        path.clone_into(&mut tree.path);
        for linked in [
            LinkedBins::Nothing,
            LinkedBins::Packages,
            LinkedBins::Everything,
        ] {
            let rollback = TreeRollback {
                cwd,
                made: &made,
                tree: &tree,
                linked,
                is_linked_install: tree.is_linked_install,
            };
            let expected: BTreeMap<String, String> = rollback
                .bins_linked_later()
                .into_iter()
                .map(|(name, target)| (name.to_owned(), target))
                .collect();
            let staged = links_by_phase(plan, path, linked);
            assert_eq!(expected, staged, "{path}, {linked:?}: {}", context());
        }
        let scopes = BTreeSet::from(["@s".to_owned()]);
        let in_tree = format!("{path}/");
        let staged: BTreeSet<&str> = plan
            .nodes
            .iter()
            .filter(|node| !matches!(node.kind, PlannedNodeKind::Link { .. }))
            .filter_map(|node| node.path.strip_prefix(&in_tree))
            .map(|inside| {
                if inside.starts_with(".store/") {
                    ".store"
                } else {
                    inside
                }
            })
            .filter(|inside| !inside.contains("node_modules/"))
            .collect();
        let mut withdrawn = made.entries_of(path, &scopes);
        withdrawn.retain(|entry| !entry.ends_with('-'));
        assert_eq!(withdrawn, staged, "{path}: {}", context());
    }
}
