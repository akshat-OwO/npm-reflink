use std::{fs, io, path::Path};

#[inline]
pub fn assert_dir_writable_for_rename(path: &Path) {
    #[cfg(all(unix, debug_assertions))]
    {
        use std::os::unix::fs::PermissionsExt as _;

        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_dir()
        {
            let mode = meta.permissions().mode() & 0o777;
            debug_assert!(
                mode & 0o200 != 0,
                "attempting to rename read-only managed directory `{}` (mode {mode:#05o}); \
                 macOS <= 15 and classic BSD kernels check VWRITE on the moved directory and fail \
                 with EACCES even for same-parent renames — keep managed directories \
                 owner-writable through rename and seal to 0o555 afterward",
                path.display(),
            );
        }
    }
    #[cfg(not(all(unix, debug_assertions)))]
    {
        let _ = path;
    }
}

pub fn rename_managed(from: &Path, to: &Path) -> io::Result<()> {
    assert_dir_writable_for_rename(from);
    fs::rename(from, to)
}

#[cfg(all(unix, debug_assertions))]
#[cfg(test)]
mod tests;
