use super::*;
use crate::policy::version_from_tgz;

impl PlanContext<'_> {
    pub(super) fn leaves_an_alias_unnamed(
        &self,
        resolved: Option<&str>,
        is_renamed: bool,
        incoming_specs: Option<&Vec<&str>>,
    ) -> bool {
        let is_aliased = is_renamed
            || incoming_specs
                .into_iter()
                .flatten()
                .any(|spec| alias_target(spec).is_some());
        is_aliased
            && self.config.defines_script_policy_keys()
            && resolved.and_then(version_from_tgz).is_none()
    }

    pub(super) fn may_run_scripts(&self, loc: &str, entry: &LockfilePackage<'_>) -> bool {
        entry.has_install_script
            || self
                .cwd
                .is_some_and(|cwd| cwd.join(loc).join("binding.gyp").is_file())
    }

    pub(super) fn name_from_dependents(&self, loc: &str, folder_name: &str) -> EdgeName {
        let dependents = self.graph.edges_in.get(loc).into_iter().flatten();
        let specs = self.graph.incoming_specs.get(loc).into_iter().flatten();
        let names: Vec<(&str, &str)> = dependents
            .zip(specs)
            .map(|(&(from, _), spec)| (from, alias_target(spec).unwrap_or(folder_name)))
            .collect();
        let named_first = self.first_dependent(loc).and_then(|owner| {
            let (_, name) = names.iter().find(|(from, _)| *from == owner)?;
            Some(*name)
        });
        let agreed = || {
            let (_, name) = names.first()?;
            names
                .iter()
                .all(|(_, other)| other == name)
                .then_some(*name)
        };
        match named_first.or_else(agreed) {
            None | Some("") => EdgeName::Unknown,
            Some(name) if name == folder_name => EdgeName::Folder,
            Some(name) => EdgeName::Package(name.to_owned()),
        }
    }

    fn first_dependent<'l>(&self, loc: &'l str) -> Option<&'l str> {
        let owner = parent_resolve_dir(loc);
        let is_loaded_in_order = !self.resolved_by_npm
            && self.effective.install_strategy != InstallStrategy::Linked
            && (owner.is_empty() || is_inside_node_modules(owner));
        is_loaded_in_order.then_some(owner)
    }
}
