use super::{saved_git_url::url_npm_saves, *};
use crate::overrides::{parse_loose_range, registry_spec_valid};

pub(super) fn is_git_resolved(resolved: &str) -> bool {
    resolved.starts_with("git+") || resolved.starts_with("git://")
}

fn validate_git_entry(
    loc: &str,
    entry: &LockfilePackage<'_>,
    resolved: &str,
    root_dependency: bool,
    effective: &EffectiveConfig,
    incoming_specs: Option<&Vec<&str>>,
) -> Result<(), IneligibleReason> {
    let reject = |detail: String| IneligibleReason::NonRegistryResolved {
        path: loc.to_owned(),
        resolved: Some(resolved.to_owned()),
        detail,
    };
    let normalized = crate::git_cache::normalize_git_resolved(resolved)
        .map_err(|err| reject(format!("Git dependency: {err}")))?;
    let commit = normalized
        .rsplit_once('#')
        .map_or("", |(_, fragment)| fragment)
        .split("::")
        .find(|part| !part.starts_with("path:"))
        .unwrap_or_default();
    if effective.npm_major.is_none_or(|major| major < 11) && commit.len() != 40 {
        return Err(reject(
            "Git dependency pinned to a SHA-256 commit, which npm 10 treats as unpinned".to_owned(),
        ));
    }
    if let Some(major) = effective.npm_major.filter(|major| *major >= 11) {
        let mode = effective.allow_git.unwrap_or(if major >= 12 {
            AllowSourceMode::None
        } else {
            AllowSourceMode::All
        });
        if mode == AllowSourceMode::None || (mode == AllowSourceMode::Root && !root_dependency) {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-git".to_owned(),
                value: mode.as_str().to_owned(),
                detail: format!("npm refuses to fetch the Git dependency `{loc}`"),
                path: Some(loc.to_owned()),
            });
        }
    }
    if !matches!(
        normalized_replace_registry_host(&effective.replace_registry_host),
        "registry.npmjs.org" | "never"
    ) {
        return Err(IneligibleReason::UnsupportedConfigOption {
            key: "replace-registry-host".to_owned(),
            value: effective.replace_registry_host.clone(),
            detail: format!("may rewrite the Git dependency `{loc}` into a registry URL"),
            path: Some(loc.to_owned()),
        });
    }
    let mut unnamed_source = None;
    let mut names_source = false;
    let mut needs_kept_url = false;
    for &spec in incoming_specs.into_iter().flatten() {
        if registry_spec_valid(loc, entry, spec) == Some(true) {
            unnamed_source = Some(spec);
            continue;
        }
        check_git_edge(spec, resolved, entry.version.as_deref())
            .map_err(|why| reject(format!("incoming dependency spec `{spec}` {why}")))?;
        needs_kept_url |= !is_git_url_or_shortcut(spec) || spec.contains("semver:");
        names_source = true;
    }
    if (needs_kept_url || unnamed_source.is_some())
        && !is_url_npm_keeps(resolved, effective.npm_major)
    {
        return Err(reject(
            "npm writes another URL for this Git dependency".to_owned(),
        ));
    }
    match unnamed_source {
        Some(spec) if !names_source => Err(reject(format!(
            "incoming dependency spec `{spec}` is not a Git spec"
        ))),
        _ => Ok(()),
    }
}

fn is_git_url_or_shortcut(spec: &str) -> bool {
    let base = spec.split_once('#').map_or(spec, |(base, _)| base);
    ["git+", "git://", "github:", "gitlab:", "bitbucket:"]
        .iter()
        .any(|prefix| base.starts_with(prefix))
        || !base.contains([':', '@'])
}

fn is_url_npm_keeps(resolved: &str, npm_major: Option<u32>) -> bool {
    let GitRepository::Hosted {
        host,
        user,
        project,
    } = git_repository(resolved)
    else {
        return true;
    };
    let base = resolved.split_once('#').map_or(resolved, |(base, _)| base);
    let owner = if user.is_empty() {
        user
    } else {
        format!("{user}/")
    };
    let path = format!("{host}/{owner}{project}.git");
    base.strip_prefix("git+ssh://git@") == Some(path.as_str())
        || (npm_major.is_some_and(|major| major >= 12)
            && base.strip_prefix("git+https://") == Some(path.as_str()))
}

pub(crate) fn names_git_repository(spec: &str) -> bool {
    git_spec_committish(spec).is_some_and(|committish| !committish.contains([':', '%']))
        && git_repository(spec) != GitRepository::Unknown
}

pub(crate) fn git_entry_matches(spec: &str, resolved: &str) -> bool {
    is_git_resolved(resolved)
        && resolved.contains('#')
        && check_git_edge(spec, resolved, None).is_ok()
}

pub(super) fn check_git_edge(
    spec: &str,
    resolved: &str,
    version: Option<&str>,
) -> Result<(), &'static str> {
    let committish = git_spec_committish(spec).ok_or("is not a Git spec")?;
    if committish.contains(|c: char| c == '%' || c.is_ascii_control()) {
        return Err("has an encoded Git fragment");
    }
    let mut named_ref = None;
    let mut range = None;
    let mut names_folder = false;
    for part in committish.split("::") {
        match part.split_once(':') {
            Some(("semver", _)) if range.is_some() => return Err("names more than one range"),
            Some(("semver", wanted)) => range = Some(wanted),
            Some(("path", _)) if names_folder => return Err("names more than one folder"),
            Some(("path", _)) => names_folder = true,
            Some(_) => return Err("has a Git fragment npm warns about"),
            None if named_ref.is_some() => return Err("names more than one Git ref"),
            None => named_ref = Some(part),
        }
    }
    if named_ref.is_some() && range.is_some() {
        return Err("names a Git ref and a range");
    }
    let named_ref = named_ref.unwrap_or_default();
    if !same_git_repository(spec, resolved) {
        return Err("may name another repository");
    }
    if range.is_some_and(|range| !version_in_range(version, range)) {
        return Err("is a Git semver range the locked version may not satisfy");
    }
    let names_commit =
        matches!(named_ref.len(), 40..=64) && named_ref.bytes().all(|b| b.is_ascii_hexdigit());
    if names_commit && git_spec_committish(resolved) != Some(committish) {
        return Err("names another commit");
    }
    Ok(())
}

fn version_in_range(version: Option<&str>, range: &str) -> bool {
    let range = (!range.is_empty() && !range.contains(':'))
        .then(|| npm_semver::Range::parse(range).or_else(|| parse_loose_range(range)))
        .flatten();
    version
        .and_then(npm_semver::Version::parse)
        .zip(range)
        .is_some_and(|(version, range)| range.test(&version))
}

pub(super) const GIST_HOST: &str = "gist.github.com";

const GIT_HOSTS: [&str; 5] = [
    "github.com",
    "gitlab.com",
    "bitbucket.org",
    GIST_HOST,
    "git.sr.ht",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnknownRepository;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum GitRepository<'a> {
    Hosted {
        host: &'static str,
        user: String,
        project: String,
    },
    Url(&'a str),
    Unknown,
}

pub(crate) fn github_repository(spec: &str) -> Result<Option<(String, String)>, UnknownRepository> {
    match git_repository(spec) {
        GitRepository::Hosted {
            host: "github.com",
            user,
            project,
        } => Ok(Some((user, project))),
        GitRepository::Hosted { .. } | GitRepository::Url(_) => Ok(None),
        GitRepository::Unknown => Err(UnknownRepository),
    }
}

fn same_git_repository(spec: &str, resolved: &str) -> bool {
    match (git_repository(spec), git_repository(resolved)) {
        (GitRepository::Unknown, _) | (_, GitRepository::Unknown) => false,
        (a, b) => a == b,
    }
}

pub(super) fn git_repository(spec: &str) -> GitRepository<'_> {
    let base = spec.split_once('#').map_or(spec, |(base, _)| base);
    if base.is_empty()
        || base
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b"\\?%".contains(&b))
    {
        return GitRepository::Unknown;
    }
    for (shortcut, host) in [
        ("github:", "github.com"),
        ("gitlab:", "gitlab.com"),
        ("bitbucket:", "bitbucket.org"),
        ("gist:", GIST_HOST),
    ] {
        if let Some(path) = base.strip_prefix(shortcut) {
            return hosted_repository(host, path);
        }
    }
    if base.matches('@').count() > 1 {
        return GitRepository::Unknown;
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        if base.contains('@') {
            return hosted_url("git+ssh", base);
        }
        if !base.contains(':') && !base.starts_with('.') && base.matches('/').count() == 1 {
            return hosted_repository("github.com", base);
        }
        return GitRepository::Unknown;
    };
    match scheme {
        "git+ssh" | "git+https" | "git+http" | "git+file" | "git+rsync" | "git+ftp" | "git" => {
            let (_, host, _) = authority_parts(rest);
            if is_git_host(host) {
                hosted_url(scheme, rest)
            } else {
                GitRepository::Url(base)
            }
        }
        "ssh" | "https" | "http" => hosted_url(scheme, rest),
        _ => GitRepository::Unknown,
    }
}

pub(super) fn names_repository_page(url: &ParsedHttpUrl) -> bool {
    let host = url.host.strip_prefix("www.").unwrap_or(&url.host);
    let mut segments = url.path.split('/').skip(1);
    let mut next = || segments.next().unwrap_or_default();
    let (user, project, third) = (next(), next(), next());
    let names_project = !user.is_empty() && !project.is_empty();
    match host {
        "github.com" => names_project && matches!(third, "" | "tree"),
        "gitlab.com" => {
            names_project && !url.path.contains("/-/") && !url.path.contains("/archive.tar.gz")
        }
        "bitbucket.org" => names_project && third != "get",
        "git.sr.ht" => names_project && third != "archive",
        GIST_HOST => !user.is_empty() && third != "raw",
        _ => false,
    }
}

fn is_git_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    GIT_HOSTS.contains(&lower.strip_prefix("www.").unwrap_or(&lower))
}

pub(super) fn authority_parts(rest: &str) -> (&str, &str, &str) {
    let authority = rest.split('/').next().unwrap_or_default();
    let (userinfo, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (host, port) = host_port.split_once(':').unwrap_or((host_port, ""));
    (userinfo, host, port)
}

fn hosted_url(scheme: &str, rest: &str) -> GitRepository<'static> {
    let (userinfo, host, port) = authority_parts(rest);
    let path = &rest[rest.find('/').unwrap_or(rest.len())..];
    let lower = host.to_ascii_lowercase();
    let host = if matches!(scheme, "https" | "http") {
        lower.as_str()
    } else {
        host
    };
    let host = match (host.strip_prefix("www.").unwrap_or(host), scheme) {
        ("github.com", "git+ssh" | "git+https" | "git" | "ssh" | "https" | "http") => "github.com",
        ("gitlab.com", "git+ssh" | "git+https" | "ssh" | "https") => "gitlab.com",
        ("bitbucket.org", "git+ssh" | "git+https" | "ssh" | "https") => "bitbucket.org",
        (GIST_HOST, "git+ssh" | "git+https" | "git" | "ssh" | "https") => GIST_HOST,
        _ => return GitRepository::Unknown,
    };
    match port {
        "" => path
            .strip_prefix('/')
            .map_or(GitRepository::Unknown, |path| {
                let kept = path.strip_suffix('/').filter(|_| host != "gitlab.com");
                hosted_repository(host, kept.unwrap_or(path))
            }),
        owner if matches!(scheme, "git+ssh" | "ssh") && !userinfo.is_empty() => {
            if owner.bytes().all(|b| b.is_ascii_digit()) {
                return GitRepository::Unknown;
            }
            hosted_repository(host, &format!("{owner}{path}"))
        }
        _ => GitRepository::Unknown,
    }
}

fn hosted_repository(host: &'static str, path: &str) -> GitRepository<'static> {
    let segments: Vec<&str> = path.split('/').collect();
    let plain = |s: &&str| {
        !matches!(*s, "" | "-" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let shape_ok = match host {
        "gitlab.com" => segments.len() >= 2 && !path.contains("archive.tar.gz"),
        GIST_HOST => segments.len() <= 2,
        _ => segments.len() == 2,
    };
    let Some((last, owner)) = segments.split_last() else {
        return GitRepository::Unknown;
    };
    let project = last.strip_suffix(".git").unwrap_or(last);
    if !shape_ok || !segments.iter().all(plain) || !plain(&project) {
        return GitRepository::Unknown;
    }
    GitRepository::Hosted {
        host,
        user: if host == GIST_HOST {
            String::new()
        } else {
            owner.join("/")
        },
        project: project.to_owned(),
    }
}

pub(crate) fn git_spec_range(spec: &str) -> Option<Option<String>> {
    let base = spec.split_once('#').map_or(spec, |(base, _)| base);
    let is_folder = base.trim_start().starts_with(['.', '/', '~'])
        || (!base.contains(':') && base.matches('/').count() != 1);
    if is_folder {
        return None;
    }
    let range = git_spec_committish(spec)?
        .split("::")
        .filter_map(|part| part.strip_prefix("semver:"))
        .filter_map(|range| range.split(':').next())
        .find(|range| !range.is_empty());
    Some(range.map(percent_decoded))
}

fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let code = (first == b'%')
            .then(|| std::str::from_utf8(tail.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(code.unwrap_or(first));
        rest = if code.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn git_spec_committish(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    let base = spec.split_once('#').map_or(spec, |(base, _)| base);
    let lower = base.to_ascii_lowercase();
    let is_git = [
        "git+",
        "git://",
        "github:",
        "gitlab:",
        "bitbucket:",
        "gist:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || matches!(git_repository(spec), GitRepository::Hosted { .. })
        || (!spec.starts_with(['@', '.', '/', '\\', '~'])
            && !lower.contains(':')
            && base.contains('/'));
    is_git.then(|| {
        spec.split_once('#')
            .map_or("", |(_, committish)| committish)
    })
}

impl<'a, S: ReasonSink> PlanBuilder<'a, '_, S> {
    #[allow(
        clippy::too_many_arguments,
        reason = "the entry and its validated metadata accompany the resolved Git URL"
    )]
    pub(super) fn plan_git(
        &mut self,
        ctx: &PlanContext<'a>,
        loc_str: &str,
        entry: &LockfilePackage<'_>,
        folder_name: String,
        resolved: &str,
        blocked: bool,
        has_bundle_dependencies: bool,
    ) -> Result<(), IneligibleReason> {
        let PlanContext {
            graph,
            workspace_paths,
            effective,
            ..
        } = *ctx;
        let saved = url_npm_saves(resolved, effective.npm_major);
        let resolved = saved.as_deref().unwrap_or(resolved);
        let root_dependency = graph.edges_in.get(loc_str).is_some_and(|from| {
            from.iter()
                .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
        });
        let checked = validate_git_entry(
            loc_str,
            entry,
            resolved,
            root_dependency,
            effective,
            graph.incoming_specs.get(loc_str),
        );
        if let Err(reason) = &checked {
            self.sink.report(reason.clone())?;
        }
        if blocked || checked.is_err() {
            if entry.has_install_script {
                self.sink.unplanned_script_entry(|| UnplannedScriptEntry {
                    path: loc_str.to_owned(),
                    name: folder_name,
                    version: entry.version.as_deref().map(str::to_owned),
                    resolved: Some(resolved.to_owned()),
                    in_bundle: entry.in_bundle,
                });
            }
            return Ok(());
        }
        let optional_set = if entry.optional {
            self.collect_optional_set(ctx, loc_str)
        } else {
            Vec::new()
        };
        self.nodes.push(PlannedNode {
            path: loc_str.to_owned(),
            bins: entry.normalized_bins(Some(&folder_name)),
            name: folder_name,
            version: entry.version.as_deref().map(str::to_owned),
            kind: PlannedNodeKind::Git {
                resolved: resolved.to_owned(),
                integrity: entry.integrity.as_deref().map(str::to_owned),
                root_dependency,
            },
            mutable: entry.has_install_script,
            in_bundle: entry.in_bundle,
            has_bundle_dependencies,
            optional: entry.optional,
            dev: entry.dev,
            peer: entry.peer,
            dev_optional: entry.dev_optional,
            optional_set,
        });
        Ok(())
    }
}
