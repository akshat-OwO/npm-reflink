use super::*;
use crate::{
    counters::{self, Counter},
    hidden_lockfile::HIDDEN_LOCKFILE_REL,
    reconcile::unchanged_in_tree,
};

pub(super) struct FetchOnMiss {
    pub(super) source: TarballSource,
    pub(super) allow_remote_all: bool,
    pub(super) is_root: bool,
}

pub(super) struct WithoutSha512 {
    pub(super) node: PlannedNode,
    pub(super) reason: IneligibleReason,
    pub(super) fetch: Option<IntegrityFetch>,
}

pub(super) fn unplanned_script(
    loc: &str,
    name: &str,
    entry: &LockfilePackage<'_>,
) -> UnplannedScriptEntry {
    UnplannedScriptEntry {
        path: loc.to_owned(),
        name: name.to_owned(),
        version: entry.version.as_deref().map(str::to_owned),
        resolved: entry.resolved.as_deref().map(str::to_owned),
        in_bundle: entry.in_bundle,
    }
}

impl<'a, S: ReasonSink> PlanBuilder<'a, '_, S> {
    pub(super) fn fetch_of(
        &self,
        folder_name: &str,
        entry: &LockfilePackage<'_>,
        fetch_on_miss: Option<FetchOnMiss>,
        reason: &IneligibleReason,
    ) -> Option<IntegrityFetch> {
        let fetch = fetch_on_miss.filter(|_| self.lookup.fetches_miss())?;
        Some(IntegrityFetch {
            name: folder_name.to_owned(),
            package_name: entry.name.as_deref().unwrap_or(folder_name).to_owned(),
            version: entry.version.as_deref().map(str::to_owned),
            source: fetch.source,
            integrity: entry
                .integrity
                .as_deref()
                .filter(|raw| !raw.is_empty())
                .map(str::to_owned),
            allow_remote_all: fetch.allow_remote_all,
            is_root: fetch.is_root,
            has_install_script: entry.has_install_script,
            reason: reason.clone(),
        })
    }

    pub(super) fn fetch_or_report(
        &mut self,
        loc_str: &str,
        fetch: Option<IntegrityFetch>,
        reason: IneligibleReason,
    ) -> Result<(), IneligibleReason> {
        match fetch {
            Some(fetch) => {
                self.integrity_fetches.insert(loc_str.to_owned(), fetch);
                Ok(())
            }
            None => self.sink.report(reason),
        }
    }

    pub(super) fn updates_hoisted_tree(&self, ctx: &PlanContext<'_>) -> bool {
        *self.updates_hoisted_tree.get_or_init(|| {
            ctx.cmd == InstallCommand::Install
                && ctx.effective.install_strategy != InstallStrategy::Linked
                && ctx.cwd.is_some_and(|cwd| {
                    counters::inc(Counter::FsStat);
                    cwd.join(HIDDEN_LOCKFILE_REL).is_file()
                })
        })
    }

    pub(super) fn settle_without_sha512(
        &mut self,
        ctx: &PlanContext<'a>,
    ) -> Result<BTreeMap<String, IneligibleReason>, IneligibleReason> {
        let mut planned = BTreeMap::new();
        let undecided = std::mem::take(&mut self.without_sha512);
        let Some(cwd) = ctx.cwd.filter(|_| !undecided.is_empty()) else {
            return Ok(planned);
        };
        let npm_major = ctx.effective.npm_major;
        let locs: Vec<&str> = undecided
            .iter()
            .map(|package| package.node.path.as_str())
            .collect();
        let kept: BTreeSet<String> = unchanged_in_tree(cwd, &locs, npm_major, |loc| {
            Some(left_out_package(loc, ctx.packages.get(loc)?, npm_major))
        })
        .into_iter()
        .map(str::to_owned)
        .collect();
        for WithoutSha512 {
            node,
            reason,
            fetch,
        } in undecided
        {
            if !kept.contains(&node.path) {
                let is_fetched = fetch.is_some();
                self.fetch_or_report(&node.path, fetch, reason.clone())?;
                if !is_fetched {
                    self.report_unplanned_scripts(ctx, &node);
                    continue;
                }
            }
            planned.insert(node.path.clone(), reason);
            self.nodes.push(node);
        }
        Ok(planned)
    }

    fn report_unplanned_scripts(&mut self, ctx: &PlanContext<'_>, node: &PlannedNode) {
        if let Some(entry) = ctx.packages.get(node.path.as_str())
            && entry.has_install_script
        {
            self.sink
                .unplanned_script_entry(|| unplanned_script(&node.path, &node.name, entry));
        }
    }
}
