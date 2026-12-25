use std::fmt::Write as _;

use npm_reflink_core::{
    cacache::CACACHE_DIR_NAME,
    maintenance::{
        EntryProvenance, EntryStatus, RepairAction, VerifyOptions, VerifyReport, verify_store,
    },
    store::{Store, ensure_sandbox_store_allowed},
};

use super::{AdminEnv, AdminError, doctor};
use crate::{
    entry_check::{start_checks, start_unattended_checks},
    stdio::errln,
};

const MOST_LISTED_WITHOUT_DAMAGE: usize = 10;

pub fn run(env: &AdminEnv, repair: bool, json: bool) -> Result<(String, bool), AdminError> {
    let root = env.store_root();
    ensure_sandbox_store_allowed(&root).map_err(AdminError::from_sandbox)?;
    let npm = doctor::find_npm(env);
    let cacache = doctor::npm_cache_dir(env, npm.as_ref()).join(CACACHE_DIR_NAME);
    let store = Store::new(&root);
    let verified = verify_store(
        &store,
        &VerifyOptions {
            repair,
            cacache_dirs: vec![cacache],
            on_wait: || errln!("npm-reflink verify: waiting for an install to finish"),
        },
    );
    if verified.as_ref().is_ok_and(|report| report.rebuilt > 0) {
        start_checks(&store);
    } else {
        start_unattended_checks(&store);
    }
    let report = verified.map_err(|source| AdminError::Store {
        root: root.clone(),
        source,
    })?;
    let failed = report.has_failed();
    let out = if json {
        render_json(&root, &report)
    } else {
        render_text(env, &root, repair, &report)
    };
    Ok((out, failed))
}

fn render_json(root: &std::path::Path, report: &VerifyReport) -> String {
    let mut payload = serde_json::to_value(report).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("store".to_owned(), serde_json::json!(root));
    }
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
    format!("{text}\n")
}

fn render_text(
    env: &AdminEnv,
    root: &std::path::Path,
    repair: bool,
    report: &VerifyReport,
) -> String {
    let mut out = String::new();
    let store = env.display(root);
    if !report.store_exists {
        let _ = writeln!(out, "Store: {store} (not created yet). Checked 0 entries.");
        return out;
    }
    let _ = writeln!(out, "Store: {store}");
    let mut without_damage = 0;
    for entry in &report.entries {
        let label = entry.package.as_deref().unwrap_or(&entry.integrity);
        let status = match entry.status {
            EntryStatus::Damaged => "damaged",
            EntryStatus::Unreadable => "unreadable",
            EntryStatus::NoRecord => "no-record",
            EntryStatus::Unverified => "unverified",
            EntryStatus::Verified => {
                if entry.provenance == Some(EntryProvenance::Adopted) {
                    "verified (adopted)"
                } else if entry.mode_restored || entry.mode_differs {
                    "verified"
                } else {
                    continue;
                }
            }
        };
        if !matches!(entry.status, EntryStatus::Damaged | EntryStatus::Unreadable) {
            without_damage += 1;
            if without_damage > MOST_LISTED_WITHOUT_DAMAGE {
                continue;
            }
        }
        let mut notes = Vec::new();
        if let Some(detail) = &entry.detail {
            notes.push(detail.clone());
        }
        if entry.status == EntryStatus::Verified
            && entry.provenance == Some(EntryProvenance::Adopted)
        {
            notes.push("adopted record proves less than an ingested record".to_owned());
        }
        if entry.mode_restored {
            notes.push("mode restored, added execute bits kept".to_owned());
        } else if entry.mode_differs {
            notes.push("mode differs; not damage".to_owned());
        }
        if repair && entry.status == EntryStatus::Damaged && entry.repair.is_none() {
            notes.push("not repaired".to_owned());
        }
        if let Some(action) = entry.repair {
            notes.push(match action {
                RepairAction::Rebuilt => "rebuilt from npm cache".to_owned(),
                RepairAction::Removed => {
                    "removed; the next install will fetch or rebuild it".to_owned()
                }
            });
        }
        if notes.is_empty() {
            let _ = writeln!(out, "  {status:<18} {label} ({})", entry.kind);
        } else {
            let _ = writeln!(
                out,
                "  {status:<18} {label} ({}): {}",
                entry.kind,
                notes.join("; ")
            );
        }
    }
    if without_damage > MOST_LISTED_WITHOUT_DAMAGE {
        let _ = writeln!(
            out,
            "  ... and {} more without damage (`--json` lists all)",
            without_damage - MOST_LISTED_WITHOUT_DAMAGE
        );
    }
    let mut parts = vec![
        format!("{} checked", report.checked),
        format!("{} verified", report.verified),
    ];
    if report.adopted > 0 {
        parts.push(format!("{} adopted", report.adopted));
    }
    if report.unverified > 0 {
        parts.push(format!("{} unverified", report.unverified));
    }
    if report.no_record > 0 {
        parts.push(format!("{} without a record", report.no_record));
    }
    parts.push(format!("{} damaged", report.damaged));
    if report.unreadable > 0 {
        parts.push(format!("{} unreadable", report.unreadable));
    }
    let _ = writeln!(out, "{}.", parts.join(", "));
    if report.adopted > 0 {
        out.push_str(
            "Adopted entries were recorded as found without a tarball, so they prove less.\n",
        );
    }
    if report.new_records_unfiled {
        out.push_str(
            "Some new records in v2/new-records were not filed because a background Entry Check is running.\n",
        );
    }
    if repair && report.damaged > 0 {
        let _ = writeln!(
            out,
            "Repair: {} rebuilt from npm cache, {} removed for the next install.",
            report.rebuilt, report.removed
        );
        if report.builds_dropped {
            out.push_str(
                "Saved builds were dropped because a build made from damaged files has a sound record of its own.\n",
            );
        }
        if !report.unmovable_builds.is_empty() {
            out.push_str(
                "Damage was left because these saved builds could not be moved away. Check who owns them and the folder above, then run `npm-reflink verify --repair` again:\n",
            );
            for build in &report.unmovable_builds {
                let _ = writeln!(out, "  {}", env.display(build));
            }
        }
    }
    if report.damaged > 0 {
        out.push_str(
            "Existing node_modules directories holding hardlinks to a damaged entry need a reinstall, for example `npm ci`.\n",
        );
    }
    out
}
