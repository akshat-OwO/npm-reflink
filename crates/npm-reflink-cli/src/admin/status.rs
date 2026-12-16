//! `npm-reflink status`.

use std::{fmt::Write as _, path::PathBuf};

use npm_reflink_core::{
    maintenance::{EntryInfo, StoreUsage, usage},
    store::Store,
};

use super::{AdminEnv, AdminError, format_bytes, format_utc, node_options::HookState};

/// Facts `status` reports.
#[derive(Debug)]
pub struct Status {
    store_root: PathBuf,
    store_exists: bool,
    usage: StoreUsage,
    hook: HookState,
}

/// Collects store usage and hook state.
pub fn gather(env: &AdminEnv) -> Result<Status, AdminError> {
    let store_root = env.store_root();
    let usage = usage(&Store::new(&store_root)).map_err(|source| AdminError::Store {
        root: store_root.clone(),
        source,
    })?;
    Ok(Status {
        store_exists: store_root.is_dir(),
        store_root,
        usage,
        hook: HookState::detect(
            env.var("NODE_OPTIONS"),
            env.var("NPM_REFLINK"),
            &env.hook_path(),
        ),
    })
}

/// Renders `status` output.
pub fn render(env: &AdminEnv, status: &Status) -> String {
    let mut out = String::new();
    let u = &status.usage;
    let _ = writeln!(out, "Store:    {}", env.display(&status.store_root));
    if !status.store_exists {
        out.push_str("Entries:  0 (the store is created on the first install)\n");
    } else {
        let staging = match u.staging_dirs {
            0 => String::new(),
            1 => " (+1 staging dir)".to_owned(),
            n => format!(" (+{n} staging dirs)"),
        };
        let legacy = match u.legacy_entries {
            0 => String::new(),
            n => format!(" ({n} from an older release, removed by `gc` once unused)"),
        };
        let _ = writeln!(out, "Entries:  {}{legacy}{staging}", u.entries);
        let on_disk = u
            .allocated_bytes
            .map_or_else(String::new, |b| format!(", {} on disk", format_bytes(b)));
        let _ = writeln!(
            out,
            "Size:     {} logical{on_disk}",
            format_bytes(u.logical_bytes)
        );
        if let (Some(oldest), Some(newest)) = (&u.oldest, &u.newest) {
            let _ = writeln!(out, "Oldest:   {}", describe_entry(oldest));
            let _ = writeln!(out, "Newest:   {}", describe_entry(newest));
        }
    }
    let hook = env.display(&env.hook_path());
    let _ = writeln!(
        out,
        "Hook:     {}",
        match status.hook {
            HookState::Active => format!("active (NODE_OPTIONS loads {hook})"),
            HookState::OptedOut => "inactive (NPM_REFLINK=0 is set)".to_owned(),
            HookState::FileMissing => {
                format!("inactive ({hook} is missing; run `npm-reflink enable`)")
            }
            HookState::NotLoaded => {
                "inactive (NODE_OPTIONS does not load the hook; run `npm-reflink enable`)"
                    .to_owned()
            }
        }
    );
    out
}

fn describe_entry(entry: &EntryInfo) -> String {
    let sri = entry.integrity.to_sri();
    let short = sri.get(..19).unwrap_or(&sri);
    let id = entry.package_id().unwrap_or_else(|| "?".to_owned());
    format!("{id} ({short}…), last used {}", format_utc(entry.last_used))
}
