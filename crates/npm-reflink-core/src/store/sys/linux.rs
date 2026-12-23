use std::{
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::fs::{AtFlags, CWD, FsWord, StatxFlags, statfs, statvfs, statx, syncfs};

use super::FilesystemKind;

const EXT4: FsWord = 0xEF53;
const XFS: FsWord = 0x5846_5342;
const BTRFS: FsWord = 0x9123_683E;
const TMPFS: FsWord = 0x0102_1994;
const OVERLAY: FsWord = 0x794C_7630;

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

pub(in crate::store) fn filesystem_kind(dir: &Path) -> Option<FilesystemKind> {
    Some(match statfs(dir).ok()?.f_type {
        EXT4 | XFS | BTRFS | TMPFS => FilesystemKind::Local,
        OVERLAY => FilesystemKind::Layered,
        _ => FilesystemKind::Other,
    })
}

pub(in crate::store) fn snapshot_id(file: &Path) -> u64 {
    let is_btrfs = statfs(file).is_ok_and(|found| found.f_type == BTRFS);
    if !is_btrfs {
        return 0;
    }
    statvfs(file).map_or(0, |found| found.f_fsid)
}
