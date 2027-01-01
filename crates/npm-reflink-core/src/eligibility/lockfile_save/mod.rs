use serde_json::value::RawValue;

use super::*;
use crate::extraneous::SavedHeader;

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
    is_final_tree: bool,
) -> Result<(), IneligibleReason> {
    for (loc, entry) in packages {
        if loc.is_empty() || !entry.extraneous {
            continue;
        }
        let detail = if strategy == InstallStrategy::Linked && !is_final_tree {
            "this npm lists it in the Hidden Lockfile of a `linked` install without installing it"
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

pub(super) enum OutdatedFormat {
    Corrected(SavedHeader),
    LeftToNpm(String),
}

pub(super) fn outdated_format(
    lockfile: &Lockfile<'_>,
    version: u32,
    configured: Option<&str>,
    packages: &BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
    pruned: &BTreeSet<&str>,
) -> Option<OutdatedFormat> {
    let saved = match configured {
        Some(text) => match text.parse::<u32>().ok()? {
            saved if saved == version || saved == 3 => saved,
            _ => {
                return Some(OutdatedFormat::LeftToNpm(format!(
                    "converts the lockfile to `lockfile-version={text}`"
                )));
            }
        },
        None => version,
    };
    let LockfileFormat {
        requires,
        legacy_dependencies: legacy,
        ..
    } = lockfile.format;
    let lists_legacy = saved < 3
        && packages
            .keys()
            .any(|loc| !pruned.contains(loc.as_ref()) && loc.starts_with("node_modules/"));
    if lists_legacy && legacy != LegacyDependencies::Listed {
        return Some(OutdatedFormat::LeftToNpm(
            "rebuilds the legacy `dependencies` of a v2 lockfile".to_owned(),
        ));
    }
    let is_emptied_by_prune =
        saved < 3 && legacy == LegacyDependencies::Listed && !pruned.is_empty();
    let has_leftovers =
        !lists_legacy && legacy != LegacyDependencies::Absent && !is_emptied_by_prune;
    (saved != version || !requires || has_leftovers).then_some(OutdatedFormat::Corrected(
        SavedHeader {
            version: saved,
            lists_legacy,
        },
    ))
}

pub(super) struct SaveInputs<'s> {
    pub(super) raw: Option<&'s str>,
    pub(super) version: Option<&'s str>,
    pub(super) cwd: Option<&'s Path>,
    pub(super) manifests: &'s ProjectManifests<'s>,
    pub(super) needs_format: bool,
    pub(super) recomputes: bool,
    pub(super) lockfile_version: u32,
    pub(super) outdated_format: Option<&'s OutdatedFormat>,
    pub(super) entry_edits: &'s BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    pub(super) unmodeled: &'s BTreeSet<String>,
}

impl SaveInputs<'_> {
    fn converted(&self) -> Option<(u32, u32)> {
        match self.outdated_format {
            Some(OutdatedFormat::Corrected(header)) if header.version != self.lockfile_version => {
                Some((self.lockfile_version, header.version))
            }
            _ => None,
        }
    }

    fn saved_header(&self) -> Option<SavedHeader> {
        match self.outdated_format {
            Some(OutdatedFormat::Corrected(header)) => Some(*header),
            _ => self.needs_format.then_some(SavedHeader {
                version: self.lockfile_version,
                lists_legacy: self.lockfile_version < 3,
            }),
        }
    }

    fn left_to_npm(&self) -> Option<&str> {
        match self.outdated_format {
            Some(OutdatedFormat::LeftToNpm(why)) => Some(why),
            _ => None,
        }
    }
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
    let header = inputs.saved_header();
    let needs_format = header.is_some();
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
        LockfileSaveReason::FormatMismatch
        | LockfileSaveReason::Recomputed
        | LockfileSaveReason::ResolvedHere => IneligibleReason::LockfileFormatMismatch { detail },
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
        LockfileSaveReason::Recomputed if inputs.recomputes => {
            "saves `package-lock.json` with recomputed fields"
        }
        LockfileSaveReason::Recomputed | LockfileSaveReason::ResolvedHere => {
            "saves `package-lock.json`"
        }
    };
    let rewrite = || -> Option<(String, String)> {
        let raw = inputs.raw?;
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let version = match inputs.version {
            Some(version) => Some(serde_json::Value::from(version)),
            None if !raw.contains("null") => None,
            None => match serde_json::from_str::<BTreeMap<String, &RawValue>>(raw) {
                Ok(lock) => lock
                    .get("version")
                    .and_then(|raw| serde_json::from_str(raw.get()).ok()),
                Err(err) => {
                    return Some((
                        String::new(),
                        format!("the lockfile could not be parsed: {err}"),
                    ));
                }
            },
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
        if let Some(why) = crate::extraneous::root_header_rewrite(version.as_ref(), &root_pkg) {
            return Some((String::new(), why));
        }
        None
    };
    if effective.save != Some(false) {
        if let Some(why) = inputs.left_to_npm() {
            sink.report(make_reason(format!(
                "`npm install` {action_desc} and {why}"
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
    let converted = inputs.converted();

    let noop = if need_noop {
        match crate::extraneous::edit_lockfile_entries(
            raw,
            pruned,
            always_bin_edits,
            entry_edits,
            packages,
            root_format,
            header,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                converted,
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
            header,
        ) {
            Ok(contents) => Some(Box::new(LockfileSave {
                file: "package-lock.json".to_owned(),
                contents,
                converted,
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
    let (Some(raw), Some(true), None) = (inputs.raw, effective.save, inputs.left_to_npm()) else {
        return;
    };
    if recomputed.bundle_walk.is_some() && saves.noop.is_none() && saves.fresh.is_none() {
        saves.noop = Some(Box::new(LockfileSave::of_recomputed()));
        saves.fresh.clone_from(&saves.noop);
        return;
    }
    let format = &inputs.manifests.root_format;
    let rewrite = |save: Option<&LockfileSave>| {
        let base = save.map_or(raw, |save| save.contents.as_str());
        let contents = recomputed.rewrite_lockfile(base, format).ok()?;
        Some(Box::new(LockfileSave {
            file: "package-lock.json".to_owned(),
            contents,
            converted: save.and_then(|save| save.converted),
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
        format: lockfile.format,
    }
}

mod top_entries;
pub(super) use top_entries::*;
