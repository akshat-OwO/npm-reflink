//! Checked filesystem rename helpers for `npm-reflink`-managed directories.
//!
//! Classic BSD kernels and macOS 15 (Sequoia) and earlier check `VWRITE` on a moved directory
//! during `rename(2)` even when source and destination share the same parent directory, failing
//! with `EACCES` (`PermissionDenied`) if the moved directory is `0o555`. Newer kernels (including
//! macOS 27 and Linux) relax this check for same-parent renames, which otherwise hides the bug on
//! local dev machines and newer CI runners.
//!
//! Routing managed directory renames through [`rename_managed`] (or calling
//! [`assert_dir_writable_for_rename`] before platform-specific rename syscalls) trips a
//! `debug_assert!` on every Unix test runner if a read-only managed directory is ever renamed.

use std::{fs, io, path::Path};

/// Asserts in Unix debug builds that `path`, if it exists and is a directory, has its owner write
/// bit (`0o200`) set before a rename syscall.
///
/// Only call this on directories created or managed by `npm-reflink` (Store Entries, staging
/// directories, materialized package trees) — never on pre-existing user-owned directories such as
/// a user's `node_modules`, which may intentionally be read-only.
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

/// Renames `from` to `to` after verifying (in Unix debug builds) that a managed directory source
/// is owner-writable.
pub fn rename_managed(from: &Path, to: &Path) -> io::Result<()> {
    assert_dir_writable_for_rename(from);
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[cfg(all(unix, debug_assertions))]
    #[test]
    #[should_panic(expected = "read-only managed directory")]
    fn rename_managed_panics_on_readonly_directory_in_debug() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreWritable(std::path::PathBuf);
        impl Drop for RestoreWritable {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }

        let tmp = TempDir::new().unwrap();
        let ro_dir = tmp.path().join("readonly-dir");
        fs::create_dir(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let _restore = RestoreWritable(ro_dir.clone());

        let _ = rename_managed(&ro_dir, &tmp.path().join("moved"));
    }

    #[cfg(unix)]
    #[test]
    fn rename_managed_allows_writable_directory_and_readonly_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();

        let dir = tmp.path().join("writable-dir");
        let dir_dst = tmp.path().join("writable-dir-moved");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        rename_managed(&dir, &dir_dst).unwrap();
        assert!(dir_dst.is_dir());

        let file = tmp.path().join("ro-file");
        let file_dst = tmp.path().join("ro-file-moved");
        fs::write(&file, "hello").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        rename_managed(&file, &file_dst).unwrap();
        assert!(file_dst.is_file());
    }
}
