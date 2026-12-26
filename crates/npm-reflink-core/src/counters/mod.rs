use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub const COUNTERS_ENV: &str = "NPM_REFLINK_COUNTERS";
pub const COUNTERS_PREFIX: &str = "[npm-reflink] counters ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Counter {
    FsLstat = 0,
    FsStat = 1,
    FsReaddir = 2,
    StoreLookup = 3,
    StoreHit = 4,
    KeptPkgCheck = 5,
    PkgClonefile = 6,
    PkgReflink = 7,
    PkgHardlink = 8,
    PkgCopy = 9,
    FileReflink = 10,
    FileHardlink = 11,
    FileCopy = 12,
    SpawnCheckEntries = 13,
    SpawnReapTrash = 14,
    SpawnNodeVersion = 15,
    LifecycleScriptsRan = 16,
    NativeFetchTarballs = 17,
    NativeFetchFallback = 18,
    Stage4Resolve = 19,
    Stage4Hit = 20,
}

const COUNTER_COUNT: usize = 21;

static ENABLED: AtomicBool = AtomicBool::new(false);
static VALUES: [AtomicU64; COUNTER_COUNT] = [const { AtomicU64::new(0) }; COUNTER_COUNT];

pub fn init_from_env() -> bool {
    let enabled = std::env::var_os(COUNTERS_ENV).is_some_and(|v| v == "1");
    ENABLED.store(enabled, Ordering::Relaxed);
    enabled
}

#[inline(always)]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn reset() {
    for value in &VALUES {
        value.store(0, Ordering::Relaxed);
    }
}

#[inline(always)]
pub fn inc(counter: Counter) {
    if ENABLED.load(Ordering::Relaxed) {
        add_slow(counter, 1);
    }
}

#[inline(always)]
pub fn add(counter: Counter, delta: u64) {
    if ENABLED.load(Ordering::Relaxed) {
        add_slow(counter, delta);
    }
}

#[cold]
#[inline(never)]
fn add_slow(counter: Counter, delta: u64) {
    VALUES[counter as usize].fetch_add(delta, Ordering::Relaxed);
}

pub fn get(counter: Counter) -> u64 {
    VALUES[counter as usize].load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountersSnapshot {
    pub fs_lstat: u64,
    pub fs_stat: u64,
    pub fs_readdir: u64,
    pub store_lookup: u64,
    pub store_hit: u64,
    pub kept_pkg_check: u64,
    pub pkg_clonefile: u64,
    pub pkg_reflink: u64,
    pub pkg_hardlink: u64,
    pub pkg_copy: u64,
    pub file_reflink: u64,
    pub file_hardlink: u64,
    pub file_copy: u64,
    pub spawn_check_entries: u64,
    pub spawn_reap_trash: u64,
    pub spawn_node_version: u64,
    pub lifecycle_scripts_ran: u64,
    pub native_fetch_tarballs: u64,
    pub native_fetch_fallback: u64,
    pub stage4_resolve: u64,
    pub stage4_hit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CountersReport<'a> {
    source: &'a str,
    #[serde(flatten)]
    counts: CountersSnapshot,
}

pub fn snapshot() -> CountersSnapshot {
    CountersSnapshot {
        fs_lstat: get(Counter::FsLstat),
        fs_stat: get(Counter::FsStat),
        fs_readdir: get(Counter::FsReaddir),
        store_lookup: get(Counter::StoreLookup),
        store_hit: get(Counter::StoreHit),
        kept_pkg_check: get(Counter::KeptPkgCheck),
        pkg_clonefile: get(Counter::PkgClonefile),
        pkg_reflink: get(Counter::PkgReflink),
        pkg_hardlink: get(Counter::PkgHardlink),
        pkg_copy: get(Counter::PkgCopy),
        file_reflink: get(Counter::FileReflink),
        file_hardlink: get(Counter::FileHardlink),
        file_copy: get(Counter::FileCopy),
        spawn_check_entries: get(Counter::SpawnCheckEntries),
        spawn_reap_trash: get(Counter::SpawnReapTrash),
        spawn_node_version: get(Counter::SpawnNodeVersion),
        lifecycle_scripts_ran: get(Counter::LifecycleScriptsRan),
        native_fetch_tarballs: get(Counter::NativeFetchTarballs),
        native_fetch_fallback: get(Counter::NativeFetchFallback),
        stage4_resolve: get(Counter::Stage4Resolve),
        stage4_hit: get(Counter::Stage4Hit),
    }
}

pub fn format_line(source: &str) -> Option<String> {
    if !is_enabled() {
        return None;
    }
    let report = CountersReport {
        source,
        counts: snapshot(),
    };
    let json = serde_json::to_string(&report).ok()?;
    Some(format!("{COUNTERS_PREFIX}{json}"))
}
