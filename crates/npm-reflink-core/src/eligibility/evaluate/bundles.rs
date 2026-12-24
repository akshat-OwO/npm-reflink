use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnclosingBundler<'a> {
    Dependency {
        bundler: &'a str,
        direct_child: &'a str,
    },
    Root,
    RootBundledBundler(&'a str),
    Workspace(&'a str),
    Link(&'a str),
    Missing(&'a str),
}

fn resolve_enclosing_bundler<'a>(
    loc: &'a str,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    workspace_paths: &BTreeSet<String>,
) -> EnclosingBundler<'a> {
    let mut child = loc;
    let mut cur = parent_resolve_dir(loc);
    let mut nested_bundler: Option<&'a str> = None;
    while !cur.is_empty() {
        if workspace_paths.contains(cur) {
            return EnclosingBundler::Workspace(cur);
        }
        let Some((key, entry)) = packages.get_key_value(cur) else {
            return EnclosingBundler::Missing(cur);
        };
        if entry.link {
            return EnclosingBundler::Link(key.as_ref());
        }
        if entry.in_bundle {
            if entry.has_bundle_dependencies() {
                nested_bundler = Some(key.as_ref());
            }
            child = key.as_ref();
            cur = parent_resolve_dir(cur);
            continue;
        }
        return EnclosingBundler::Dependency {
            bundler: key.as_ref(),
            direct_child: child,
        };
    }
    if let Some(bundler) = nested_bundler {
        return EnclosingBundler::RootBundledBundler(bundler);
    }
    EnclosingBundler::Root
}

pub(in crate::eligibility) struct BundleIndex<'a> {
    pub(super) dep_bundler_of: BTreeMap<&'a str, &'a str>,
    pub(super) bundled_children_of: BTreeMap<&'a str, Vec<&'a str>>,
    pub(in crate::eligibility) unsupported_bundled: BTreeMap<&'a str, String>,
}

impl BundleIndex<'_> {
    pub(super) fn has_bundlers(&self, packages: &Packages<'_>) -> bool {
        !self.dep_bundler_of.is_empty()
            || packages
                .values()
                .any(LockfilePackage::has_bundle_dependencies)
    }
}

pub(super) fn index_bundles<'a>(
    sink: &mut impl ReasonSink,
    inputs: &SkipInputs<'_, 'a>,
    root_lock: &LockfilePackage<'_>,
    manifests: &ProjectManifests<'_>,
    inert: &BTreeSet<&str>,
) -> Result<BundleIndex<'a>, IneligibleReason> {
    let SkipInputs {
        packages,
        workspace_paths,
        omission,
        effective,
        ..
    } = *inputs;
    for ws_rel in workspace_paths {
        let ws_has_bundle = packages
            .get(ws_rel.as_str())
            .is_some_and(LockfilePackage::has_bundle_dependencies)
            || manifests
                .workspaces
                .get(ws_rel)
                .is_some_and(Manifest::has_bundle_dependencies);
        if ws_has_bundle {
            sink.report(IneligibleReason::BundledDependency {
                path: ws_rel.clone(),
                detail: "workspace `bundleDependencies` is not eligible".to_owned(),
            })?;
        }
    }

    let mut dep_bundler_of: BTreeMap<&str, &str> = BTreeMap::new();
    let mut bundled_children_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut unsupported_bundled: BTreeMap<&str, String> = BTreeMap::new();
    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if loc_str.is_empty() || workspace_paths.contains(loc_str) || !entry.in_bundle {
            continue;
        }
        if inert.contains(loc_str) || omission.contains(loc_str) {
            continue;
        }
        if entry.link {
            unsupported_bundled.insert(loc_str, "bundled symlink is not eligible".to_owned());
            continue;
        }
        match resolve_enclosing_bundler(loc_str, packages, workspace_paths) {
            EnclosingBundler::Dependency {
                bundler,
                direct_child,
            } => {
                let Some(bundler_entry) = packages.get(bundler) else {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is missing from lockfile"),
                    );
                    continue;
                };
                if !is_inside_node_modules(bundler) {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is outside `node_modules`"),
                    );
                    continue;
                }
                if bundler_entry.extraneous || inert.contains(bundler) || omission.contains(bundler)
                {
                    unsupported_bundled.insert(
                        loc_str,
                        format!("enclosing bundler `{bundler}` is omitted or inert"),
                    );
                    continue;
                }
                let direct_name = name_from_folder(direct_child).unwrap_or_default();
                let bundler_tracks_bundle = bundler_entry.has_bundle_dependencies()
                    || edge_specs(bundler_entry, false, effective.legacy_peer_deps)
                        .contains_key(direct_name.as_str());
                if !bundler_tracks_bundle {
                    unsupported_bundled.insert(
                        loc_str,
                        format!(
                            "enclosing bundler `{bundler}` neither declares `bundleDependencies` \
                             nor depends on `{direct_name}`"
                        ),
                    );
                    continue;
                }
                dep_bundler_of.insert(loc_str, bundler);
                bundled_children_of
                    .entry(bundler)
                    .or_default()
                    .push(loc_str);
            }
            EnclosingBundler::Root => {
                if !root_lock.has_bundle_dependencies() {
                    unsupported_bundled.insert(
                        loc_str,
                        "entry is marked `inBundle` without an enclosing bundler".to_owned(),
                    );
                }
            }
            EnclosingBundler::RootBundledBundler(bundler) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!(
                        "nested bundler `{bundler}` inside root `bundleDependencies` is not eligible"
                    ),
                );
            }
            EnclosingBundler::Workspace(ws) => {
                unsupported_bundled
                    .insert(loc_str, format!("workspace bundler `{ws}` is not eligible"));
            }
            EnclosingBundler::Link(link) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!("enclosing bundler `{link}` is a link, not a tarball"),
                );
            }
            EnclosingBundler::Missing(parent) => {
                unsupported_bundled.insert(
                    loc_str,
                    format!("enclosing ancestor `{parent}` is missing from lockfile"),
                );
            }
        }
    }

    Ok(BundleIndex {
        dep_bundler_of,
        bundled_children_of,
        unsupported_bundled,
    })
}

impl<S> PlanBuilder<'_, '_, S> {
    pub(in crate::eligibility) fn collect_optional_set(
        &self,
        ctx: &PlanContext<'_>,
        loc_str: &str,
    ) -> Vec<String> {
        let PlanContext {
            optional_sets,
            inert,
            omission,
            packages,
            ..
        } = *ctx;
        let bundled_children_of = &ctx.bundles.bundled_children_of;
        let mut set: BTreeSet<&str> = optional_sets
            .of(loc_str, inert)
            .into_iter()
            .filter(|p| !inert.contains(p) && packages.contains_key(*p) && !omission.contains(p))
            .collect();
        let snapshot: Vec<&str> = set.iter().copied().collect();
        for p in snapshot {
            if let Some(children) = bundled_children_of.get(p) {
                set.extend(children.iter().copied());
            }
        }
        set.into_iter().map(str::to_owned).collect()
    }
}
