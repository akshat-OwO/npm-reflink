use super::*;
use crate::overrides::registry_spec_valid;

pub(super) enum Bundle {
    OnDisk(String),
    Extracted { json: Option<String>, dir: PathBuf },
    Unread,
    Unknown,
}

pub(super) fn unlisted_bundles<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    as_listed: &UnpackSkips,
    lookup: &mut dyn IntegrityLookup,
) -> BTreeMap<&'a str, Bundle> {
    let may_gain_entries = |bundler: &str| {
        !matches!(inputs.writer, LockfileWriter::Nobody)
            && as_listed
                .skipped_after_unpacking
                .get(bundler)
                .is_some_and(|skipped| skipped.unpacks)
    };
    bundlers(inputs)
        .filter(|(loc, entry)| may_gain_entries(loc) || !lists_bundle(inputs, loc, entry))
        .map(|(loc, entry)| (loc, read_bundle(inputs, lookup, loc, entry)))
        .collect()
}

fn lists_bundle<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    bundler: &'a str,
    entry: &'a LockfilePackage<'a>,
) -> bool {
    let packages = inputs.packages;
    let bundled = || packages_inside(packages, bundler).filter(|(_, entry)| entry.in_bundle);
    let resolves = |from: &str, name: &str, spec: &str| {
        resolve_raw_dep_location(packages, from, name)
            .is_some_and(|to| registry_spec_valid(to, &packages[to], spec) != Some(false))
    };
    let can_be_skipped = entry.optional || entry.dev_optional;
    let lists_contents = (!entry.has_bundle_dependencies() || bundled().next().is_some())
        && (!entry.has_shrinkwrap || packages_inside(packages, bundler).next().is_some());
    lists_contents
        && (!can_be_skipped
            || std::iter::once((bundler, entry))
                .chain(bundled())
                .all(|(from, entry)| {
                    edge_specs(entry, false, inputs.effective.legacy_peer_deps)
                        .into_iter()
                        .all(|(name, (spec, is_optional))| {
                            is_optional || resolves(from, name, spec)
                        })
                }))
}

fn read_bundle(
    inputs: &UnpackInputs<'_, '_>,
    lookup: &mut dyn IntegrityLookup,
    loc: &str,
    entry: &LockfilePackage<'_>,
) -> Bundle {
    if let Some(cwd) = inputs.kept_tree {
        let dir = cwd.join(loc);
        if entry.version.is_some() && installed_version(&dir).as_deref() == entry.version.as_deref()
        {
            return match bundled_lockfile(loc, &dir, |found| !inputs.packages.contains_key(found)) {
                Some(json) => Bundle::OnDisk(json),
                None => Bundle::Unknown,
            };
        }
    }
    let Some(integrity) = tarball::tarball_integrity(entry, loc, inputs.effective, lookup) else {
        return Bundle::Unknown;
    };
    match lookup.store_entry(&integrity) {
        None => Bundle::Unread,
        Some(dir) => Bundle::Extracted {
            json: bundled_lockfile(loc, &dir, |_| true),
            dir,
        },
    }
}

fn installed_version(dir: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Installed {
        version: Option<String>,
    }
    let manifest = fs::read(dir.join("package.json")).ok()?;
    serde_json::from_slice::<Installed>(&manifest).ok()?.version
}

pub(super) fn shrinkwrapped_packages(package: &str, dir: &Path) -> Vec<String> {
    #[derive(Deserialize)]
    struct Shrinkwrap {
        packages: Option<BTreeMap<String, Entry>>,
        #[serde(default)]
        dependencies: BTreeMap<String, Dependency>,
    }
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        link: bool,
    }
    #[derive(Deserialize)]
    struct Dependency {
        #[serde(default)]
        dependencies: BTreeMap<String, Dependency>,
    }
    fn collect(parent: &str, tree: &BTreeMap<String, Dependency>, found: &mut Vec<String>) {
        for (name, dependency) in tree {
            let loc = format!("{parent}/node_modules/{name}");
            collect(&loc, &dependency.dependencies, found);
            found.push(loc);
        }
    }
    let shrinkwrap = fs::read(dir.join("npm-shrinkwrap.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Shrinkwrap>(&raw).ok());
    let mut found = Vec::new();
    match shrinkwrap {
        Some(Shrinkwrap {
            packages: Some(packages),
            ..
        }) => found.extend(
            packages
                .into_iter()
                .filter(|(loc, entry)| loc.starts_with("node_modules/") && !entry.link)
                .map(|(loc, _)| format!("{package}/{loc}")),
        ),
        Some(Shrinkwrap { dependencies, .. }) => collect(package, &dependencies, &mut found),
        None => {}
    }
    found
}
