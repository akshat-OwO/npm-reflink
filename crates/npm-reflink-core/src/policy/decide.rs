use super::*;
use crate::eligibility::github_repository;

impl ScriptPolicy {
    pub fn resolve(
        npm_major: u32,
        root_manifest: &Manifest<'_>,
        config: &NpmConfig,
        argv: &[&str],
    ) -> Policy {
        let policy_keys = npm_major >= 11 && config.defines_script_policy_keys();
        let layered = config.resolve_script_policy_config(argv, policy_keys);

        if let Some(reason) = layered.fallback_reason {
            return Policy::with_fallback(npm_major, policy_keys, layered.ignore_scripts, reason);
        }

        if layered.cli_or_env_allow_scripts {
            return Policy::with_fallback(
                npm_major,
                policy_keys,
                layered.ignore_scripts,
                "allow-scripts-cli".to_owned(),
            );
        }

        if !policy_keys {
            return Policy {
                npm_major,
                script_policy: false,
                ignore_scripts: layered.ignore_scripts,
                strict_allow_scripts: false,
                dangerously_allow_all_scripts: false,
                rules: Vec::new(),
                fallback_reason: None,
            };
        }

        let pkg_entries = match parse_manifest_allow_scripts(root_manifest.allow_scripts.as_ref()) {
            Ok(entries) => entries,
            Err(reason) => {
                return Policy::with_fallback(npm_major, true, layered.ignore_scripts, reason);
            }
        };

        let rc_entries = match layered.rc_allow_scripts.as_deref() {
            Some(raw_list) => match parse_npmrc_allow_scripts(raw_list) {
                Ok(entries) => entries,
                Err(reason) => {
                    return Policy::with_fallback(npm_major, true, layered.ignore_scripts, reason);
                }
            },
            None => Vec::new(),
        };

        if !pkg_entries.is_empty() && !rc_entries.is_empty() {
            return Policy::with_fallback(
                npm_major,
                true,
                layered.ignore_scripts,
                "allow-scripts-shadowed".to_owned(),
            );
        }

        let rules = if !pkg_entries.is_empty() {
            pkg_entries
        } else {
            rc_entries
        };

        Policy {
            npm_major,
            script_policy: true,
            ignore_scripts: layered.ignore_scripts,
            strict_allow_scripts: layered.strict_allow_scripts,
            dangerously_allow_all_scripts: layered.dangerously_allow_all_scripts,
            rules,
            fallback_reason: None,
        }
    }
}

impl Policy {
    fn with_fallback(
        npm_major: u32,
        script_policy: bool,
        ignore_scripts: bool,
        reason: String,
    ) -> Self {
        Self {
            npm_major,
            script_policy,
            ignore_scripts,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            rules: Vec::new(),
            fallback_reason: Some(reason),
        }
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    pub fn has_script_policy(&self) -> bool {
        self.script_policy
    }

    pub fn ignore_scripts(&self) -> bool {
        self.ignore_scripts
    }

    pub fn strict_allow_scripts(&self) -> bool {
        self.strict_allow_scripts && !self.ignore_scripts && !self.dangerously_allow_all_scripts
    }

    pub fn dangerously_allow_all_scripts(&self) -> bool {
        self.dangerously_allow_all_scripts
    }

    pub fn decide(&self, pkg: &ScriptPackage<'_>) -> Decision {
        if let Some(reason) = &self.fallback_reason {
            return Decision::Fallback(reason.clone());
        }

        if self.ignore_scripts {
            return Decision::Skip(SkipReason::IgnoreScripts);
        }

        if !pkg.has_install_script {
            return Decision::Skip(SkipReason::NoScripts);
        }

        if pkg.is_workspace {
            return Decision::Run;
        }

        if !self.script_policy {
            return Decision::Run;
        }

        if self.dangerously_allow_all_scripts {
            return Decision::Run;
        }

        if pkg.in_bundle {
            return if self.npm_major == 11 {
                Decision::Run
            } else {
                Decision::Skip(SkipReason::Bundled)
            };
        }

        if pkg.edge_name == EdgeName::Unknown {
            return Decision::Fallback("aliased-package-name".to_owned());
        }

        if self.has_github_rules()
            && git_source(pkg).is_some_and(|resolved| github_repository(resolved).is_err())
        {
            return Decision::Fallback("unsupported-allow-scripts-spec".to_owned());
        }

        let verdict = self.match_allow_scripts(pkg);
        if self.npm_major == 11 {
            match verdict {
                Some(true) => Decision::Run,
                Some(false) => Decision::Skip(SkipReason::Denied),
                None => {
                    if self.strict_allow_scripts {
                        Decision::Fallback("strict-allow-scripts".to_owned())
                    } else {
                        Decision::Run
                    }
                }
            }
        } else {
            match verdict {
                Some(true) => Decision::Run,
                Some(false) => Decision::Skip(SkipReason::Denied),
                None => {
                    if self.strict_allow_scripts {
                        Decision::Fallback("strict-allow-scripts".to_owned())
                    } else {
                        Decision::Skip(SkipReason::Unreviewed)
                    }
                }
            }
        }
    }

    pub fn is_unreviewed(&self, pkg: &ScriptPackage<'_>) -> bool {
        if self.fallback_reason.is_some()
            || self.ignore_scripts
            || self.dangerously_allow_all_scripts
            || !self.script_policy
            || !pkg.has_install_script
            || pkg.is_workspace
            || pkg.in_bundle
        {
            return false;
        }
        self.match_allow_scripts(pkg).is_none()
    }

    fn has_github_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| matches!(rule.matcher, AllowMatcher::GitHub { .. }))
    }

    fn match_allow_scripts(&self, pkg: &ScriptPackage<'_>) -> Option<bool> {
        if pkg.in_bundle || self.rules.is_empty() {
            return None;
        }

        let trusted = trusted_registry_identity(pkg);
        let git = git_source(pkg);
        let mut any_allow = false;
        let mut any_deny = false;

        for rule in &self.rules {
            let matched = match &rule.matcher {
                AllowMatcher::NameOnly(name) => trusted
                    .as_ref()
                    .is_some_and(|trusted| trusted.name == *name),
                AllowMatcher::ExactVersions { name, versions } => {
                    trusted.as_ref().is_some_and(|trusted| {
                        trusted.name == *name
                            && match &trusted.version {
                                Some(version) => versions.contains(version),
                                None => !rule.allowed,
                            }
                    })
                }
                AllowMatcher::GitHub {
                    repository,
                    commit_prefix,
                } => git.is_some_and(|resolved| {
                    let commit = locked_commit(resolved).unwrap_or("");
                    commit.starts_with(commit_prefix.as_str())
                        && github_repository(resolved)
                            .is_ok_and(|named| named.as_ref() == Some(repository))
                }),
            };
            if matched {
                if rule.allowed {
                    any_allow = true;
                } else {
                    any_deny = true;
                }
            }
        }

        if any_deny {
            Some(false)
        } else if any_allow {
            Some(true)
        } else {
            None
        }
    }
}

fn git_source<'a>(pkg: &ScriptPackage<'a>) -> Option<&'a str> {
    pkg.resolved.filter(|resolved| resolved.starts_with("git"))
}

fn locked_commit(resolved: &str) -> Option<&str> {
    let (_, committish) = resolved.split_once('#')?;
    committish.split("::").find(|part| !part.contains(':'))
}
