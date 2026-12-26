use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::{
    LeftToArborist, Project, RegistryRules,
    flags::dependency_flags,
    package::{Package, is_plain_name},
    tree::{NodeId, ROOT, Tree},
};
use crate::hidden_lockfile::{SW_KEY_ORDER, stringify_nice};

const LOCKFILE_VERSION: u32 = 3;

const HEADER_KEYS: [&str; 5] = ["name", "version", "lockfileVersion", "requires", "packages"];

const UNMODELED_MARKS: [&str; 4] = [
    "\"peerDependencies\"",
    "\"bundleDependencies\"",
    "\"inBundle\"",
    "\"link\"",
];

pub(super) fn load(
    tree: &mut Tree,
    text: &str,
    project: &Project<'_>,
    rules: &dyn RegistryRules,
) -> Result<(), LeftToArborist> {
    if UNMODELED_MARKS.iter().any(|mark| text.contains(mark)) {
        return Err(LeftToArborist::Project(
            "the lockfile has peer or bundled dependencies, or links",
        ));
    }
    let unusual = LeftToArborist::Project("the lockfile has an unusual header");
    let Ok(Value::Object(lockfile)) = serde_json::from_str::<Value>(text) else {
        return Err(unusual);
    };
    let has_usual_header = lockfile
        .keys()
        .all(|key| HEADER_KEYS.contains(&key.as_str()))
        && lockfile.get("lockfileVersion") == Some(&json!(LOCKFILE_VERSION))
        && lockfile.get("requires") == Some(&Value::Bool(true))
        && (project.root_entry.contains_key("version") || !lockfile.contains_key("version"));
    let Some(packages) = lockfile
        .get("packages")
        .and_then(Value::as_object)
        .filter(|_| has_usual_header)
    else {
        return Err(unusual);
    };
    for (location, entry) in packages {
        if !location.is_empty() {
            load_entry(tree, location, entry, rules)?;
        }
    }
    Ok(())
}

fn load_entry(
    tree: &mut Tree,
    location: &str,
    entry: &Value,
    rules: &dyn RegistryRules,
) -> Result<(), LeftToArborist> {
    let left = |what| LeftToArborist::Package {
        name: location.to_owned(),
        what,
    };
    let (parent, name) = parent_and_name(tree, location).ok_or_else(|| left("no parent entry"))?;
    let entry = entry
        .as_object()
        .ok_or_else(|| left("an entry that isn't an object"))?;
    let package = Package::from_lockfile(name, entry).map_err(|why| left(why.0))?;
    if !package
        .resolved()
        .is_some_and(|url| rules.owns_tarball(name, url))
    {
        return Err(left("a tarball outside its registry"));
    }
    tree.attach(parent, name, Rc::new(package));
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
        parent = *tree.node(parent).children.get(name)?;
    }
    None
}

pub(super) fn write(tree: &Tree, project: Project<'_>) -> Result<String, LeftToArborist> {
    let flags = dependency_flags(tree);
    let mut packages = Map::new();
    let root_name = project.root_entry.get("name").cloned();
    let root_version = project.root_entry.get("version").cloned();
    packages.insert(String::new(), Value::Object(project.root_entry));
    for id in tree.attached().filter(|&id| id != ROOT) {
        let node = tree.node(id);
        let flags = flags(id);
        if flags.extraneous {
            if project.lockfile.is_none() {
                return Err(LeftToArborist::Extraneous);
            }
            continue;
        }
        let Some(package) = &node.package else {
            continue;
        };
        let mut entry = package.entry.clone();
        flags.write_to(&mut entry);
        packages.insert(node.location.clone(), Value::Object(entry));
    }

    let mut lockfile = Map::new();
    lockfile.insert(
        "name".to_owned(),
        root_name.unwrap_or_else(|| project.name.into()),
    );
    if let Some(version) = root_version {
        lockfile.insert("version".to_owned(), version);
    }
    lockfile.insert("lockfileVersion".to_owned(), LOCKFILE_VERSION.into());
    lockfile.insert("requires".to_owned(), Value::Bool(true));
    lockfile.insert("packages".to_owned(), Value::Object(packages));
    stringify_nice(&Value::Object(lockfile), SW_KEY_ORDER, project.format)
        .map_err(|err| LeftToArborist::Unwritable(err.to_string()))
}
