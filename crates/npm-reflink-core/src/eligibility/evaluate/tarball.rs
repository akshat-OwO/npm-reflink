use super::{
    local_tarball::{check_local_tarball, local_tarball_path},
    *,
};
use crate::policy::{EdgeName, version_from_tgz};

pub(super) fn tarball_integrity(
    entry: &LockfilePackage<'_>,
    loc: &str,
    effective: &EffectiveConfig,
    lookup: &mut dyn IntegrityLookup,
) -> Option<Integrity> {
    let listed = entry.integrity.as_deref().filter(|raw| !raw.is_empty());
    let sha1 = match listed {
        Some(raw) => match Integrity::parse(raw) {
            Ok(integrity) => return Some(integrity),
            Err(_) => Some(Sha1Digest::parse_sri_only(raw)?),
        },
        None => None,
    };
    let pkg_name = entry
        .name
        .as_deref()
        .unwrap_or_else(|| location_folder_name(loc));
    let resolved = entry.resolved.as_deref();
    if resolved.is_some_and(|url| !url.starts_with("http")) {
        return None;
    }
    let found = lookup.lookup(&IntegrityRequest {
        path: loc,
        version: entry.version.as_deref(),
        tarball_url: resolved.map(|url| tarball_fetch_url(url, effective)),
        sha1,
        packument_url: packument_url(pkg_name, effective),
        rewrite: tarball_rewrite(effective),
    });
    found.ok().map(|found| found.sha512)
}

const NAMED_BY_DEPENDENTS: &str =
    "npm names it for `allowScripts` after the packages that depend on it";

struct FetchOnMiss {
    source: TarballSource,
    allow_remote_all: bool,
    is_root: bool,
}

impl PlanContext<'_> {
    fn leaves_an_alias_unnamed(
        &self,
        resolved: Option<&str>,
        is_renamed: bool,
        incoming_specs: Option<&Vec<&str>>,
    ) -> bool {
        let is_aliased = is_renamed
            || incoming_specs
                .into_iter()
                .flatten()
                .any(|spec| spec.trim().starts_with("npm:"));
        is_aliased
            && self.config.defines_script_policy_keys()
            && resolved.and_then(version_from_tgz).is_none()
    }

    fn may_run_scripts(&self, loc: &str, entry: &LockfilePackage<'_>) -> bool {
        entry.has_install_script
            || self
                .cwd
                .is_some_and(|cwd| cwd.join(loc).join("binding.gyp").is_file())
    }
}

impl<'a, S: ReasonSink> PlanBuilder<'a, '_, S> {
    fn miss(
        &mut self,
        loc_str: &str,
        folder_name: &str,
        entry: &LockfilePackage<'_>,
        fetch_on_miss: Option<FetchOnMiss>,
        reason: IneligibleReason,
    ) -> Result<(), IneligibleReason> {
        match (fetch_on_miss, self.lookup.fetches_miss()) {
            (Some(fetch), true) => {
                self.integrity_fetches.insert(
                    loc_str.to_owned(),
                    IntegrityFetch {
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
                        reason,
                    },
                );
                Ok(())
            }
            _ => self.sink.report(reason),
        }
    }
    pub(in crate::eligibility) fn derived(
        lockfile: Option<&str>,
        found: FoundIntegrity,
    ) -> (Integrity, Option<DerivedIntegrity>) {
        (
            found.sha512,
            Some(DerivedIntegrity {
                lockfile: lockfile.map(str::to_owned),
                sha1: found.sha1.map(Sha1Digest::to_sri),
            }),
        )
    }
    pub(super) fn plan_tarball(
        &mut self,
        ctx: &PlanContext<'a>,
        loc_str: &str,
        entry: &LockfilePackage<'_>,
        folder_name: String,
        blocked: bool,
        has_bundle_dependencies: bool,
    ) -> Result<(), IneligibleReason> {
        let PlanContext {
            effective,
            workspace_paths,
            graph,
            ..
        } = *ctx;
        let pkg_name = entry.name.as_deref().unwrap_or(&folder_name);
        let lock_integrity = entry.integrity.as_deref().filter(|s| !s.is_empty());
        let is_pinned = lock_integrity.is_some_and(|raw| {
            Integrity::parse(raw).is_ok() || Sha1Digest::parse_sri_only(raw).is_some()
        });

        let incoming_specs = graph.incoming_specs.get(loc_str);
        let mut registry_fetch = None;
        let mut age_cutoff = None;
        let resolved: Result<Option<&str>, ()> = match entry.resolved.as_deref() {
            Some(resolved) if local_tarball_path(resolved).is_some() => {
                match check_local_tarball(
                    ctx,
                    self.lookup,
                    loc_str,
                    entry,
                    resolved,
                    has_bundle_dependencies,
                ) {
                    Ok(()) => {
                        self.edge_names
                            .insert(loc_str.to_owned(), EdgeName::NotRegistry);
                        Ok(Some(resolved))
                    }
                    Err(detail) => {
                        self.sink.report(IneligibleReason::NonRegistryResolved {
                            path: loc_str.to_owned(),
                            resolved: Some(resolved.to_owned()),
                            detail: detail.to_owned(),
                        })?;
                        Err(())
                    }
                }
            }
            Some(resolved) => {
                match validate_registry_resolved(
                    loc_str,
                    pkg_name,
                    resolved,
                    is_pinned,
                    effective,
                    &mut self.registry_urls,
                    workspace_paths,
                    graph.edges_in.get(loc_str),
                    incoming_specs,
                ) {
                    Ok(fetch) => {
                        let edge_name = if fetch.is_remote_tarball {
                            EdgeName::NotRegistry
                        } else if ctx.leaves_an_alias_unnamed(
                            Some(resolved),
                            pkg_name != folder_name,
                            incoming_specs,
                        ) {
                            EdgeName::Alias
                        } else {
                            EdgeName::Folder
                        };
                        if edge_name != EdgeName::Folder {
                            self.edge_names.insert(loc_str.to_owned(), edge_name);
                        }
                        if edge_name == EdgeName::Alias && ctx.may_run_scripts(loc_str, entry) {
                            self.sink.report(IneligibleReason::NonRegistryResolved {
                                path: loc_str.to_owned(),
                                resolved: Some(resolved.to_owned()),
                                detail: NAMED_BY_DEPENDENTS.to_owned(),
                            })?;
                            Err(())
                        } else {
                            registry_fetch = Some(fetch);
                            Ok(Some(resolved))
                        }
                    }
                    Err(reason) => {
                        self.sink.report(reason)?;
                        Err(())
                    }
                }
            }
            None => match validate_registry_fetch_without_resolved(
                loc_str,
                pkg_name,
                entry.version.as_deref(),
                effective,
                incoming_specs,
            ) {
                Ok(cutoff) => {
                    let is_unnamed = cutoff.is_some()
                        && ctx.leaves_an_alias_unnamed(
                            None,
                            pkg_name != folder_name,
                            incoming_specs,
                        );
                    if is_unnamed {
                        self.edge_names.insert(loc_str.to_owned(), EdgeName::Alias);
                    }
                    if is_unnamed && ctx.may_run_scripts(loc_str, entry) {
                        let detail = release_age_detail(NAMED_BY_DEPENDENTS);
                        self.sink.report(missing_resolved(loc_str, &detail))?;
                        Err(())
                    } else {
                        age_cutoff = cutoff;
                        Ok(None)
                    }
                }
                Err(reason) => {
                    self.sink.report(reason)?;
                    Err(())
                }
            },
        };
        let fetch_on_miss = || match (resolved, &registry_fetch) {
            _ if blocked => None,
            (Ok(Some(url)), Some(fetch))
                if fetch.is_remote_tarball
                    || configured_registry(pkg_name, effective)
                        == configured_registry(&folder_name, effective) =>
            {
                let source = TarballSource::Resolved {
                    resolved: url.to_owned(),
                    rewritten: fetch.spec.rewritten()?,
                };
                Some(FetchOnMiss {
                    source,
                    allow_remote_all: fetch.allow_remote_all,
                    is_root: fetch.is_root,
                })
            }
            (Ok(None), _) => {
                let source = TarballSource::Packument {
                    url: packument_url(pkg_name, effective).ok()?,
                    version: entry.version.as_deref()?.to_owned(),
                };
                Some(FetchOnMiss {
                    source,
                    allow_remote_all: false,
                    is_root: false,
                })
            }
            _ => None,
        };
        let age = match &age_cutoff {
            Some((packument_url, cutoff_ms)) => self.lookup.check_release_age(&ReleaseAgeRequest {
                path: loc_str,
                packument_url,
                version: entry.version.as_deref().unwrap_or_default(),
                integrity: lock_integrity,
                cutoff_ms: *cutoff_ms,
            }),
            None => Ok(()),
        };
        let is_old_enough = age.is_ok();
        if let Err(why) = age {
            let reason = missing_resolved(loc_str, &release_age_detail(&why));
            self.miss(loc_str, &folder_name, entry, fetch_on_miss(), reason)?;
        }
        let parsed_integrity = match lock_integrity {
            _ if !is_old_enough => None,
            Some(raw_integrity) => match Integrity::parse(raw_integrity) {
                Ok(parsed) => Some((parsed, None)),
                Err(err) => match (Sha1Digest::parse_sri_only(raw_integrity), resolved) {
                    (Some(sha1), Ok(resolved)) => {
                        match self.lookup.lookup(&IntegrityRequest {
                            path: loc_str,
                            version: entry.version.as_deref(),
                            tarball_url: resolved.map(|url| tarball_fetch_url(url, effective)),
                            sha1: Some(sha1),
                            packument_url: packument_url(pkg_name, effective),
                            rewrite: tarball_rewrite(effective),
                        }) {
                            Ok(found) => Some(Self::derived(Some(raw_integrity), found)),
                            Err(detail) => {
                                self.miss(
                                    loc_str,
                                    &folder_name,
                                    entry,
                                    fetch_on_miss(),
                                    IneligibleReason::UnsupportedIntegrity {
                                        path: loc_str.to_owned(),
                                        integrity: raw_integrity.to_owned(),
                                        detail: format!("only `sha1`: {detail}"),
                                    },
                                )?;
                                None
                            }
                        }
                    }
                    _ => {
                        self.sink.report(IneligibleReason::UnsupportedIntegrity {
                            path: loc_str.to_owned(),
                            integrity: raw_integrity.to_owned(),
                            detail: err.to_string(),
                        })?;
                        None
                    }
                },
            },
            None => {
                let found = match resolved {
                    Ok(resolved) => self.lookup.lookup(&IntegrityRequest {
                        path: loc_str,
                        version: entry.version.as_deref(),
                        tarball_url: resolved.map(|url| tarball_fetch_url(url, effective)),
                        sha1: None,
                        packument_url: packument_url(pkg_name, effective),
                        rewrite: tarball_rewrite(effective),
                    }),
                    Err(()) => Err("not looked up for a non-registry entry".to_owned()),
                };
                match found {
                    Ok(found) => Some(Self::derived(None, found)),
                    Err(detail) => {
                        self.miss(
                            loc_str,
                            &folder_name,
                            entry,
                            fetch_on_miss(),
                            IneligibleReason::MissingIntegrity {
                                path: loc_str.to_owned(),
                                detail,
                            },
                        )?;
                        None
                    }
                }
            }
        };
        let (false, Ok(resolved), Some((parsed_integrity, derived))) =
            (blocked, resolved, parsed_integrity)
        else {
            if entry.has_install_script {
                self.sink.unplanned_script_entry(|| UnplannedScriptEntry {
                    path: loc_str.to_owned(),
                    name: folder_name,
                    version: entry.version.as_deref().map(str::to_owned),
                    resolved: entry.resolved.as_deref().map(str::to_owned),
                    in_bundle: entry.in_bundle,
                });
            }
            return Ok(());
        };

        let bins = entry.normalized_bins(Some(&folder_name));
        let optional_set = if entry.optional {
            self.collect_optional_set(ctx, loc_str)
        } else {
            Vec::new()
        };

        if let Some(fetch) = &registry_fetch
            && let Some(rewritten) = fetch.spec.rewritten()
            && derived.is_none()
            && resolved.is_some()
            && (fetch.is_remote_tarball
                || configured_registry(pkg_name, effective)
                    == configured_registry(&folder_name, effective))
        {
            self.prefetch.insert(
                loc_str.to_owned(),
                PrefetchSpec {
                    rewritten,
                    allow_remote_all: fetch.allow_remote_all,
                    is_root: fetch.is_root,
                    is_remote_tarball: fetch.is_remote_tarball,
                },
            );
        }
        if resolved.is_none()
            && let Some(version) = entry.version.as_deref()
        {
            self.registry_manifests.insert(
                loc_str.to_owned(),
                RegistryManifest {
                    package_name: pkg_name.to_owned(),
                    packument_url: packument_url(pkg_name, effective),
                    version: version.to_owned(),
                },
            );
        }

        self.nodes.push(PlannedNode {
            path: loc_str.to_owned(),
            name: folder_name,
            version: entry.version.as_deref().map(str::to_owned),
            kind: PlannedNodeKind::Package {
                integrity: parsed_integrity.to_sri(),
                resolved: resolved.map(str::to_owned),
                derived,
            },
            mutable: entry.has_install_script,
            in_bundle: entry.in_bundle,
            has_bundle_dependencies,
            optional: entry.optional,
            dev: entry.dev,
            peer: entry.peer,
            dev_optional: entry.dev_optional,
            optional_set,
            bins,
        });
        Ok(())
    }
}
