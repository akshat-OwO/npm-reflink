use super::{evaluate::Shrinkwraps, *};

pub(super) struct EngineWarningScan<'s, 'a, 'm> {
    pub(super) order: &'s [Cow<'a, str>],
    pub(super) packages: &'s BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    pub(super) workspace_paths: &'s BTreeSet<String>,
    pub(super) manifests: &'s ProjectManifests<'m>,
    pub(super) omission: &'s Omission<'a>,
    pub(super) shrinkwraps: &'s Shrinkwraps<'a>,
    pub(super) root_has_dev_engines: bool,
    pub(super) lockfile_raw: Option<&'s str>,
    pub(super) cwd: Option<&'s Path>,
}

enum EnginesSource<'s> {
    Lock(&'s str),
    File(PathBuf),
}

pub(super) fn collect_engine_warnings(
    scan: &EngineWarningScan<'_, '_, '_>,
    config: &NpmConfig,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Vec<crate::engine_warnings::EngineWarning> {
    struct Hit<'s> {
        id: Option<String>,
        source: Option<EnginesSource<'s>>,
        sorted_json: String,
    }

    fn package_id(name: Option<&str>, version: Option<&str>) -> Option<String> {
        match (
            name.filter(|n| !n.is_empty()),
            version.filter(|v| !v.is_empty()),
        ) {
            (Some(name), Some(version)) => Some(format!("{name}@{version}")),
            _ => None,
        }
    }

    fn lock_id(loc: &str, entry: &LockfilePackage<'_>) -> Option<String> {
        let folder = name_from_folder(loc);
        package_id(
            entry.name.as_deref().or(folder.as_deref()),
            entry.version.as_deref(),
        )
    }
    let sorted = |engines: Option<&EnginesField<'_>>| {
        engines
            .and_then(|e| serde_json::to_string(e).ok())
            .unwrap_or_default()
    };

    let mut hits: Vec<Hit<'_>> = Vec::new();
    let mut skips_omitted: Option<bool> = None;
    let mut is_omitted = |loc: &str| {
        scan.omission.exempts_from_engine_checks(loc)
            && *skips_omitted.get_or_insert_with(|| config.skips_omitted_engine_checks())
    };

    let root = &scan.manifests.root;
    let root_hit = || Hit {
        id: package_id(root.name.as_deref(), root.version.as_deref()),
        source: scan
            .cwd
            .map(|cwd| EnginesSource::File(cwd.join("package.json"))),
        sorted_json: sorted(root.engines.as_ref()),
    };
    if !scan.root_has_dev_engines
        && matches!(
            engine_eval.check(root.engines.as_ref()),
            EngineCheck::Mismatch(_)
        )
    {
        hits.push(root_hit());
    }

    let link_targets: BTreeSet<String> = scan
        .packages
        .values()
        .filter(|entry| entry.link)
        .filter_map(|entry| entry.resolved.as_deref().map(normalize_relpath))
        .collect();
    for loc in scan.order {
        let loc = loc.as_ref();
        let Some(entry) = scan.packages.get(loc) else {
            continue;
        };
        if loc.is_empty()
            || entry.link
            || entry.optional
            || scan.shrinkwraps.skips_host_checks(loc)
        {
            continue;
        }
        let disk_manifest;
        let manifest = if scan.workspace_paths.contains(loc) {
            scan.manifests.workspaces.get(loc)
        } else if link_targets.contains(loc) && !is_inside_node_modules(loc) {
            disk_manifest = scan.cwd.and_then(|cwd| {
                let path = cwd.join(loc).join("package.json");
                let raw = fs::read_to_string(&path).ok()?;
                Manifest::parse_with_path(&raw, &path)
                    .ok()
                    .map(Manifest::into_owned)
            });
            disk_manifest.as_ref()
        } else {
            None
        };
        let hit = match manifest {
            Some(m) => matches!(
                engine_eval.check(m.engines.as_ref()),
                EngineCheck::Mismatch(_)
            )
            .then(|| Hit {
                id: package_id(m.name.as_deref(), m.version.as_deref()),
                source: scan
                    .cwd
                    .map(|cwd| EnginesSource::File(cwd.join(loc).join("package.json"))),
                sorted_json: sorted(m.engines.as_ref()),
            }),
            None => matches!(
                engine_eval.check(entry.engines.as_ref()),
                EngineCheck::Mismatch(_)
            )
            .then(|| Hit {
                id: lock_id(loc, entry),
                source: Some(EnginesSource::Lock(loc)),
                sorted_json: sorted(entry.engines.as_ref()),
            }),
        };
        if let Some(hit) = hit
            && !is_omitted(loc)
        {
            hits.push(hit);
        }
    }

    for loc in scan.order {
        let loc = loc.as_ref();
        let Some(entry) = scan.packages.get(loc).filter(|e| e.link) else {
            continue;
        };
        let Some((target, target_entry)) = entry.resolved.as_deref().and_then(|resolved| {
            scan.packages
                .get_key_value(normalize_relpath(resolved).as_str())
        }) else {
            continue;
        };
        let engines = if is_project_root(target) {
            root.engines.as_ref()
        } else {
            target_entry.engines.as_ref()
        };
        if target_entry.optional
            || !matches!(engine_eval.check(engines), EngineCheck::Mismatch(_))
            || is_omitted(loc)
        {
            continue;
        }
        if is_project_root(target) {
            hits.push(root_hit());
            continue;
        }
        hits.push(Hit {
            id: lock_id(target.as_ref(), target_entry),
            source: Some(EnginesSource::Lock(target.as_ref())),
            sorted_json: sorted(target_entry.engines.as_ref()),
        });
    }
    if hits.is_empty() {
        return Vec::new();
    }

    let wanted: BTreeSet<&str> = hits
        .iter()
        .filter_map(|hit| match hit.source {
            Some(EnginesSource::Lock(loc)) => Some(loc),
            _ => None,
        })
        .collect();
    let from_lock = scan
        .lockfile_raw
        .map(|raw| crate::engine_warnings::lock_engines_json(raw, &wanted))
        .unwrap_or_default();
    let node = engine_eval.node_version().map(|(raw, _)| raw.to_owned());
    let npm = engine_eval.npm_version().map(|(raw, _)| raw.to_owned());
    hits.into_iter()
        .map(|hit| {
            let ordered = match &hit.source {
                Some(EnginesSource::Lock(loc)) => from_lock.get(*loc).cloned(),
                Some(EnginesSource::File(path)) => fs::read_to_string(path)
                    .ok()
                    .and_then(|raw| crate::engine_warnings::manifest_engines_json(&raw)),
                None => None,
            };
            crate::engine_warnings::EngineWarning {
                id: hit.id,
                required_json: ordered.unwrap_or(hit.sorted_json),
                node: node.clone(),
                npm: npm.clone(),
            }
        })
        .collect()
}

pub(super) enum EngineCheck {
    Pass,
    Mismatch(String),
    Indeterminate(String),
}

pub(super) struct EngineEvaluator<'a> {
    pub(super) config: &'a NpmConfig,
    pub(super) node_version: Option<Option<(String, Option<npm_semver::Version>)>>,
    pub(super) npm_version: Option<Option<(String, Option<npm_semver::Version>)>>,
    node_cache: BTreeMap<String, Option<bool>>,
    npm_cache: BTreeMap<String, Option<bool>>,
}

impl<'a> EngineEvaluator<'a> {
    pub(super) fn new(config: &'a NpmConfig) -> Self {
        Self {
            config,
            node_version: None,
            npm_version: None,
            node_cache: BTreeMap::new(),
            npm_cache: BTreeMap::new(),
        }
    }

    pub(super) fn node_version(&mut self) -> Option<(&str, Option<&npm_semver::Version>)> {
        let slot = self.node_version.get_or_insert_with(|| {
            self.config.resolve_node_version().map(|raw| {
                let parsed = npm_semver::Version::parse(&raw);
                (raw, parsed)
            })
        });
        slot.as_ref()
            .map(|(raw, parsed)| (raw.as_str(), parsed.as_ref()))
    }

    pub(super) fn npm_version(&mut self) -> Option<(&str, Option<&npm_semver::Version>)> {
        let slot = self.npm_version.get_or_insert_with(|| {
            self.config.npm_version.as_ref().map(|raw| {
                let parsed = npm_semver::Version::parse(raw);
                (raw.clone(), parsed)
            })
        });
        slot.as_ref()
            .map(|(raw, parsed)| (raw.as_str(), parsed.as_ref()))
    }

    pub(super) fn check(&mut self, engines: Option<&EnginesField<'_>>) -> EngineCheck {
        let Some(engines) = engines else {
            return EngineCheck::Pass;
        };
        match engines {
            EnginesField::Map(map) => {
                if let Some(range) = map.get("node").map(Cow::as_ref).filter(|s| !s.is_empty()) {
                    match self.check_node_range(range) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                if let Some(range) = map.get("npm").map(Cow::as_ref).filter(|s| !s.is_empty()) {
                    match self.check_npm_range(range) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                EngineCheck::Pass
            }
            EnginesField::List(_) => EngineCheck::Pass,
            EnginesField::Raw(serde_json::Value::Object(map)) => {
                if let Some(val) = map.get("node") {
                    match self.check_raw_constraint("node", val) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                if let Some(val) = map.get("npm") {
                    match self.check_raw_constraint("npm", val) {
                        EngineCheck::Pass => {}
                        other => return other,
                    }
                }
                EngineCheck::Pass
            }
            EnginesField::Raw(_) => EngineCheck::Pass,
        }
    }

    fn check_raw_constraint(
        &mut self,
        engine: &'static str,
        val: &serde_json::Value,
    ) -> EngineCheck {
        if !is_js_truthy(val) {
            return EngineCheck::Pass;
        }
        if let Some(range) = val.as_str() {
            return if engine == "node" {
                self.check_node_range(range)
            } else {
                self.check_npm_range(range)
            };
        }
        let current = if engine == "node" {
            self.node_version().map(|(raw, _)| raw.to_owned())
        } else {
            self.npm_version().map(|(raw, _)| raw.to_owned())
        };
        match current {
            Some(cur) => EngineCheck::Mismatch(format!(
                "active {engine} `{cur}` does not satisfy non-string `engines.{engine}` `{val}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "active {engine} version is unknown for `engines.{engine}`"
            )),
        }
    }

    fn check_node_range(&mut self, range: &str) -> EngineCheck {
        let Some((raw_ver, parsed_ver)) = self
            .node_version()
            .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned()))
        else {
            return EngineCheck::Indeterminate(format!(
                "active node version is unknown for `engines.node` (`{range}`)"
            ));
        };
        let Some(ver) = parsed_ver else {
            return EngineCheck::Indeterminate(format!(
                "active node version `{raw_ver}` is outside the supported semver subset"
            ));
        };
        let satisfied = if let Some(&cached) = self.node_cache.get(range) {
            cached
        } else {
            let res = npm_semver::Range::satisfies_include_prerelease_portable(&ver, range);
            self.node_cache.insert(range.to_owned(), res);
            res
        };
        match satisfied {
            Some(true) => EngineCheck::Pass,
            Some(false) => EngineCheck::Mismatch(format!(
                "active node `{raw_ver}` does not satisfy `engines.node` `{range}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "`engines.node` range `{range}` is outside the supported semver subset"
            )),
        }
    }

    fn check_npm_range(&mut self, range: &str) -> EngineCheck {
        let Some((raw_ver, parsed_ver)) = self
            .npm_version()
            .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned()))
        else {
            return EngineCheck::Indeterminate(format!(
                "active npm version is unknown for `engines.npm` (`{range}`)"
            ));
        };
        let Some(ver) = parsed_ver else {
            return EngineCheck::Indeterminate(format!(
                "active npm version `{raw_ver}` is outside the supported semver subset"
            ));
        };
        let satisfied = if let Some(&cached) = self.npm_cache.get(range) {
            cached
        } else {
            let res = npm_semver::Range::satisfies_include_prerelease_portable(&ver, range);
            self.npm_cache.insert(range.to_owned(), res);
            res
        };
        match satisfied {
            Some(true) => EngineCheck::Pass,
            Some(false) => EngineCheck::Mismatch(format!(
                "active npm `{raw_ver}` does not satisfy `engines.npm` `{range}`"
            )),
            None => EngineCheck::Indeterminate(format!(
                "`engines.npm` range `{range}` is outside the supported semver subset"
            )),
        }
    }
}
