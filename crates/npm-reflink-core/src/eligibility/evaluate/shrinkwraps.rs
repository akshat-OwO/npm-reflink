use super::*;

type Entry = serde_json::Map<String, serde_json::Value>;

const FLAGS: [&str; 5] = ["dev", "optional", "devOptional", "peer", "extraneous"];

#[derive(Default)]
pub(in crate::eligibility) struct Shrinkwraps<'a> {
    loaded: BTreeSet<&'a str>,
    below: BTreeSet<&'a str>,
    unread: BTreeSet<&'a str>,
    installed: BTreeSet<&'a str>,
    brought_back: BTreeSet<String>,
}

pub(super) struct ShrinkwrapInputs<'s, 'a> {
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'s BTreeSet<String>,
    pub(super) effective: &'s EffectiveConfig,
    pub(super) config: &'s NpmConfig,
    pub(super) host: NpmHost<'s>,
    pub(super) kept_tree: Option<&'s Path>,
    pub(super) lockfile_raw: Option<&'s str>,
    pub(super) resolved_by_npm: bool,
}

enum Shipped {
    Text(String),
    Installed(String),
    Unread,
    Unknown,
}

impl<'a> Shrinkwraps<'a> {
    pub(super) fn repeating_the_lockfile(
        inputs: &ShrinkwrapInputs<'_, 'a>,
        engine_eval: &mut EngineEvaluator<'_>,
        lookup: &mut dyn IntegrityLookup,
    ) -> Self {
        let mut found = Self::default();
        let effective = inputs.effective;
        if inputs.resolved_by_npm || effective.install_strategy != InstallStrategy::Hoisted {
            return found;
        }
        for (loc, entry) in inputs.packages {
            let loc = loc.as_ref();
            if !entry.loads_shrinkwrap(effective.npm_major)
                || !may_plan_below(inputs, loc, entry)
                || skips_below(inputs, loc, engine_eval)
            {
                continue;
            }
            match shipped(inputs, lookup, loc, entry) {
                Shipped::Text(text) if repeats_lockfile(inputs, loc, &text) => {}
                Shipped::Installed(text) if repeats_lockfile(inputs, loc, &text) => {
                    found.installed.insert(loc);
                }
                Shipped::Text(_) | Shipped::Installed(_) | Shipped::Unknown => continue,
                Shipped::Unread => {
                    found.unread.insert(loc);
                }
            }
            found.loaded.insert(loc);
            let below = packages_inside(inputs.packages, loc).map(|(loc, _)| loc);
            found.below.extend(below);
        }
        found
    }

    pub(super) fn loads(&self, loc: &str) -> bool {
        self.loaded.contains(loc)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.loaded.is_empty()
    }

    pub(in crate::eligibility) fn has_below(&self, loc: &str) -> bool {
        self.below.contains(loc)
    }

    pub(super) fn bring_back(&mut self, left_out: &mut BTreeSet<&str>) {
        let below = &self.below;
        let brought_back = &mut self.brought_back;
        left_out.retain(|loc| {
            let comes_back = below.contains(loc);
            if comes_back {
                brought_back.insert((*loc).to_owned());
            }
            !comes_back
        });
    }

    pub(in crate::eligibility) fn skips_host_checks(&self, loc: &str) -> bool {
        self.brought_back.contains(loc)
    }

    pub(super) fn read_first(&self, skips: &mut UnpackSkips) {
        skips.installed_shrinkwrap = self.installed.first().map(|loc| (*loc).to_owned());
        let Some(loc) = self.unread.first() else {
            return;
        };
        skips.reads_shrinkwraps_first = true;
        skips.unread_shrinkwrap = Some((*loc).to_owned());
        skips
            .unread_bundlers
            .extend(self.unread.iter().map(|loc| (*loc).to_owned()));
    }

    pub(super) fn check_flags(
        &self,
        sink: &mut impl ReasonSink,
        packages: &Packages<'_>,
        flags: &BTreeMap<String, crate::ideal_tree::DepFlags>,
    ) -> Result<(), IneligibleReason> {
        let differs = |loc: &&str| {
            flags
                .get(*loc)
                .is_some_and(|flags| flags.optional != packages[*loc].optional)
        };
        let Some(changed) = self.below.iter().find(|loc| differs(loc)) else {
            return Ok(());
        };
        let above = self.loaded.iter().find(|loc| {
            changed
                .strip_prefix(**loc)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        sink.report(IneligibleReason::NestedShrinkwrap {
            path: above.unwrap_or(changed).to_string(),
        })
    }
}

fn may_plan_below(
    inputs: &ShrinkwrapInputs<'_, '_>,
    loc: &str,
    entry: &LockfilePackage<'_>,
) -> bool {
    let may_be_omitted = |entry: &LockfilePackage<'_>| {
        entry.dev || entry.optional || entry.dev_optional || entry.peer || entry.extraneous
    };
    let is_plain = |entry: &LockfilePackage<'_>| {
        !entry.link
            && !entry.in_bundle
            && !entry.has_bundle_dependencies()
            && entry
                .resolved
                .as_deref()
                .is_some_and(|url| url.starts_with("http"))
    };
    let omits = !inputs.effective.omit.is_empty();
    is_inside_node_modules(loc)
        && !inputs.workspace_paths.contains(loc)
        && is_plain(entry)
        && !entry.optional
        && !entry.dev_optional
        && packages_inside(inputs.packages, loc).all(|(_, below)| {
            is_plain(below) && !below.has_shrinkwrap && !(omits && may_be_omitted(below))
        })
}

fn skips_below(
    inputs: &ShrinkwrapInputs<'_, '_>,
    loc: &str,
    engine_eval: &mut EngineEvaluator<'_>,
) -> bool {
    let (os, cpu, libc) = inputs.host;
    inputs.config.optional_set_rule().skips_while_unpacking()
        && packages_inside(inputs.packages, loc).any(|(_, below)| {
            (below.optional || below.extraneous)
                && !(check_platform_entry(below, os, cpu, libc)
                    && matches!(engine_eval.check(below.engines.as_ref()), EngineCheck::Pass))
        })
}

fn shipped(
    inputs: &ShrinkwrapInputs<'_, '_>,
    lookup: &mut dyn IntegrityLookup,
    loc: &str,
    entry: &LockfilePackage<'_>,
) -> Shipped {
    let Some(integrity) = tarball::tarball_integrity(entry, loc, inputs.effective, lookup) else {
        return Shipped::Unknown;
    };
    let read = |dir: &Path| fs::read_to_string(dir.join("npm-shrinkwrap.json"));
    if let Some(dir) = lookup.store_entry(&integrity) {
        return read(&dir).map_or(Shipped::Unknown, Shipped::Text);
    }
    let installed = inputs
        .kept_tree
        .map(|cwd| cwd.join(loc))
        .filter(|dir| is_installed_as_listed(dir, entry));
    installed.map_or(Shipped::Unread, |dir| {
        read(&dir).map_or(Shipped::Unknown, Shipped::Installed)
    })
}

fn repeats_lockfile(inputs: &ShrinkwrapInputs<'_, '_>, package: &str, text: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Shrinkwrap {
        lockfile_version: Option<u32>,
        packages: Option<BTreeMap<String, Entry>>,
    }
    let Some(raw) = inputs.lockfile_raw else {
        return false;
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(Shrinkwrap {
        lockfile_version: Some(2 | 3),
        packages: Some(mut shipped),
    }) = serde_json::from_str(text)
    else {
        return false;
    };
    shipped.remove("");
    let below: BTreeSet<&str> = packages_inside(inputs.packages, package)
        .map(|(loc, _)| loc)
        .collect();
    let Some(mut listed) = raw_lockfile_entries(raw, &below) else {
        return false;
    };
    shipped.len() == listed.len()
        && shipped.iter_mut().all(|(loc, entry)| {
            listed
                .get_mut(&format!("{package}/{loc}"))
                .is_some_and(|listed| {
                    for flag in FLAGS {
                        entry.remove(flag);
                        listed.remove(flag);
                    }
                    entry == listed
                })
        })
}
