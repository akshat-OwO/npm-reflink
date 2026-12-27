use std::sync::{Mutex, PoisonError};

use npm_reflink_core::counters::*;

static TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn disabled_counters_do_not_record_or_format() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    set_enabled(false);
    reset();

    inc(Counter::FsLstat);
    add(Counter::FsStat, 5);
    inc(Counter::PkgHardlink);
    inc(Counter::SpawnCheckEntries);

    assert_eq!(snapshot(), CountersSnapshot::default());
    assert_eq!(format_line("fast-path"), None);
}

#[test]
fn enabled_counters_accumulate_and_format_structured_json() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    set_enabled(true);
    reset();

    inc(Counter::FsLstat);
    inc(Counter::FsLstat);
    add(Counter::FsStat, 3);
    inc(Counter::FsReaddir);
    inc(Counter::StoreLookup);
    inc(Counter::StoreHit);
    inc(Counter::KeptPkgCheck);
    inc(Counter::PkgClonefile);
    inc(Counter::PkgReflink);
    inc(Counter::PkgHardlink);
    inc(Counter::PkgCopy);
    add(Counter::FileReflink, 2);
    add(Counter::FileHardlink, 4);
    add(Counter::FileCopy, 6);
    inc(Counter::SpawnCheckEntries);
    inc(Counter::SpawnReapTrash);
    inc(Counter::SpawnNodeVersion);
    add(Counter::NativeFetchTarballs, 7);
    inc(Counter::NativeFetchFallback);
    add(Counter::Stage4Resolve, 2);
    inc(Counter::Stage4Hit);

    let line = format_line("fast-path").expect("enabled counters should emit a line");
    assert!(line.starts_with(COUNTERS_PREFIX), "line={line}");
    let payload = &line[COUNTERS_PREFIX.len()..];
    let parsed: serde_json::Value = serde_json::from_str(payload).expect("valid JSON");
    assert_eq!(parsed["source"], "fast-path");
    assert_eq!(parsed["fs_lstat"], 2);
    assert_eq!(parsed["fs_stat"], 3);
    assert_eq!(parsed["fs_readdir"], 1);
    assert_eq!(parsed["store_lookup"], 1);
    assert_eq!(parsed["store_hit"], 1);
    assert_eq!(parsed["kept_pkg_check"], 1);
    assert_eq!(parsed["pkg_clonefile"], 1);
    assert_eq!(parsed["pkg_reflink"], 1);
    assert_eq!(parsed["pkg_hardlink"], 1);
    assert_eq!(parsed["pkg_copy"], 1);
    assert_eq!(parsed["file_reflink"], 2);
    assert_eq!(parsed["file_hardlink"], 4);
    assert_eq!(parsed["file_copy"], 6);
    assert_eq!(parsed["spawn_check_entries"], 1);
    assert_eq!(parsed["spawn_reap_trash"], 1);
    assert_eq!(parsed["spawn_node_version"], 1);
    assert_eq!(parsed["native_fetch_tarballs"], 7);
    assert_eq!(parsed["native_fetch_fallback"], 1);
    assert_eq!(parsed["stage4_resolve"], 2);
    assert_eq!(parsed["stage4_hit"], 1);

    set_enabled(false);
    reset();
}
