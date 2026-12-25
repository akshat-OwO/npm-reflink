use std::{fs, io, path::Path};

use npm_reflink_testing::TempDir;

use super::{
    TEST_SANDBOX_ENV,
    active::{check_home_path_against, check_profile_path_against, check_store_path_against},
    real_user_home, test_sandbox_active,
};
use crate::{
    git_cache::{GitKey, GitKeyInputs, GitMemo, GitRecord, GitSource, KeySecret, Toolchain},
    store::{DEFAULT_STORE_DIR_NAME, Integrity, Store, StoreError},
};

#[test]
fn store_guard_blocks_real_home_paths_and_allows_temp_sandboxes() {
    let root = TempDir::new().unwrap();
    let real_home = root.path().join("real-home");
    fs::create_dir_all(real_home.join(".npm-reflink/v2")).unwrap();
    let runner_temp = real_home.join("work/_temp/tests/run-1");
    fs::create_dir_all(&runner_temp).unwrap();
    let outside_temp = TempDir::new().unwrap();

    #[cfg(unix)]
    let home_link = {
        let link = outside_temp.path().join("link-to-home");
        std::os::unix::fs::symlink(&real_home, &link).unwrap();
        link
    };

    let blocked = [
        ("real home itself", real_home.clone()),
        ("real home with dot", real_home.join(".")),
        (
            "default store under real home",
            real_home.join(DEFAULT_STORE_DIR_NAME),
        ),
        (
            "nested entry under real store",
            real_home.join(DEFAULT_STORE_DIR_NAME).join("v2/packages"),
        ),
        (
            "hook file under real store",
            real_home.join(DEFAULT_STORE_DIR_NAME).join("hook.cjs"),
        ),
        ("direct child of real home", real_home.join("custom-store")),
        (
            "parent traversal into real store",
            real_home
                .join("nonexistent-sub/..")
                .join(DEFAULT_STORE_DIR_NAME),
        ),
    ];
    for (case, target) in blocked {
        let err = check_store_path_against(&target, &real_home).unwrap_err();
        assert!(
            matches!(err, StoreError::SandboxRefused { .. }),
            "{case}: expected SandboxRefused, got {err:?}"
        );
    }

    #[cfg(unix)]
    {
        for (case, target) in [
            ("symlink to real home", home_link.clone()),
            (
                "symlinked real store",
                home_link.join(DEFAULT_STORE_DIR_NAME),
            ),
        ] {
            let err = check_store_path_against(&target, &real_home).unwrap_err();
            assert!(
                matches!(err, StoreError::SandboxRefused { .. }),
                "{case}: expected SandboxRefused, got {err:?}"
            );
        }
    }

    let allowed = [
        ("external temp dir", outside_temp.path().to_path_buf()),
        (
            "store in external temp dir",
            outside_temp.path().join(DEFAULT_STORE_DIR_NAME),
        ),
        ("nested CI temp dir inside real home", runner_temp.clone()),
        (
            "store in nested CI temp dir",
            runner_temp.join(DEFAULT_STORE_DIR_NAME),
        ),
    ];
    for (case, target) in allowed {
        assert!(
            check_store_path_against(&target, &real_home).is_ok(),
            "{case}: expected temp path `{}` to be allowed",
            target.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn relocated_store_and_symlinked_profiles_are_still_blocked() {
    let root = TempDir::new().unwrap();
    let real_home = root.path().join("real-home");
    let dotfiles = real_home.join("dotfiles");
    let external_volume = root.path().join("external-volume/npm-store");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::create_dir_all(dotfiles.join("fish/conf.d")).unwrap();
    fs::create_dir_all(real_home.join(".config")).unwrap();
    fs::create_dir_all(external_volume.join("v2")).unwrap();
    fs::write(dotfiles.join("zshrc"), "# real dotfiles\n").unwrap();

    std::os::unix::fs::symlink(&external_volume, real_home.join(DEFAULT_STORE_DIR_NAME)).unwrap();
    std::os::unix::fs::symlink(dotfiles.join("zshrc"), real_home.join(".zshrc")).unwrap();
    std::os::unix::fs::symlink(dotfiles.join("fish"), real_home.join(".config/fish")).unwrap();

    for (case, target) in [
        (
            "relocated store link",
            real_home.join(DEFAULT_STORE_DIR_NAME),
        ),
        (
            "relocated store child via link",
            real_home.join(DEFAULT_STORE_DIR_NAME).join("v2/packages"),
        ),
        ("relocated store destination", external_volume.clone()),
        (
            "relocated store destination child",
            external_volume.join("v2/packages"),
        ),
    ] {
        assert!(
            matches!(
                check_store_path_against(&target, &real_home),
                Err(StoreError::SandboxRefused { .. })
            ),
            "{case}: expected relocated store path to be blocked"
        );
    }

    for (case, profile) in [
        ("symlinked zshrc in real home", real_home.join(".zshrc")),
        (
            "symlinked fish conf in real home",
            real_home.join(".config/fish/conf.d/npm-reflink.fish"),
        ),
        (
            "relocated fish conf destination",
            dotfiles.join("fish/conf.d/npm-reflink.fish"),
        ),
    ] {
        assert!(
            matches!(
                check_profile_path_against(&profile, &real_home),
                Err(StoreError::SandboxRefused { .. })
            ),
            "{case}: expected symlinked profile path to be blocked"
        );
    }
}

#[test]
fn home_and_profile_guards_block_real_home_and_allow_temp_homes() {
    let root = TempDir::new().unwrap();
    let real_home = root.path().join("real-home");
    fs::create_dir_all(real_home.join(".config/fish/conf.d")).unwrap();
    let nested_temp = real_home.join("work/_temp/tests/home-1");
    fs::create_dir_all(&nested_temp).unwrap();
    let outside_temp = TempDir::new().unwrap();

    for (case, home) in [
        ("real home", real_home.clone()),
        ("real store as home", real_home.join(DEFAULT_STORE_DIR_NAME)),
    ] {
        assert!(
            matches!(
                check_home_path_against(&home, &real_home),
                Err(StoreError::SandboxRefused { .. })
            ),
            "{case}: expected block"
        );
    }
    for (case, home) in [
        ("external temp home", outside_temp.path().to_path_buf()),
        ("nested CI temp home", nested_temp.clone()),
    ] {
        assert!(
            check_home_path_against(&home, &real_home).is_ok(),
            "{case}: expected allow"
        );
    }

    for (case, profile) in [
        ("real zshrc", real_home.join(".zshrc")),
        ("real bashrc", real_home.join(".bashrc")),
        ("real bash_profile", real_home.join(".bash_profile")),
        (
            "real fish conf",
            real_home.join(".config/fish/conf.d/npm-reflink.fish"),
        ),
    ] {
        assert!(
            matches!(
                check_profile_path_against(&profile, &real_home),
                Err(StoreError::SandboxRefused { .. })
            ),
            "{case}: expected block"
        );
    }
    for (case, profile) in [
        ("temp zshrc", outside_temp.path().join(".zshrc")),
        (
            "temp fish conf",
            outside_temp
                .path()
                .join(".config/fish/conf.d/npm-reflink.fish"),
        ),
        ("nested CI temp zshrc", nested_temp.join(".zshrc")),
    ] {
        assert!(
            check_profile_path_against(&profile, &real_home).is_ok(),
            "{case}: expected allow"
        );
    }
}

#[test]
fn root_as_real_home_does_not_block_system_temp_dirs() {
    let root_home = Path::new("/");
    assert!(check_store_path_against(Path::new("/tmp/test-store"), root_home).is_ok());
    assert!(
        matches!(
            check_store_path_against(Path::new("/.npm-reflink"), root_home),
            Err(StoreError::SandboxRefused { .. })
        ),
        "default store under root home is still blocked"
    );
}

#[test]
fn store_and_git_memo_writes_refuse_real_user_home_under_test_sandbox() {
    assert!(
        test_sandbox_active(),
        "{TEST_SANDBOX_ENV}=1 must be active in cargo test"
    );
    let Some(real_home) = real_user_home() else {
        return;
    };
    let integrity = Integrity::from_sha512_bytes([0x5au8; 64]);
    let blocked_root = real_home.join(DEFAULT_STORE_DIR_NAME);
    let blocked_store = Store::new(&blocked_root);
    let err = blocked_store
        .ingest_with(&integrity, |dir| {
            fs::create_dir_all(dir)?;
            fs::write(dir.join("package.json"), "{}")
        })
        .unwrap_err();
    assert!(
        matches!(err, StoreError::SandboxRefused { .. }),
        "expected SandboxRefused, got {err:?}"
    );
    assert!(
        matches!(
            blocked_store.read_guard(),
            Err(StoreError::SandboxRefused { .. })
        ),
        "read_guard must refuse real user store under test sandbox"
    );
    let install_err = blocked_store
        .record_install_scripts(&[(integrity, false)])
        .unwrap_err();
    assert_eq!(install_err.kind(), io::ErrorKind::PermissionDenied);

    let secret = KeySecret::from_bytes(&[7u8; 32]).unwrap();
    let key = GitKey::new(
        &GitKeyInputs {
            resolved: "git+https://example.com/repo.git#0123456789abcdef0123456789abcdef01234567"
                .to_owned(),
            source: Some(GitSource::Clone),
            toolchain: Toolchain {
                npm_version: "11.0.0".to_owned(),
                node_version: "v22.0.0".to_owned(),
                node_abi: "127".to_owned(),
                platform: "linux".to_owned(),
                arch: "x64".to_owned(),
                libc: None,
                node_env: None,
            },
            ignore_scripts: true,
            config: Some(serde_json::json!({
                "default": {},
                "builtin": {},
                "global": {},
                "user": {},
                "env": {},
                "rawEnv": {},
                "cli": [],
            })),
        },
        &secret,
    )
    .unwrap();
    let memo_err = GitMemo::new(&blocked_root)
        .put(
            &key,
            &GitRecord {
                integrity,
                warnings: Vec::new(),
            },
        )
        .unwrap_err();
    assert_eq!(memo_err.kind(), io::ErrorKind::PermissionDenied);

    let temp = TempDir::new().unwrap();
    let allowed_store = Store::new(temp.path().join(DEFAULT_STORE_DIR_NAME));
    let entry = allowed_store
        .ingest_with(&integrity, |dir| {
            fs::create_dir_all(dir)?;
            fs::write(dir.join("package.json"), "{}")
        })
        .unwrap();
    assert!(entry.path().is_dir());
}
