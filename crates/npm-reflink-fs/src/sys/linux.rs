use std::{fs, io, path::Path};

use npm_reflink_core::fast_path::FileReplacement;

pub(crate) fn ficlone(src: &fs::File, dst: &fs::File) -> io::Result<()> {
    rustix::fs::ioctl_ficlone(dst, src).map_err(io::Error::from)
}

pub(crate) fn copy_file_range(src: &fs::File, dst: &fs::File, len: u64) -> io::Result<u64> {
    let len = usize::try_from(len).unwrap_or(usize::MAX);
    rustix::fs::copy_file_range(src, None, dst, None, len)
        .map(|copied| copied as u64)
        .map_err(io::Error::from)
}

pub(crate) fn needs_another_copy_call(err: &io::Error) -> bool {
    use rustix::io::Errno;

    matches!(
        Errno::from_io_error(err),
        Some(
            Errno::INTR
                | Errno::XDEV
                | Errno::INVAL
                | Errno::NOSYS
                | Errno::OPNOTSUPP
                | Errno::PERM
                | Errno::OVERFLOW
        )
    )
}

const EXT4_MAGIC: u64 = 0xEF53;
const BTRFS_MAGIC: u64 = 0x9123_683E;

pub(crate) fn file_replacement_in(dir: &Path) -> FileReplacement {
    let magic = rustix::fs::statfs(dir).map_or(0, |stat| stat.f_type as u64);
    FileReplacement {
        swaps_names: magic == EXT4_MAGIC,
        one_at_a_time: magic == BTRFS_MAGIC,
    }
}

pub(crate) fn exchange_paths(a: &Path, b: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        a,
        rustix::fs::CWD,
        b,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(io::Error::from)
}

pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

pub(crate) fn read_umask() -> u32 {
    if let Some(bits) = std::fs::read_to_string("/proc/self/status")
        .ok()
        .as_deref()
        .and_then(parse_status_umask)
    {
        return bits;
    }
    let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    rustix::process::umask(previous);
    previous.as_raw_mode()
}

pub(crate) fn parse_status_umask(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
}

const HARDLINK_MARKER_XATTR: &str = "user.npm_reflink.hardlinked";

pub(crate) fn set_hardlink_marker(dir: &Path) {
    let _ = rustix::fs::lsetxattr(
        dir,
        HARDLINK_MARKER_XATTR,
        b"1",
        rustix::fs::XattrFlags::empty(),
    );
}

pub(crate) fn has_hardlink_marker(dir: &Path) -> bool {
    rustix::fs::lgetxattr_query(dir, HARDLINK_MARKER_XATTR).is_ok()
}

pub(crate) fn has_only_our_attributes(dir: &Path) -> bool {
    let mut names = [0_u8; HARDLINK_MARKER_XATTR.len() + 1];
    let Ok(len) = rustix::fs::llistxattr(dir, &mut names) else {
        return false;
    };
    len == 0 || names.strip_suffix(b"\0") == Some(HARDLINK_MARKER_XATTR.as_bytes())
}

pub(crate) fn clear_hardlink_marker(dir: &Path) {
    let _ = rustix::fs::lremovexattr(dir, HARDLINK_MARKER_XATTR);
}

const OWN_FILES_XATTR: &str = "user.npm_reflink.own_files";

const OWN_FILES_RECORD_MAX: usize = 512;

pub(crate) fn own_files_record(node_modules: &Path) -> Option<Vec<u8>> {
    let mut record = vec![0; OWN_FILES_RECORD_MAX];
    let len = rustix::fs::lgetxattr(node_modules, OWN_FILES_XATTR, record.as_mut_slice()).ok()?;
    record.truncate(len);
    Some(record)
}

pub(crate) fn write_own_files_record(node_modules: &Path, record: &[u8]) {
    let _ = rustix::fs::lsetxattr(
        node_modules,
        OWN_FILES_XATTR,
        record,
        rustix::fs::XattrFlags::empty(),
    );
}

pub(crate) fn is_pid_dead(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let proc_root = Path::new("/proc");
    if !proc_root.is_dir() {
        return false;
    }
    !proc_root.join(pid.to_string()).exists()
}
