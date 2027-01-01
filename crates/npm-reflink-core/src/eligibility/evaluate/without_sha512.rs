use super::*;
use crate::fast_path::dir_has_existing_tree;

pub(super) struct FetchOnMiss {
    pub(super) source: TarballSource,
    pub(super) allow_remote_all: bool,
    pub(super) is_root: bool,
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
                && ctx
                    .cwd
                    .is_some_and(|cwd| dir_has_existing_tree(&cwd.join("node_modules")))
        })
    }
}
