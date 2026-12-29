use std::{collections::BTreeMap, process::ExitCode};

use npm_reflink_core::{
    counters::{self, Counter},
    fast_path::{DeferredTrash, SYNC_DELETE_ENV},
    store::Store,
};

use crate::{cli::ReapTrashArgs, detached::detached_command, stdio::errln};

pub(crate) fn run_reap_trash_cmd(args: ReapTrashArgs) -> ExitCode {
    let store = Store::new(&args.store_dir);
    let mut failed = false;
    for entry in &args.entries {
        if let Err(err) = store.remove_trash_entry(entry) {
            errln!(
                "npm-reflink reap-trash: failed to remove `{}`: {err}",
                entry.to_string_lossy()
            );
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

pub(crate) fn is_sync_delete_enabled_in(env: &BTreeMap<String, String>) -> bool {
    env.get(SYNC_DELETE_ENV).is_some_and(|value| is_on(value))
}

pub(crate) fn is_sync_delete_enabled() -> bool {
    std::env::var(SYNC_DELETE_ENV).is_ok_and(|value| is_on(&value))
}

fn is_on(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}

pub(crate) fn spawn_or_reap_trash(trash: &DeferredTrash) {
    if trash.entries.is_empty() {
        return;
    }
    counters::inc(Counter::SpawnReapTrash);
    let spawned = detached_command("reap-trash", &trash.store_root)
        .and_then(|mut cmd| cmd.arg("--").args(&trash.entries).spawn());
    if spawned.is_err() {
        let store = Store::new(&trash.store_root);
        for entry in &trash.entries {
            let _ = store.remove_trash_entry(entry);
        }
    }
}
