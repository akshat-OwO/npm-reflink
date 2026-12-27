use std::{
    fs,
    io::{self, Read as _},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::fs::{AtFlags, CWD, FsWord, StatxFlags, fstatfs, statfs, statvfs, statx, syncfs};

use super::FilesystemKind;

const EXT4: FsWord = 0xEF53;
const XFS: FsWord = 0x5846_5342;
const BTRFS: FsWord = 0x9123_683E;
const TMPFS: FsWord = 0x0102_1994;
const OVERLAY: FsWord = 0x794C_7630;
const PROC: FsWord = 0x9FA0;

const BOOT_ID_FILE: &str = "/proc/sys/kernel/random/boot_id";
const PROC_SELF_STATUS: &str = "/proc/self/status";
const CAP_DAC_OVERRIDE_BIT: u64 = 1 << 1;

pub(crate) fn has_dac_override() -> bool {
    fs::read_to_string(PROC_SELF_STATUS)
        .ok()
        .and_then(|status| parse_cap_eff_dac_override(&status))
        .unwrap_or_else(|| super::effective_uid() == 0)
}

pub(crate) fn parse_cap_eff_dac_override(status: &str) -> Option<bool> {
    for line in status.lines() {
        if let Some(raw) = line.strip_prefix("CapEff:") {
            let mask = u64::from_str_radix(raw.trim(), 16).ok()?;
            return Some((mask & CAP_DAC_OVERRIDE_BIT) != 0);
        }
    }
    None
}

pub(in crate::store) fn boot_id() -> Option<String> {
    kernels_boot_id(Path::new(BOOT_ID_FILE))
}

pub(in crate::store) fn kernels_boot_id(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let is_replaced_by_a_container = fstatfs(&file).ok()?.f_type != PROC;
    if is_replaced_by_a_container {
        return None;
    }
    let mut id = String::new();
    file.read_to_string(&mut id).ok()?;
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
    match statfs(dir).ok()?.f_type {
        EXT4 | XFS | BTRFS | TMPFS => Some(FilesystemKind::Local),
        OVERLAY => None,
        _ => Some(FilesystemKind::Other),
    }
}

pub(in crate::store) fn snapshot_id(file: &Path) -> u64 {
    let is_btrfs = statfs(file).is_ok_and(|found| found.f_type == BTRFS);
    if !is_btrfs {
        return 0;
    }
    statvfs(file).map_or(0, |found| found.f_fsid)
}
