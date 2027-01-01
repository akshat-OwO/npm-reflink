use super::*;

pub(super) fn folders_npm_loads<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &'a BTreeSet<String>,
) -> Option<BTreeSet<&'a str>> {
    let mut folders: BTreeSet<&str> = workspace_paths.iter().map(String::as_str).collect();
    for entry in packages.values().filter(|entry| entry.link) {
        let target = resolve_link_target(packages, entry)?;
        if target.is_empty() || is_inside_node_modules(target) {
            return None;
        }
        if !is_outside_the_project(target) {
            folders.insert(target);
        }
    }
    let is_nested = folders.iter().any(|folder| {
        folder
            .match_indices('/')
            .any(|(at, _)| folders.contains(&folder[..at]))
    });
    (!is_nested).then_some(folders)
}

pub(super) fn is_outside_the_project(loc: &str) -> bool {
    loc.starts_with("../")
}

pub(super) fn is_in_folder(loc: &str, folders: &BTreeSet<&str>) -> bool {
    folders.contains(loc)
        || loc
            .match_indices('/')
            .any(|(at, _)| loc[at..].starts_with("/node_modules/") && folders.contains(&loc[..at]))
}
