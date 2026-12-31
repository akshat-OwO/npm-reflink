use super::*;

pub(crate) fn folder_spec_path(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    if spec.starts_with('.') {
        return Some(spec);
    }
    spec.get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &spec[5..])
}

fn remote_tarball_urls_match(spec_url: &str, resolved: &str) -> bool {
    ParsedHttpUrl::parse(spec_url).is_some() && spec_url == resolved
}

fn is_https_remote_tarball_spec(spec: &str) -> Option<&str> {
    let inner = spec.trim();
    let lower = inner.to_ascii_lowercase();
    if !lower.starts_with("https://") || inner.contains('#') {
        return None;
    }
    let parsed = ParsedHttpUrl::parse(inner)?;
    if parsed.path.ends_with(".git") || names_repository_page(&parsed) {
        return None;
    }
    Some(inner)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_registry_resolved<'e>(
    loc: &str,
    pkg_name: &str,
    resolved: &str,
    is_pinned: bool,
    effective: &'e EffectiveConfig,
    urls: &mut RegistryUrls<'e>,
    workspace_paths: &BTreeSet<String>,
    edges_in: Option<&Vec<(&str, bool)>>,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<RegistryFetch, IneligibleReason> {
    let Some(resolved_url) = ParsedHttpUrl::parse(resolved) else {
        check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: "resolved value is not an HTTP(S) registry tarball URL".to_owned(),
        });
    };

    if resolved_url.path.ends_with(".git") || resolved.contains('#') {
        check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: "resolved URL appears to be a git repository".to_owned(),
        });
    }

    let effective_url = apply_replace_registry_host_parsed(
        &resolved_url,
        urls.registry.as_ref(),
        &effective.replace_registry_host,
    );
    let has_https_remote_edge = incoming_specs
        .into_iter()
        .flatten()
        .any(|spec| is_https_remote_tarball_spec(spec).is_some());

    if has_https_remote_edge {
        for &spec in incoming_specs.into_iter().flatten() {
            if let Some(url) = is_https_remote_tarball_spec(spec) {
                let same_url = remote_tarball_urls_match(url, resolved);
                if !same_url {
                    return Err(IneligibleReason::NonRegistryResolved {
                        path: loc.to_owned(),
                        resolved: Some(resolved.to_owned()),
                        detail: format!(
                            "incoming dependency spec `{spec}` does not match resolved URL"
                        ),
                    });
                }
            } else if is_non_registry_spec(spec) {
                return Err(IneligibleReason::NonRegistryResolved {
                    path: loc.to_owned(),
                    resolved: Some(resolved.to_owned()),
                    detail: format!("incoming dependency spec `{spec}` is not a registry spec"),
                });
            }
        }

        if resolved_url.scheme != "https" {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "remote tarball URL must use https://".to_owned(),
            });
        }
        if !is_pinned {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "remote tarball URL requires an integrity".to_owned(),
            });
        }
        if effective_url.as_ref() != Some(&resolved_url) {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: Some(resolved.to_owned()),
                detail: "`replace-registry-host` may rewrite remote tarball URL".to_owned(),
            });
        }

        let allow_remote_mode = effective.allow_remote_mode();
        let is_root = edges_in.is_some_and(|edges| {
            edges
                .iter()
                .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
        });
        let allowed = match allow_remote_mode {
            AllowSourceMode::All => true,
            AllowSourceMode::None => false,
            AllowSourceMode::Root => {
                let all_remote_edges_root = edges_in.zip(incoming_specs).is_some_and(|(e, s)| {
                    e.iter().zip(s).all(|((from, _), spec)| {
                        is_https_remote_tarball_spec(spec).is_none()
                            || from.is_empty()
                            || workspace_paths.contains(*from)
                    })
                });
                is_root && all_remote_edges_root
            }
        };
        if !allowed {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-remote".to_owned(),
                value: allow_remote_mode.as_str().to_owned(),
                detail: format!("npm refuses to fetch remote tarball `{loc}` (`{resolved}`)"),
                path: Some(loc.to_owned()),
            });
        }

        return Ok(RegistryFetch {
            spec: FetchSpec::Resolved,
            allow_remote_all: false,
            is_root,
            is_remote_tarball: true,
        });
    }

    check_incoming_registry_specs(loc, Some(resolved), incoming_specs)?;

    let configured_registry = configured_registry(pkg_name, effective);

    let matches_effective_configured = effective_url
        .as_ref()
        .zip(urls.parse(configured_registry))
        .is_some_and(|(eff, reg)| eff.matches_registry(reg));
    let has_incoming_edges = incoming_specs.is_some_and(|specs| !specs.is_empty());

    if let Some(mode @ (AllowSourceMode::None | AllowSourceMode::Root)) = effective.allow_remote
        && !(has_incoming_edges && matches_effective_configured)
    {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "allow-remote".to_owned(),
            value: mode.as_str().to_owned(),
            detail: format!(
                "cannot establish npm's registry exemption for `{loc}` (`{resolved}`) against \
                 configured registry `{configured_registry}` with `replace-registry-host={}`",
                effective.replace_registry_host
            ),
            path: Some(loc.to_owned()),
        });
    }

    let matches_default_npm = effective.allow_remote == Some(AllowSourceMode::All)
        && urls
            .parse(DEFAULT_REGISTRY)
            .is_some_and(|reg| resolved_url.matches_registry(reg))
        && resolved_url.path.contains("/-/");

    let npm_fetches_it =
        effective_url.is_some() && effective.allow_remote_mode() == AllowSourceMode::All;
    if !matches_effective_configured && !matches_default_npm && !npm_fetches_it {
        return Err(IneligibleReason::NonRegistryResolved {
            path: loc.to_owned(),
            resolved: Some(resolved.to_owned()),
            detail: format!(
                "resolved URL does not match configured registry `{configured_registry}`"
            ),
        });
    }

    let arborist_url = if effective.npm_major == Some(10) {
        arborist_registry_resolved_npm10(
            &resolved_url,
            &effective.registry,
            &effective.replace_registry_host,
        )
    } else {
        effective_url
    };
    let spec = match arborist_url {
        Some(url) if url == resolved_url => FetchSpec::Resolved,
        Some(url)
            if !resolved.contains('?')
                && (url.host == resolved_url.host
                    || moves_to_registry(resolved, &resolved_url, &url, effective)) =>
        {
            request_cache_url(&url).map_or(FetchSpec::Unknown, FetchSpec::Rewritten)
        }
        _ => FetchSpec::Unknown,
    };
    Ok(RegistryFetch {
        spec,
        allow_remote_all: effective.npm_major.is_some_and(|major| major >= 11)
            && has_incoming_edges
            && matches_effective_configured,
        is_root: false,
        is_remote_tarball: false,
    })
}

#[derive(Debug, Clone)]
pub(super) enum FetchSpec {
    Resolved,
    Rewritten(String),
    Unknown,
}

impl FetchSpec {
    pub(super) fn rewritten(&self) -> Option<Option<String>> {
        match self {
            Self::Resolved => Some(None),
            Self::Rewritten(url) => Some(Some(url.clone())),
            Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct RegistryFetch {
    pub(super) spec: FetchSpec,
    pub(super) allow_remote_all: bool,
    pub(super) is_root: bool,
    pub(super) is_remote_tarball: bool,
}

fn check_incoming_registry_specs(
    loc: &str,
    resolved: Option<&str>,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<(), IneligibleReason> {
    for &spec in incoming_specs.into_iter().flatten() {
        if is_non_registry_spec(spec) {
            return Err(IneligibleReason::NonRegistryResolved {
                path: loc.to_owned(),
                resolved: resolved.map(str::to_owned),
                detail: format!("incoming dependency spec `{spec}` is not a registry spec"),
            });
        }
    }
    Ok(())
}

pub(super) fn missing_resolved(loc: &str, detail: &str) -> IneligibleReason {
    IneligibleReason::NonRegistryResolved {
        path: loc.to_owned(),
        resolved: None,
        detail: format!("missing `resolved` URL {detail}"),
    }
}

pub(super) fn release_age_detail(why: &str) -> String {
    format!("with `before` or `min-release-age` set, and {why}")
}

pub(super) fn validate_registry_fetch_without_resolved(
    loc: &str,
    pkg_name: &str,
    version: Option<&str>,
    effective: &EffectiveConfig,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<Option<(String, i64)>, IneligibleReason> {
    if version.is_none_or(str::is_empty) {
        return Err(missing_resolved(loc, "and `version`"));
    }
    check_incoming_registry_specs(loc, None, incoming_specs)?;
    let too_uncertain = |why: &str| missing_resolved(loc, &release_age_detail(why));
    match effective.release_cutoff {
        ReleaseCutoff::Unset => Ok(None),
        ReleaseCutoff::Unknown => Err(too_uncertain("the cutoff date can't be read exactly")),
        ReleaseCutoff::PublishedBy(cutoff_ms) => packument_url(pkg_name, effective)
            .map(|url| Some((url, cutoff_ms)))
            .map_err(too_uncertain),
    }
}

mod access;
mod ci;
pub(crate) use access::*;

mod fetch_url;
pub(crate) use fetch_url::*;

mod url;
pub(super) use url::*;
