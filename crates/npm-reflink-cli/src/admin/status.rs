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

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        time::{Duration, UNIX_EPOCH},
    };

    use npm_reflink_core::store::{EntryKind, Integrity, Store};
    use tempfile::TempDir;

    use super::{gather, render};
    use crate::admin::AdminEnv;

    fn env(home: &std::path::Path, vars: &[(&str, String)]) -> AdminEnv {
        AdminEnv::for_test(
            vars.iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
            home,
            home,
            false,
        )
    }

    #[test]
    fn renders_store_usage_and_active_hook() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let store_dir = home.join("store");
        let store = Store::new(&store_dir);
        for (seed, name, when) in [
            (1u8, "left-pad", 1_790_000_000u64),
            (2, "react", 1_795_000_000),
        ] {
            let entry = store
                .ingest_with(&Integrity::from_sha512_bytes([seed; 64]), |dst| {
                    fs::create_dir(dst)?;
                    fs::write(
                        dst.join("package.json"),
                        format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
                    )?;
                    fs::write(dst.join("index.js"), vec![b'x'; 2048])
                })
                .unwrap();
            fs::File::open(entry.path())
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(when))
                .unwrap();
        }
        let hook = crate::hook::ensure_hook_file(home, None).unwrap();
        let env = env(
            home,
            &[
                ("NPM_REFLINK_DIR", store_dir.display().to_string()),
                (
                    "NODE_OPTIONS",
                    format!("--inspect --require={}", hook.display()),
                ),
            ],
        );

        let rendered = render(&env, &gather(&env).unwrap());
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines[0], "Store:    ~/store");
        assert_eq!(lines[1], "Entries:  2");
        assert!(
            lines[2].starts_with("Size:     4.1 KiB logical"),
            "{}",
            lines[2]
        );
        if cfg!(unix) {
            assert!(lines[2].contains(" on disk"));
        }
        assert_eq!(
            lines[3],
            "Oldest:   left-pad@1.0.0 (sha512-AQEBAQEBAQEB…), last used 2026-09-21 14:13 UTC"
        );
        assert_eq!(
            lines[4],
            "Newest:   react@1.0.0 (sha512-AgICAgICAgIC…), last used 2026-11-18 11:06 UTC"
        );
        assert_eq!(
            lines[5],
            "Hook:     active (NODE_OPTIONS loads ~/.npm-reflink/hook.cjs)"
        );

        // Entries an older release left in the legacy directory.
        fs::rename(
            store.entries_dir(),
            store.legacy_entries_dir_of(EntryKind::ReadOnly),
        )
        .unwrap();
        let rendered = render(&env, &gather(&env).unwrap());
        assert_eq!(
            rendered.lines().nth(1),
            Some("Entries:  2 (2 from an older release, removed by `gc` once unused)")
        );
    }

    #[test]
    fn reports_missing_store_and_inactive_hook() {
        let tmp = TempDir::new().unwrap();
        let env = env(tmp.path(), &[("NPM_REFLINK", "0".to_owned())]);
        assert_eq!(
            render(&env, &gather(&env).unwrap()),
            "Store:    ~/.npm-reflink\n\
             Entries:  0 (the store is created on the first install)\n\
             Hook:     inactive (NODE_OPTIONS does not load the hook; run `npm-reflink enable`)\n"
        );
    }
}
