use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt as _, path::Path};

use npm_reflink_fs::{Backend, Capabilities, FsError};
use tempfile::TempDir;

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
fn npm_behind_a_shim_reports_its_own_version() {
    let tmp = TempDir::new().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    let cwd = home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    let bin = home.join("shims");
    write_exec(
        &bin.join("npm"),
        "#!/bin/sh\n[ \"${0##*/}\" = npm ] && [ \"$NPM_REFLINK\" = 0 ] && echo 11.2.0\n",
    );
    let env = AdminEnv::for_test(
        BTreeMap::from([("PATH".to_owned(), bin.display().to_string())]),
        &home,
        &cwd,
        false,
    );
    let checks = checks(&DoctorInputs {
        env: &env,
        bin_version: "1.0.0",
        bin_path: None,
        probe: &clones,
    });
    assert_eq!(checks[4].level, Level::Ok);
    assert_eq!(checks[4].detail, "11.2.0 (~/shims/npm)");
}
