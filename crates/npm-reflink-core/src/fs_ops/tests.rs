use npm_reflink_testing::TempDir;

use super::*;

#[test]
#[should_panic(expected = "read-only managed directory")]
fn rename_managed_panics_on_readonly_directory_in_debug() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let ro_dir = tmp.path().join("readonly-dir");
    fs::create_dir(&ro_dir).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let _ = rename_managed(&ro_dir, &tmp.path().join("moved"));
}
