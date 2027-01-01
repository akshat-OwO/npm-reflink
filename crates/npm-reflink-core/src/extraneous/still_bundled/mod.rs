use std::{borrow::Cow, collections::BTreeMap};

use crate::{
    eligibility::{edge_specs, parent_resolve_dir},
    lockfile::{LockfilePackage, location_folder_name},
};

pub(crate) fn comes_back_with_its_bundler(
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    loc: &str,
) -> bool {
    let Some(entry) = packages.get(loc) else {
        return false;
    };
    let is_plain_copy = entry.in_bundle
        && !entry.link
        && !entry.has_tarball_fields()
        && !entry.has_bundle_dependencies()
        && !entry.has_install_script
        && !(entry.dev || entry.optional || entry.dev_optional || entry.peer)
        && edge_specs(entry, false, false).is_empty();
    is_plain_copy
        && packages
            .get(parent_resolve_dir(loc))
            .is_some_and(|bundler| {
                let is_always_installed = !bundler.extraneous
                    && !bundler.link
                    && !bundler.in_bundle
                    && !bundler.optional
                    && !bundler.dev_optional;
                is_always_installed
                    && bundler
                        .normalized_bundle_dependencies()
                        .contains(location_folder_name(loc))
            })
}

#[cfg(test)]
mod tests;
