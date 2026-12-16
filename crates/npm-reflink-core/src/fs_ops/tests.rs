use tempfile::TempDir;

use super::*;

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
