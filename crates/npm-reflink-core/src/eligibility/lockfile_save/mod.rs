use super::*;

pub(super) fn first_extraneous<'a>(
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Option<&'a str> {
    packages
        .iter()
        .find(|(loc, entry)| !loc.is_empty() && entry.extraneous)
        .map(|(loc, _)| loc.as_ref())
}

pub(super) fn check_kept_extraneous<S: ReasonSink>(
    sink: &mut S,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    strategy: InstallStrategy,
) -> Result<(), IneligibleReason> {
    for (loc, entry) in packages {
        if loc.is_empty() || !entry.extraneous {
            continue;
        }
        let detail = if strategy == InstallStrategy::Linked {
            "this npm lists it in the Hidden Lockfile of a `linked` install without installing it"
        } else if entry.in_bundle {
            "this npm installs it as a bundled dependency"
        } else if entry.link {
            "this npm installs it as a link"
        } else {
            continue;
        };
        sink.report(IneligibleReason::ExtraneousPackage {
            path: loc.to_string(),
            detail: detail.to_owned(),
        })?;
    }
    Ok(())
}

pub(super) struct SaveInputs<'s> {
    pub(super) raw: Option<&'s str>,
    pub(super) lockfile_version: u32,
    pub(super) cwd: Option<&'s Path>,
    pub(super) manifests: &'s ProjectManifests<'s>,
    pub(super) needs_format: bool,
    pub(super) recomputes: bool,
    pub(super) entry_edits: &'s BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    pub(super) unmodeled: &'s BTreeSet<String>,
}

#[derive(Default)]
pub(super) struct LockfileSaves {
    pub(super) fresh: Option<Box<LockfileSave>>,
    pub(super) noop: Option<Box<LockfileSave>>,
}

pub(super) fn saved_lockfile_pair<S: ReasonSink>(
    sink: &mut S,
    inputs: SaveInputs<'_>,
    pruned: &BTreeSet<&str>,
    fresh_bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    always_bin_edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    effective: &EffectiveConfig,
) -> Result<LockfileSaves, IneligibleReason> {
    let needs_format = inputs.needs_format;
    let has_pruned = !pruned.is_empty();
    let has_bin_edits = !fresh_bin_edits.is_empty() || !always_bin_edits.is_empty();
    let entry_edits = inputs.entry_edits;
    let has_entry_edits = !entry_edits.is_empty();
    let save_reason = if has_pruned {
        LockfileSaveReason::ExtraneousPrune
    } else if has_bin_edits {
        LockfileSaveReason::NormalizedBin
    } else if has_entry_edits {
        LockfileSaveReason::TopEntry
    } else if needs_format {
        LockfileSaveReason::FormatMismatch
    } else {
        LockfileSaveReason::Recomputed
    };
    let first = if has_pruned {
        pruned.first().copied().unwrap_or_default().to_owned()
    } else {
        fresh_bin_edits
            .keys()
            .chain(always_bin_edits.keys())
            .chain(entry_edits.keys())
            .next()
            .cloned()
            .unwrap_or_default()
    };
    let make_reason = |detail: String| match save_reason {
        LockfileSaveReason::ExtraneousPrune => IneligibleReason::ExtraneousPackage {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::NormalizedBin => IneligibleReason::UnnormalizedBin {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::TopEntry => IneligibleReason::TopEntryRewrite {
            path: first.clone(),
            detail,
        },
        LockfileSaveReason::FormatMismatch | LockfileSaveReason::Recomputed => {
            IneligibleReason::LockfileFormatMismatch { detail }
        }
    };
    let action_desc = match save_reason {
        LockfileSaveReason::ExtraneousPrune => "saves `package-lock.json` without it",
        LockfileSaveReason::NormalizedBin => "saves `package-lock.json` with normalized `bin`",
        LockfileSaveReason::TopEntry => {
            "saves `package-lock.json` with this entry from `package.json`"
        }
        LockfileSaveReason::FormatMismatch => {
            "re-saves `package-lock.json` in `package.json`'s format"
        }
        LockfileSaveReason::Recomputed => "saves `package-lock.json` with recomputed fields",
    };
    let converts = effective
        .lockfile_version
        .as_deref()
        .is_some_and(|v| v != inputs.lockfile_version.to_string());
    let rewrite = || -> Option<(String, String)> {
        let raw = inputs.raw?;
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let lock: serde_json::Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(err) => {
                return Some((
                    String::new(),
                    format!("the lockfile could not be parsed: {err}"),
                ));
            }
        };
        if let Some(loc) = inputs.unmodeled.first() {
            return Some((
                loc.clone(),
                "npm rewrites this entry from `package.json` when it saves the lockfile, in a \
                 form the Fast-Path doesn't model"
                    .to_owned(),
            ));
        }
        let cwd = inputs.cwd?;
        let read;
        let root_text = match inputs.manifests.raw_text.get("") {
            Some(text) => Some(text.as_str()),
            None => {
                read = fs::read_to_string(cwd.join("package.json")).ok();
                read.as_deref()
            }
        };
        let root_pkg = root_text.and_then(|text| {
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str::<serde_json::Value>(text).ok()
        });
        let Some(root_pkg) = root_pkg else {
            return Some((String::new(), "its `package.json` can't be read".to_owned()));
        };
        if let Some(why) = crate::extraneous::root_header_rewrite(&lock, &root_pkg) {
            return Some((String::new(), why));
        }
        if needs_format || inputs.recomputes {
            if lock.get("requires") != Some(&serde_json::Value::Bool(true)) {
                return Some((
                    String::new(),
                    "npm adds `\"requires\": true` when re-saving the lockfile".to_owned(),
                ));
            }
            if inputs.lockfile_version >= 3 && lock.get("dependencies").is_some() {
                return Some((
                    String::new(),
                    "npm removes legacy `dependencies` from a v3 lockfile on save".to_owned(),
                ));
            }
            if inputs.lockfile_version == 2 {
                let expects_legacy_deps = packages
                    .keys()
                    .any(|k| !pruned.contains(k.as_ref()) && k.starts_with("node_modules/"));
                match lock.get("dependencies") {
                    Some(serde_json::Value::Object(map))
                        if !map.is_empty() && (expects_legacy_deps || !pruned.is_empty()) => {}
                    None if !expects_legacy_deps => {}
                    _ => {
                        return Some((
                            String::new(),
                            "npm rebuilds the legacy `dependencies` tree for a v2 lockfile on save"
                                .to_owned(),
                        ));
                    }
                }
            }
        }
        None
    };
    if effective.save != Some(false) {
        if converts {
            sink.report(make_reason(format!(
                "`npm install` {action_desc} and converts the lockfile to `lockfile-version={}`",
                effective.lockfile_version.as_deref().unwrap_or_default()
            )))?;
            return Ok(LockfileSaves::default());
        }
        if inputs.cwd.is_none() {
            sink.report(make_reason(format!("`npm install` {action_desc}")))?;
            return Ok(LockfileSaves::default());
        }
        if let Some((loc, why)) = rewrite() {
            let shown = if loc.is_empty() {
                "the root"
            } else {
                loc.as_str()
            };
            sink.report(make_reason(format!(
                "`npm install` {action_desc}, and at {shown}: {why}"
            )))?;
            return Ok(LockfileSaves::default());
        }
    }
    let raw = match (effective.save, inputs.raw) {
        (Some(false), _) => return Ok(LockfileSaves::default()),
        (None, _) => {
            sink.report(make_reason(format!(
                "`npm install` may {action_desc}, and `save` is not a boolean"
            )))?;
            return Ok(LockfileSaves::default());
        }
        (Some(true), None) => {
            sink.report(make_reason(format!("`npm install` {action_desc}")))?;
            return Ok(LockfileSaves::default());
        }
        (Some(true), Some(raw)) => raw,
    };

    let need_noop = has_pruned || !always_bin_edits.is_empty() || has_entry_edits || needs_format;
    let need_fresh = has_pruned || !fresh_bin_edits.is_empty() || has_entry_edits || needs_format;
    let root_format = &inputs.manifests.root_format;

    let noop = if need_noop {
        match crate::extraneous::edit_lockfile_entries(
            raw,
            pruned,
            always_bin_edits,
            entry_edits,
            packages,
            root_format,
            !needs_format,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                reason: save_reason,
            })),
            Err(why) => {
                sink.report(make_reason(format!(
                    "`npm install` {action_desc}, and {why}"
                )))?;
                return Ok(LockfileSaves::default());
            }
        }
    } else {
        None
    };

    let fresh = if !need_fresh {
        None
    } else if fresh_bin_edits == always_bin_edits {
        noop.clone()
    } else {
        match crate::extraneous::edit_lockfile_entries(
            raw,
            pruned,
            fresh_bin_edits,
            entry_edits,
            packages,
            root_format,
            !needs_format,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                reason: save_reason,
            })),
            Err(why) => {
                sink.report(make_reason(format!(
                    "`npm install` {action_desc}, and {why}"
                )))?;
                return Ok(LockfileSaves::default());
            }
        }
    };

    Ok(LockfileSaves { fresh, noop })
}

pub(super) fn save_recomputed(
    saves: &mut LockfileSaves,
    inputs: &SaveInputs<'_>,
    recomputed: &RecomputedFields,
    effective: &EffectiveConfig,
) {
    let keeps_version = effective
        .lockfile_version
        .as_deref()
        .is_none_or(|v| v == inputs.lockfile_version.to_string());
    let (Some(raw), Some(true), true) = (inputs.raw, effective.save, keeps_version) else {
        return;
    };
    let format = &inputs.manifests.root_format;
    let rewrite = |save: Option<&LockfileSave>| {
        let base = save.map_or(raw, |save| save.contents.as_str());
        let contents = recomputed.rewrite_lockfile(base, format).ok()?;
        Some(Box::new(LockfileSave {
            file: "package-lock.json".to_owned(),
            contents,
            reason: save.map_or(LockfileSaveReason::Recomputed, |save| save.reason),
        }))
    };
    let noop = rewrite(saves.noop.as_deref());
    let fresh = if saves.fresh == saves.noop {
        noop.clone()
    } else {
        rewrite(saves.fresh.as_deref())
    };
    if noop.is_some() && fresh.is_some() {
        *saves = LockfileSaves { fresh, noop };
    }
}

pub(super) fn without_entries<'a>(
    lockfile: &Lockfile<'a>,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    pruned: &BTreeSet<&str>,
) -> Lockfile<'a> {
    Lockfile {
        name: lockfile.name.clone(),
        version: lockfile.version.clone(),
        lockfile_version: lockfile.lockfile_version,
        packages: Some(
            packages
                .iter()
                .filter(|(loc, _)| !pruned.contains(loc.as_ref()))
                .map(|(loc, entry)| (loc.clone(), entry.clone()))
                .collect(),
        ),
        package_order: lockfile
            .package_order
            .iter()
            .filter(|loc| !pruned.contains(loc.as_ref()))
            .cloned()
            .collect(),
        top_entry_text: lockfile.top_entry_text.clone(),
    }
}

mod top_entries;
pub(super) use top_entries::*;
