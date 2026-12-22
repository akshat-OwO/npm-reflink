use std::{fs, os::unix::fs::PermissionsExt as _};

use npm_reflink_testing::TempDir;

use super::{resolve_symlinks, write_atomic, write_atomic_inspect};

#[test]
fn writes_through_relative_symlink_chains_and_keeps_mode() {
    let tmp = TempDir::new().unwrap();
    let dotfiles = tmp.path().join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let real = dotfiles.join("zshrc");
    fs::write(&real, "old\n").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink("dotfiles/zshrc", tmp.path().join("hop")).unwrap();
    let link = tmp.path().join(".zshrc");
    std::os::unix::fs::symlink("hop", &link).unwrap();

    let resolved = resolve_symlinks(&link).unwrap();
    assert_eq!(resolved, dotfiles.join("zshrc"));
    write_atomic(&resolved, b"new\n").unwrap();

    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&link).unwrap(), "new\n");
    let mode = fs::metadata(&real).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(fs::read_dir(&dotfiles).unwrap().count(), 1, "no temp left");
}

#[test]
fn temp_file_for_a_private_profile_is_private_until_renamed() {
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let tmp = TempDir::new().unwrap();
    for original in [0o600, 0o640] {
        let profile = tmp.path().join(format!("profile-{original:o}"));
        fs::write(&profile, "export TOKEN=secret\n").unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(original)).unwrap();
        let mut temp_mode = None;
        write_atomic_inspect(&profile, b"export TOKEN=secret\n# block\n", |temp| {
            temp_mode = Some(mode(temp));
        })
        .unwrap();
        assert_eq!(temp_mode, Some(0o600), "{original:o}");
        assert_eq!(mode(&profile), original);
    }
}
