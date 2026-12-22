use crate::{
    fast_path::{is_publication_grant, parse_staging_tag},
    runtime_env::find_on_path,
};

#[test]
fn staging_tags_are_lowercase_hex_only() {
    assert!(parse_staging_tag("0123456789abcdef").is_ok());
    for bad in [
        "",
        "0123456789abcde",
        "0123456789ABCDEF",
        "0123456789abcdeg",
        "../../0123456789ab",
        "0123456789abcdef-1",
    ] {
        assert!(parse_staging_tag(bad).is_err(), "{bad}");
    }
    assert!(parse_staging_tag(&"a".repeat(65)).is_err());
}

#[test]
fn only_an_exact_publish_line_grants_publication() {
    assert!(is_publication_grant(r#"{"publish":true}"#));
    for line in [
        r#"{"publish":false}"#,
        r#"{"publish":"true"}"#,
        r#"{"publish":true,"stored":"sha512-AA=="}"#,
        r#"{"fetched":true}"#,
        "publish",
    ] {
        assert!(!is_publication_grant(line), "{line}");
    }
}

#[cfg(unix)]
#[test]
fn find_on_path_skips_non_executable_decoys() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt as _, symlink},
        process::Command as StdCommand,
    };

    let root = npm_reflink_testing::TempDir::new().unwrap();
    let write = |rel: &str, mode: u32| {
        let path = root.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    };
    write("decoy/bin/node", 0o644);
    write("decoy-other-x/bin/node", 0o645);
    let real = write("install/real-node", 0o755);
    let bin = root.path().join("install/bin");
    fs::create_dir_all(&bin).unwrap();
    symlink("../real-node", bin.join("node")).unwrap();

    let is_root = StdCommand::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"0");
    let mut dirs = vec![root.path().join("decoy/bin")];
    if !is_root {
        dirs.push(root.path().join("decoy-other-x/bin"));
    }
    dirs.push(bin);
    let path = std::env::join_paths(dirs).unwrap();
    assert_eq!(
        find_on_path(Some(&path), "node"),
        Some(fs::canonicalize(&real).unwrap())
    );
}
