use std::{
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::fs::{AtFlags, CWD, StatxFlags, statx, syncfs};

pub(in crate::store) fn boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_owned())
}

pub(in crate::store) fn created_at(path: &Path) -> Option<SystemTime> {
    let found = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::BTIME).ok()?;
    if !StatxFlags::from_bits_retain(found.stx_mask).contains(StatxFlags::BTIME) {
        return None;
    }
    let since = Duration::new(
        u64::try_from(found.stx_btime.tv_sec).ok()?,
        found.stx_btime.tv_nsec,
    );
    UNIX_EPOCH.checked_add(since)
}

pub(in crate::store) fn sync_filesystem_of(dir: &Path) -> io::Result<()> {
    syncfs(fs::File::open(dir)?).map_err(io::Error::from)
}
