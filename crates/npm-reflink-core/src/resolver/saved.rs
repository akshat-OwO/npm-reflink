use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};

use super::{
    LeftToArborist, Project, RegistryRules, Resolved,
    dependencies::{DeclaredNames, PeerRules},
    flags::dependency_flags,
    package::{Package, is_plain_name},
    tree::{NodeId, ROOT, Tree},
};
use crate::{
    eligibility::ExtraneousFlags,
    hidden_lockfile::{SW_KEY_ORDER, stringify_nice},
    ideal_tree::OpenEdges,
};

const LOCKFILE_VERSION: u32 = 3;

const HEADER_KEYS: [&str; 5] = ["name", "version", "lockfileVersion", "requires", "packages"];

const LINK_MARK: &str = "\"link\"";

pub(super) fn load(
    tree: &mut Tree,
    project: &Project<'_>,
    rules: &dyn RegistryRules,
) -> Result<Map<String, Value>, LeftToArborist> {
    let Some(text) = project.lockfile else {
        return Ok(manifest_header(project));
    };
    if text.contains(LINK_MARK) {
        return Err(LeftToArborist::Project("the lockfile has links"));
    }
    let unusual = || LeftToArborist::Project("the lockfile has an unusual header");
    let Ok(lockfile) = serde_json::from_str::<BTreeMap<String, &RawValue>>(text) else {
        return Err(unusual());
    };
    let says = |key: &str, value: &str| lockfile.get(key).is_some_and(|raw| raw.get() == value);
    let has_usual_header = lockfile
        .keys()
        .all(|key| HEADER_KEYS.contains(&key.as_str()))
        && says("lockfileVersion", "3")
        && says("requires", "true")
        && (project.root_entry.contains_key("version") || !lockfile.contains_key("version"));
    let Some(packages) = lockfile
        .get("packages")
        .filter(|_| has_usual_header)
        .and_then(|raw| serde_json::from_str::<InFileOrder<'_>>(raw.get()).ok())
    else {
        return Err(unusual());
    };
    for (location, entry) in &packages.0 {
        if !location.is_empty() {
            load_entry(tree, location, entry.get(), project.peers, rules)?;
        }
    }
    if !project.ci {
        return Ok(manifest_header(project));
    }
    let mut header = Map::new();
    for key in ["name", "version"] {
        if let Some(raw) = lockfile.get(key) {
            header.insert(
                key.to_owned(),
                serde_json::from_str(raw.get()).map_err(|_| unusual())?,
            );
        }
    }
    Ok(header)
}

fn manifest_header(project: &Project<'_>) -> Map<String, Value> {
    let mut header = Map::new();
    let name = project
        .root_entry
        .get("name")
        .cloned()
        .unwrap_or_else(|| project.name.into());
    header.insert("name".to_owned(), name);
    if let Some(version) = project.root_entry.get("version") {
        header.insert("version".to_owned(), version.clone());
    }
    header
}

fn load_entry(
    tree: &mut Tree,
    location: &str,
    text: &str,
    peers: PeerRules,
    rules: &dyn RegistryRules,
) -> Result<(), LeftToArborist> {
    let left = |what| LeftToArborist::Package {
        name: location.to_owned(),
        what,
    };
    let (parent, name) = parent_and_name(tree, location).ok_or_else(|| left("no parent entry"))?;
    if tree.child(parent, name).is_some() {
        return Err(left("two entries"));
    }
    let (Ok(entry), Ok(names)) = (
        serde_json::from_str::<Map<String, Value>>(text),
        serde_json::from_str::<DeclaredNames>(text),
    ) else {
        return Err(left("an entry that isn't an object"));
    };
    let package = Package::from_lockfile(name, &entry, &names, peers).map_err(|why| left(why.0))?;
    let has_known_origin = package.is_in_bundle
        || package
            .resolved()
            .is_some_and(|url| rules.owns_tarball(&package.name, url));
    if !has_known_origin {
        return Err(left("a tarball outside its registry"));
    }
    tree.attach(parent, &Rc::from(name), Rc::new(package));
    Ok(())
}

fn parent_and_name<'l>(tree: &Tree, location: &'l str) -> Option<(NodeId, &'l str)> {
    let mut names = location
        .strip_prefix("node_modules/")?
        .split("/node_modules/")
        .peekable();
    let mut parent = ROOT;
    while let Some(name) = names.next() {
        if names.peek().is_none() {
            return is_plain_name(name).then_some((parent, name));
        }
        parent = tree.child(parent, name)?;
    }
    None
}

pub(super) fn write(
    tree: &Tree,
    project: Project<'_>,
    mut lockfile: Map<String, Value>,
    overridden_peers: Vec<Value>,
) -> Result<Resolved, LeftToArborist> {
    let flags_of = dependency_flags(tree);
    let prunes_extraneous = project.lockfile.is_some();
    let mut packages = Map::new();
    let mut extraneous = ExtraneousFlags::default();
    let mut configs = BTreeMap::new();
    let mut gypfile_false = BTreeSet::new();
    let mut open_edges = OpenEdges::default();
    packages.insert(String::new(), Value::Object(project.root_entry));
    for id in tree.installed() {
        let node = tree.node(id);
        let flags = flags_of(id);
        let Some(package) = &node.package else {
            continue;
        };
        if flags.extraneous && prunes_extraneous {
            let mut bundlers = tree.ancestry(id).skip(1).filter(|&above| above != ROOT);
            if package.is_in_bundle && !bundlers.any(|above| flags_of(above).extraneous) {
                return Err(LeftToArborist::ExtraneousInBundle {
                    name: node.location.clone(),
                });
            }
            continue;
        }
        if flags.extraneous {
            extraneous.record(node.location.clone(), flags.recorded());
        }
        for edge in tree.edges_out(id) {
            let is_pruned = prunes_extraneous && edge.to.is_some_and(|to| flags_of(to).extraneous);
            let is_known_only_here = if edge.is_met() {
                edge.dependency.is_by_tag_or_alias()
            } else {
                edge.is_overridden
            };
            if is_pruned || is_known_only_here {
                open_edges.record(&node.location, &edge.dependency.name);
            }
        }
        if let Some(config) = &package.config {
            configs.insert(node.location.clone(), config.clone());
        }
        if package.gypfile_false {
            gypfile_false.insert(node.location.clone());
        }
        let mut entry = package.entry.clone();
        if package.name != node.name {
            entry.insert("name".to_owned(), Value::from(&*package.name));
        }
        flags.write_to(&mut entry);
        packages.insert(node.location.clone(), Value::Object(entry));
    }

    lockfile.insert("lockfileVersion".to_owned(), LOCKFILE_VERSION.into());
    lockfile.insert("requires".to_owned(), Value::Bool(true));
    lockfile.insert("packages".to_owned(), Value::Object(packages));
    let lockfile = stringify_nice(&Value::Object(lockfile), SW_KEY_ORDER, project.format)
        .map_err(|err| LeftToArborist::Unwritable(err.to_string()))?;
    let installed = tree.in_listing_order(tree.installed());
    let locations = installed
        .into_iter()
        .map(|id| tree.node(id).location.clone());
    Ok(Resolved {
        lockfile,
        extraneous,
        configs,
        gypfile_false,
        open_edges,
        overridden_peers,
        locations_in_npms_order: locations.collect(),
    })
}

struct InFileOrder<'t>(Vec<(String, &'t RawValue)>);

impl<'de> Deserialize<'de> for InFileOrder<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntriesVisitor;

        impl<'de> Visitor<'de> for EntriesVisitor {
            type Value = InFileOrder<'de>;

            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("lockfile entries")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(InFileOrder(entries))
            }
        }

        deserializer.deserialize_map(EntriesVisitor)
    }
}
