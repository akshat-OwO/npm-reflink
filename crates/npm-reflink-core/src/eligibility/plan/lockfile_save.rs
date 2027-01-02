use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::Plan;
use crate::{
    eligibility::RecomputedFields,
    hidden_lockfile::{SW_KEY_ORDER, SourceOrder, stringify_nice_like},
    json_format::JsonFormat,
    lockfile::ProjectManifests,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LockfileSaveReason {
    ExtraneousPrune,
    NormalizedBin,
    TopEntry,
    Recomputed,
    ResolvedHere,
    #[default]
    FormatMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockfileSave {
    pub file: String,
    pub contents: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted: Option<(u32, u32)>,
    #[serde(skip)]
    pub(crate) reason: LockfileSaveReason,
}

impl LockfileSave {
    pub(in crate::eligibility) fn of_recomputed() -> Self {
        Self {
            file: "package-lock.json".to_owned(),
            contents: String::new(),
            converted: None,
            reason: LockfileSaveReason::Recomputed,
        }
    }

    pub(in crate::eligibility) fn of_resolved(contents: String) -> Self {
        Self {
            contents,
            reason: LockfileSaveReason::ResolvedHere,
            ..Self::of_recomputed()
        }
    }

    pub(in crate::eligibility) fn saving(self, contents: String, planned: &str) -> Option<Self> {
        let is_on_disk = self.reason != LockfileSaveReason::ResolvedHere && contents == planned;
        (!is_on_disk).then_some(Self { contents, ..self })
    }
}

impl Plan {
    pub fn lockfile_format<'m>(&self, manifests: &'m ProjectManifests<'_>) -> Cow<'m, JsonFormat> {
        if self.format_package_lock {
            Cow::Borrowed(&manifests.root_format)
        } else {
            Cow::Owned(JsonFormat::compact())
        }
    }

    pub fn in_place_lockfile_save(
        &self,
        lockfile_raw: &str,
        materialized: &BTreeSet<&str>,
        format: &JsonFormat,
    ) -> Result<Option<LockfileSave>, String> {
        let gyp = RecomputedFields {
            gyp: self.recomputed.gyp.clone(),
            ..RecomputedFields::default()
        };
        let save = self.in_place_bin_save(lockfile_raw, materialized, format)?;
        if gyp.is_empty() || !self.saves_lockfile {
            return Ok(save);
        }
        let base = save
            .as_ref()
            .map_or(lockfile_raw, |save| save.contents.as_str());
        Ok(Some(LockfileSave {
            contents: gyp.rewrite_lockfile(base, format)?,
            ..save.unwrap_or_else(LockfileSave::of_recomputed)
        }))
    }

    pub fn write_lockfile_saves(&mut self, lockfile_raw: &str, format: &JsonFormat) {
        let unwritten = &mut self.noop_lockfile_save;
        if let Some(save) = unwritten.take_if(|save| save.contents.is_empty()) {
            self.noop_lockfile_save = self
                .recomputed
                .rewrite_lockfile(lockfile_raw, format)
                .ok()
                .and_then(|contents| save.saving(contents, lockfile_raw))
                .map(Box::new);
            self.lockfile_save.clone_from(&self.noop_lockfile_save);
        }
    }

    pub(crate) fn save_gyp_packages(
        &mut self,
        gyp: &BTreeSet<String>,
        lockfile_raw: &str,
        format: &JsonFormat,
    ) -> Result<(), String> {
        let gyp = RecomputedFields {
            gyp: gyp.clone(),
            ..RecomputedFields::default()
        };
        if self.saves_lockfile && !gyp.is_empty() {
            let mut save = self
                .lockfile_save
                .take()
                .unwrap_or_else(|| Box::new(LockfileSave::of_recomputed()));
            let base = if save.contents.is_empty() {
                lockfile_raw
            } else {
                save.contents.as_str()
            };
            save.contents = gyp.rewrite_lockfile(base, format)?;
            self.lockfile_save = Some(save);
        }
        self.recomputed.gyp = gyp.gyp;
        Ok(())
    }

    fn in_place_bin_save(
        &self,
        lockfile_raw: &str,
        materialized: &BTreeSet<&str>,
        format: &JsonFormat,
    ) -> Result<Option<LockfileSave>, String> {
        let edits: BTreeMap<String, Option<BTreeMap<String, String>>> = self
            .materialize_bin_edits
            .iter()
            .filter(|(loc, _)| materialized.contains(loc.as_str()))
            .map(|(loc, edit)| (loc.clone(), edit.clone()))
            .collect();
        let noop = self.noop_lockfile_save.as_deref();
        if edits.is_empty() {
            return Ok(noop.cloned());
        }
        let Some(fresh) = self.lockfile_save.as_deref() else {
            return Err("a `bin` edit without a lockfile save".to_owned());
        };
        let base = noop.map_or(lockfile_raw, |save| save.contents.as_str());
        let base = base.strip_prefix('\u{feff}').unwrap_or(base);
        let contents = if format.is_compact() {
            edit_compact_lockfile_bins(base, &edits, format)?
        } else {
            crate::extraneous::edit_lockfile_bins(base, &edits, format.newline())?
        };
        Ok(Some(LockfileSave {
            file: fresh.file.clone(),
            contents,
            converted: fresh.converted,
            reason: fresh.reason,
        }))
    }

    pub(crate) fn save_with_bundles(
        &mut self,
        lockfile_raw: &str,
        format: &JsonFormat,
    ) -> Result<(), String> {
        if self.saves_lockfile && self.is_resolved_here() {
            let contents = self.recomputed.rewrite_lockfile(lockfile_raw, format)?;
            self.lockfile_save = Some(Box::new(LockfileSave::of_resolved(contents)));
            self.noop_lockfile_save.clone_from(&self.lockfile_save);
        }
        Ok(())
    }

    pub(in crate::eligibility) fn save_planned(&mut self, lockfile_raw: &str) {
        self.noop_lockfile_save = self
            .noop_lockfile_save
            .take()
            .and_then(|save| save.saving(lockfile_raw.to_owned(), lockfile_raw))
            .map(Box::new);
        self.lockfile_save.clone_from(&self.noop_lockfile_save);
    }
}

fn edit_compact_lockfile_bins(
    base: &str,
    edits: &BTreeMap<String, Option<BTreeMap<String, String>>>,
    format: &JsonFormat,
) -> Result<String, String> {
    let mut value: Value = serde_json::from_str(base)
        .map_err(|err| format!("failed to parse lockfile JSON for bin edits: {err}"))?;
    let packages = value
        .get_mut("packages")
        .and_then(Value::as_object_mut)
        .ok_or("the lockfile `packages` is not an object")?;
    for (loc, replacement) in edits {
        let entry = packages
            .get_mut(loc)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("lockfile entry `{loc}` is not an object"))?;
        if !entry.contains_key("bin") {
            return Err(format!(
                "lockfile entry `{loc}` has no `bin` field to update"
            ));
        }
        if let Some(bins) = replacement.as_ref().filter(|m| !m.is_empty()) {
            let map: Map<String, Value> = bins
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            entry.insert("bin".to_owned(), Value::Object(map));
        } else {
            entry.remove("bin");
        }
    }
    stringify_nice_like(SourceOrder::of(base), &value, SW_KEY_ORDER, format)
        .map_err(|err| err.to_string())
}
