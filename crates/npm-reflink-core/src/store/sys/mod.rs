#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod other;
#[cfg(unix)]
mod unix;
#[cfg(target_os = "linux")]
pub(crate) use linux::has_dac_override;
#[cfg(all(test, target_os = "linux"))]
pub(super) use linux::kernels_boot_id;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::parse_cap_eff_dac_override;
#[cfg(target_os = "linux")]
pub(super) use linux::{boot_id, created_at, filesystem_kind, snapshot_id, sync_filesystem_of};
#[cfg(target_os = "macos")]
pub(super) use macos::{
    boot_id, created_at, filesystem_kind, snapshot_id, sync_filesystem_of, verify_no_directory_acl,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::{is_apfs, read_attributes_in_bulk};
#[cfg(all(not(unix), debug_assertions))]
pub(super) use other::passwd_home_dir;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) use other::{boot_id, created_at, filesystem_kind, snapshot_id, sync_filesystem_of};
#[cfg(unix)]
pub(super) use unix::effective_uid;
#[cfg(all(unix, debug_assertions))]
pub(super) use unix::passwd_home_dir;
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) use unix::verify_no_directory_acl;

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn has_dac_override() -> bool {
    effective_uid() == 0
}

#[cfg(not(unix))]
pub(crate) fn has_dac_override() -> bool {
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FilesystemKind {
    Local,
    Other,
}
