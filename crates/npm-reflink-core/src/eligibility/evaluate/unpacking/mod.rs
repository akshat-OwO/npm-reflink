use super::*;
use crate::extraneous::is_at_or_below;

mod bundles;
pub(super) use bundles::is_installed_as_listed;
use bundles::*;
mod marks;
pub(super) use marks::project_bundles;
pub(crate) use marks::{mark_bundles_as_planned, marks_changed_by_left_out};
mod tree;
use tree::*;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UnpackSkips {
    pub(crate) lists_unsupported: bool,
    pub(crate) unsupported: BTreeSet<String>,
    pub(crate) bundled: BTreeSet<String>,
    pub(crate) never_marked: BTreeSet<String>,
    pub(crate) marked_at_times: BTreeSet<String>,
    pub(crate) leaves_a_bundle: bool,
    pub(crate) unread_bundlers: BTreeSet<String>,
    pub(crate) unread_copies: BTreeSet<String>,
    pub(crate) unread_shrinkwrap: Option<String>,
    pub(crate) installed_shrinkwrap: Option<String>,
    pub(crate) reads_shrinkwraps_first: bool,
    pub(crate) read_for_lockfile: Vec<PlannedNode>,
    pub(crate) missing_from_bundles: BTreeSet<String>,
    pub(crate) bundle_sources: BTreeMap<String, PathBuf>,
    pub(crate) registry_copies: BTreeMap<String, crate::store::Integrity>,
    pub(crate) missing_bundlers: BTreeSet<String>,
    pub(crate) replaced_by_bundles: BTreeSet<String>,
    pub(crate) skipped_after_unpacking: BTreeMap<String, SkippedBundler>,
    pub(crate) project_bundles: BTreeMap<String, BTreeSet<String>>,
    pub(super) shadowed: BTreeSet<String>,
    pub(super) unsaved: Option<UnsavedChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UnsavedChange {
    pub(super) path: String,
    pub(super) detail: String,
}

#[derive(Clone, Copy)]
pub(super) enum LockfileWriter<'a> {
    Nobody,
    FastPath { recorded: &'a Packages<'a> },
    Npm,
}

impl<'a> LockfileWriter<'a> {
    pub(super) fn new(
        cmd: InstallCommand,
        effective: &EffectiveConfig,
        resolved_by_npm: bool,
        recorded: &'a Packages<'a>,
    ) -> Self {
        let saves = cmd == InstallCommand::Install && effective.save != Some(false);
        match (saves, resolved_by_npm) {
            (false, _) => Self::Nobody,
            (true, false) => Self::FastPath { recorded },
            (true, true) => Self::Npm,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedBundler {
    pub unpacks: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_entry: Option<PathBuf>,
}

impl UnpackSkips {
    pub(super) fn read_bundlers_of(&mut self, unread_copies: BTreeSet<String>) {
        let bundlers = unread_copies
            .iter()
            .map(|loc| parent_resolve_dir(loc).to_owned());
        self.unread_bundlers.extend(bundlers);
        self.unread_copies = unread_copies;
    }

    pub(super) fn reads_back(&self, loc: &str) -> bool {
        self.skipped_after_unpacking
            .iter()
            .any(|(bundler, skipped)| {
                skipped.unpacks && loc != bundler && is_at_or_below(loc, bundler)
            })
    }
}

pub(super) fn set_aside_skipped(
    nodes: Vec<PlannedNode>,
    unread_bundlers: &BTreeSet<String>,
    inert: &BTreeSet<&str>,
) -> (Vec<PlannedNode>, Vec<PlannedNode>) {
    if unread_bundlers.is_empty() {
        return (Vec::new(), nodes);
    }
    nodes
        .into_iter()
        .partition(|node| inert.contains(node.path.as_str()))
}

pub(super) struct UnpackInputs<'s, 'a> {
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) optional_sets: &'s OptionalSets<'a>,
    pub(super) omission: &'s Omission<'a>,
    pub(super) effective: &'s EffectiveConfig,
    pub(super) kept_tree: Option<&'s Path>,
    pub(super) writer: LockfileWriter<'a>,
}

pub(super) fn in_dependency_bundle(packages: &Packages<'_>, loc: &str) -> bool {
    let mut parent = loc;
    while packages.get(parent).is_some_and(|entry| entry.in_bundle) {
        parent = parent_resolve_dir(parent);
    }
    parent != loc && !parent.is_empty()
}

pub(crate) fn counted_as_bundled<'a>(
    packages: &'a Packages<'a>,
    legacy_peer_deps: bool,
    mut locs: BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let workspace_paths = BTreeSet::new();
    let graph = build_lockfile_graph(packages, &workspace_paths, legacy_peer_deps);
    locs.retain(|loc| {
        npm_bundler(
            packages,
            &graph.edges_in,
            &workspace_paths,
            loc,
            &mut BTreeSet::new(),
        )
        .is_some()
    });
    locs
}

pub(super) fn npm_bundler<'a>(
    packages: &'a Packages<'a>,
    edges_in: &EdgeMap<'a>,
    workspace_paths: &BTreeSet<String>,
    loc: &'a str,
    visited: &mut BTreeSet<&'a str>,
) -> Option<&'a str> {
    if !visited.insert(loc) || workspace_paths.contains(loc) || !is_inside_node_modules(loc) {
        return None;
    }
    let parent = parent_resolve_dir(loc);
    if let Some(bundler) = npm_bundler(packages, edges_in, workspace_paths, parent, visited) {
        return Some(bundler);
    }
    let lists_it = packages.get(parent).is_some_and(|entry| {
        entry
            .normalized_bundle_dependencies()
            .contains(location_folder_name(loc))
    });
    let needed_by_its_bundle = lists_it
        || edges_in.get(loc).into_iter().flatten().any(|&(from, _)| {
            npm_bundler(packages, edges_in, workspace_paths, from, visited) == Some(parent)
        });
    needed_by_its_bundle.then_some(parent)
}

pub(super) fn skipped_while_unpacking<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    unsupported: &[&'a str],
    lookup: &mut dyn IntegrityLookup,
) -> (BTreeSet<&'a str>, UnpackSkips) {
    let as_listed = skipped_with_listed_bundles(inputs, unsupported);
    let bundles = unlisted_bundles(inputs, unsupported, &as_listed.1, lookup);
    if bundles.is_empty() {
        return as_listed;
    }
    let contents: BTreeMap<&str, Lockfile<'_>> = bundles
        .iter()
        .filter_map(|(loc, bundle)| match bundle {
            Bundle::OnDisk(json)
            | Bundle::Extracted {
                json: Some(json), ..
            } => Some((*loc, Lockfile::parse(json).ok()?)),
            Bundle::Extracted { json: None, .. } | Bundle::Unread | Bundle::Unknown => None,
        })
        .collect();
    let packages_in = |bundler: &str| {
        contents
            .get(bundler)
            .and_then(|found| found.packages.as_ref())
    };

    let mut tree = UnpackedTree::new(inputs);
    for (loc, bundle) in &bundles {
        if matches!(bundle, Bundle::OnDisk(_))
            && let Some(found) = packages_in(loc)
        {
            tree.keep_bundle(loc, found);
        }
    }

    let mut skipped: BTreeSet<&str> = BTreeSet::new();
    let mut unread: BTreeSet<&str> = BTreeSet::new();
    let mut reached: BTreeMap<&str, bool> = BTreeMap::new();
    for bundlers in bundlers_by_depth(inputs).values() {
        let unpacked: Vec<&str> = bundlers
            .iter()
            .copied()
            .filter(|loc| !skipped.contains(loc))
            .collect();
        let (failing, unpacked): (Vec<&str>, Vec<&str>) = unpacked
            .into_iter()
            .partition(|loc| unsupported.contains(loc) && !tree.required.contains(loc));
        reached.extend(failing.iter().map(|&loc| (loc, false)));
        reached.extend(unpacked.iter().map(|&loc| (loc, true)));
        for loc in failing {
            skipped.extend(tree.optional_set(loc));
        }
        for loc in unpacked {
            match (bundles.get(loc), packages_in(loc)) {
                (Some(Bundle::Extracted { .. }), Some(found)) => tree.load_bundle(loc, found),
                (Some(Bundle::Unread), _) => {
                    unread.insert(loc);
                    tree.expect_bundle(loc);
                }
                (Some(Bundle::Unknown | Bundle::Extracted { .. }), _) => tree.expect_bundle(loc),
                (Some(Bundle::OnDisk(_)) | None, _) => {}
            }
        }
    }
    let unpacked_bundlers: Vec<&str> = bundlers_by_depth(inputs)
        .into_values()
        .flatten()
        .filter(|loc| !matches!(bundles.get(loc), Some(Bundle::OnDisk(_))))
        .collect();
    let shadowed = tree.prune_shadowed(&unpacked_bundlers);
    skipped.retain(|loc| !shadowed.contains(loc));
    unread.retain(|loc| !shadowed.contains(loc));
    let mut never_checked: BTreeSet<&str> = BTreeSet::new();
    for loc in unsupported {
        if shadowed.contains(loc) || skipped.contains(loc) || tree.required.contains(loc) {
            continue;
        }
        if tree.counts_as_bundled(loc) {
            never_checked.insert(loc);
            never_checked.extend(emptied_with(inputs, loc));
        } else {
            skipped.extend(tree.optional_set(loc));
        }
    }
    never_checked.retain(|loc| !skipped.contains(loc) && !is_below_any(loc, &skipped));

    let (unread_below_skipped, unread): (BTreeSet<&str>, BTreeSet<&str>) = unread
        .into_iter()
        .partition(|loc| is_below_any(loc, &skipped));
    let unlisted_below_skipped: Vec<&str> = tree
        .loaded
        .keys()
        .copied()
        .filter(|loc| !inputs.packages.contains_key(*loc) && is_below_any(loc, &skipped))
        .collect();
    skipped.extend(unlisted_below_skipped);
    let skipped_after_unpacking: BTreeMap<String, SkippedBundler> = reached
        .into_iter()
        .filter(|(loc, _)| !unread.contains(loc))
        .filter(|(loc, _)| skipped.contains(loc) || is_below_any(loc, &skipped))
        .map(|(loc, unpacks)| {
            let store_entry = match bundles.get(loc) {
                Some(Bundle::Extracted { dir, .. }) if unpacks => Some(dir.clone()),
                _ => None,
            };
            let bundler = SkippedBundler {
                unpacks,
                store_entry,
            };
            (loc.to_owned(), bundler)
        })
        .collect();
    let unsaved = match inputs.writer {
        LockfileWriter::FastPath { recorded } => skipped_after_unpacking
            .iter()
            .find_map(|(loc, skipped)| {
                let dir = skipped.store_entry.as_deref()?;
                let is_unlisted = |loc: &str| !loc.is_empty() && !recorded.contains_key(loc);
                let bundled = packages_in(loc)
                    .into_iter()
                    .flat_map(|found| found.keys().map(AsRef::as_ref))
                    .find(|loc| is_unlisted(loc))
                    .map(|loc| format!("bundled `{loc}`"));
                let has_shrinkwrap = recorded
                    .get(loc.as_str())?
                    .loads_shrinkwrap(inputs.effective.npm_major);
                let contents = bundled.or_else(|| {
                    has_shrinkwrap
                        .then(|| shrinkwrapped_packages(loc, dir))?
                        .into_iter()
                        .find(|loc| is_unlisted(loc))
                        .map(|loc| format!("`{loc}` from its shrinkwrap"))
                })?;
                Some(UnsavedChange {
                    path: loc.clone(),
                    detail: format!(
                        "npm unpacks this package before it skips it, and adds its {contents}"
                    ),
                })
            })
            .or_else(|| {
                shadowed.first().map(|loc| UnsavedChange {
                    path: (*loc).to_owned(),
                    detail:
                        "only bundled packages with a copy of their own depend on this package, \
                         so npm removes it"
                            .to_owned(),
                })
            }),
        LockfileWriter::Nobody | LockfileWriter::Npm => None,
    };
    let mut in_lockfile = BTreeSet::new();
    let mut bundled: BTreeSet<String> = shadowed
        .iter()
        .filter(|loc| in_dependency_bundle(inputs.packages, loc))
        .map(|loc| (*loc).to_owned())
        .collect();
    for loc in skipped {
        if unread.contains(loc) {
            continue;
        }
        if let Some((loc, _)) = inputs.packages.get_key_value(loc) {
            in_lockfile.insert(loc.as_ref());
        } else {
            bundled.insert(loc.to_owned());
        }
    }
    let only_for_lockfile = match inputs.writer {
        LockfileWriter::Nobody => BTreeSet::new(),
        LockfileWriter::FastPath { .. } | LockfileWriter::Npm => unread_below_skipped,
    };
    let unread_shrinkwrap = unread
        .iter()
        .find(|loc| inputs.packages[**loc].loads_shrinkwrap(inputs.effective.npm_major))
        .map(|loc| (*loc).to_owned());
    let skips = UnpackSkips {
        bundled,
        unread_shrinkwrap,
        unread_bundlers: unread
            .into_iter()
            .chain(only_for_lockfile)
            .map(str::to_owned)
            .collect(),
        missing_from_bundles: never_checked.into_iter().map(str::to_owned).collect(),
        skipped_after_unpacking,
        shadowed: shadowed.into_iter().map(str::to_owned).collect(),
        unsaved,
        ..UnpackSkips::default()
    };
    (in_lockfile, skips)
}

fn skipped_with_listed_bundles<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    unsupported: &[&'a str],
) -> (BTreeSet<&'a str>, UnpackSkips) {
    let skipped_with = |loc: &&'a str| inputs.optional_sets.of(loc, &BTreeSet::new());
    let mut skipped: BTreeSet<&str> = BTreeSet::new();
    let mut reached: Vec<(&str, bool)> = Vec::new();
    for bundlers in bundlers_by_depth(inputs).values() {
        let first = reached.len();
        reached.extend(
            bundlers
                .iter()
                .filter(|loc| !skipped.contains(*loc))
                .map(|loc| (*loc, !unsupported.contains(loc))),
        );
        for (loc, unpacks) in &reached[first..] {
            if !unpacks {
                skipped.extend(skipped_with(loc));
            }
        }
    }
    skipped.extend(unsupported.iter().flat_map(skipped_with));
    let skipped_after_unpacking: BTreeMap<String, SkippedBundler> = reached
        .into_iter()
        .filter(|(loc, _)| skipped.contains(loc) || is_below_any(loc, &skipped))
        .map(|(loc, unpacks)| {
            let bundler = SkippedBundler {
                unpacks,
                store_entry: None,
            };
            (loc.to_owned(), bundler)
        })
        .collect();
    let skips = UnpackSkips {
        skipped_after_unpacking,
        ..UnpackSkips::default()
    };
    (skipped, skips)
}

fn emptied_with<'a>(
    inputs: &UnpackInputs<'_, 'a>,
    never_checked: &'a str,
) -> impl Iterator<Item = &'a str> {
    let packages = inputs.packages;
    let comes_with_nested_bundler = move |loc: &str, entry: &LockfilePackage<'_>| {
        let mut bundler = loc;
        while bundler != never_checked && packages.get(bundler).is_some_and(|entry| entry.in_bundle)
        {
            bundler = parent_resolve_dir(bundler);
        }
        entry.has_bundle_dependencies() || (bundler != loc && bundler != never_checked)
    };
    packages_inside(packages, never_checked)
        .filter(move |(loc, entry)| {
            !inputs.omission.contains(loc) && !comes_with_nested_bundler(loc, entry)
        })
        .map(|(loc, _)| loc)
}

fn is_below_any(loc: &str, skipped: &BTreeSet<&str>) -> bool {
    let mut parent = parent_resolve_dir(loc);
    while !parent.is_empty() {
        if skipped.contains(parent) {
            return true;
        }
        parent = parent_resolve_dir(parent);
    }
    false
}

fn bundlers<'s, 'a>(
    inputs: &'s UnpackInputs<'_, 'a>,
) -> impl Iterator<Item = (&'a str, &'a LockfilePackage<'a>)> + 's {
    let packages = inputs.packages;
    packages.iter().filter_map(move |(loc, entry)| {
        let loc = loc.as_ref();
        let is_bundler = !loc.is_empty()
            && !entry.link
            && (entry.has_bundle_dependencies()
                || entry.loads_shrinkwrap(inputs.effective.npm_major))
            && !inputs.workspace_paths.contains(loc)
            && !inputs.omission.contains(loc)
            && !in_dependency_bundle(packages, loc);
        is_bundler.then_some((loc, entry))
    })
}

fn bundlers_by_depth<'a>(inputs: &UnpackInputs<'_, 'a>) -> BTreeMap<usize, Vec<&'a str>> {
    let mut by_depth: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (loc, _) in bundlers(inputs) {
        by_depth
            .entry(node_modules_depth(loc))
            .or_default()
            .push(loc);
    }
    by_depth
}
