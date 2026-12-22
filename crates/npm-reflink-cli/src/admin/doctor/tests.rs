use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt as _, path::Path};

use npm_reflink_fs::{Backend, Capabilities, FsError};
use npm_reflink_testing::TempDir;

use super::{DoctorInputs, Level, checks};
use crate::admin::AdminEnv;

fn write_exec(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn clones(_a: &Path, _b: &Path) -> Result<Capabilities, FsError> {
    Ok(Capabilities {
        src_dev: 1,
        dst_dev: 1,
        same_device: true,
        clone_supported: true,
        hardlink_supported: true,
        shared_backend: Backend::Clonefile,
        mutable_backend: Backend::Clonefile,
        fallback_reason: None,
    })
}

#[test]
fn npm_behind_a_shim_reports_its_own_version_and_support() {
    let tmp = TempDir::new().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    let cwd = home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    let bin = home.join("shims");
    for (version, opt_in, level, detail, helps) in [
        ("11.2.0", false, Level::Ok, "11.2.0 (~/shims/npm)", None),
        ("11.99.0", false, Level::Ok, "11.99.0 (~/shims/npm)", None),
        (
            "10.7.0",
            false,
            Level::Warn,
            "10.7.0 (~/shims/npm) is too old, so npm-reflink leaves it unchanged",
            Some("Update npm, for example with `npm install -g npm@10`"),
        ),
        (
            "99.0.0-pre.1",
            false,
            Level::Warn,
            "99.0.0-pre.1 (~/shims/npm) is untested, so npm-reflink leaves it unchanged",
            Some("A newer npm-reflink may support npm 99"),
        ),
        (
            "99.0.0",
            true,
            Level::Warn,
            "99.0.0 (~/shims/npm) is untested, and NPM_REFLINK_UNTESTED_NPM=1 turns npm-reflink \
             on for it",
            None,
        ),
    ] {
        write_exec(
            &bin.join("npm"),
            &format!(
                "#!/bin/sh\n[ \"${{0##*/}}\" = npm ] && [ \"$NPM_REFLINK\" = 0 ] && echo {version}\n"
            ),
        );
        let mut vars = BTreeMap::from([("PATH".to_owned(), bin.display().to_string())]);
        if opt_in {
            vars.insert("NPM_REFLINK_UNTESTED_NPM".to_owned(), "1".to_owned());
        }
        let env = AdminEnv::for_test(vars, &home, &cwd, false);
        let checks = checks(&DoctorInputs {
            env: &env,
            bin_version: "1.0.0",
            bin_path: None,
            probe: &clones,
        });
        let npm = &checks[4];
        assert_eq!((npm.level, npm.detail.as_str()), (level, detail));
        assert_eq!(
            npm.help.is_some(),
            helps.is_some(),
            "{version}: {:?}",
            npm.help
        );
        if let (Some(help), Some(update)) = (&npm.help, helps) {
            assert!(
                help.contains(update) && help.contains("NPM_REFLINK_UNTESTED_NPM=1"),
                "{version}: {help}"
            );
        }
    }
}
