use std::{
    collections::BTreeMap,
    process::{Command as ProcessCommand, ExitCode, Stdio},
};

use npm_reflink_core::{
    fast_path::{DeferredTrash, SYNC_DELETE_ENV},
    store::Store,
};

use crate::{cli::ReapTrashArgs, stdio::errln};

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
    env.get(SYNC_DELETE_ENV)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub(crate) fn spawn_or_reap_trash(trash: &DeferredTrash) {
    if trash.entries.is_empty() {
        return;
    }
    let spawned = std::path::absolute(&trash.store_root).and_then(|store_root| {
        let exe = std::env::current_exe()?;
        let mut cmd = ProcessCommand::new(exe);
        cmd.arg("reap-trash")
            .arg("--store-dir")
            .arg(&store_root)
            .arg("--")
            .args(&trash.entries)
            .current_dir(&store_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        cmd.spawn()
    });
    if spawned.is_err() {
        let store = Store::new(&trash.store_root);
        for entry in &trash.entries {
            let _ = store.remove_trash_entry(entry);
        }
    }
}
