#[cfg(unix)]
use std::{
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    process::Command,
    time::{Duration, SystemTime},
};

use super::*;
#[cfg(unix)]
use crate::materializer::{Masks, Source, WalkStrategy, create_file};

const UMASK_CHILD_ENV: &str = "NPM_REFLINK_TEST_UMASK_CHILD";

#[cfg(unix)]
fn run_again_under_umask(umask: &str, test: &str) {
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            "umask {umask} && exec \"$0\" --exact tests::umask::{test} --test-threads=1"
        ))
        .arg(env::current_exe().unwrap())
        .env(UMASK_CHILD_ENV, umask)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child under umask {umask} failed:\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn process_umask_reads_the_inherited_umask() {
    if let Ok(expected) = env::var(UMASK_CHILD_ENV) {
        let expected = u32::from_str_radix(&expected, 8).unwrap();
        assert_eq!(process_umask(), Umask::new(expected));
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("probe");
        fs::write(&file, "").unwrap();
        assert_eq!(mode_bits(&file), 0o666 & !expected);
        return;
    }

    for umask in ["027", "002", "022"] {
        run_again_under_umask(umask, "process_umask_reads_the_inherited_umask");
    }
}

#[cfg(unix)]
#[test]
fn private_files_get_npm_modes_under_every_umask_and_default_acl() {
    let Ok(umask) = env::var(UMASK_CHILD_ENV) else {
        for umask in ["000", "002", "022", "027", "077"] {
            run_again_under_umask(
                umask,
                "private_files_get_npm_modes_under_every_umask_and_default_acl",
            );
        }
        return;
    };
    let umask = Umask::new(u32::from_str_radix(&umask, 8).unwrap());
    let temp = TempDir::new().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();
    fs::set_permissions(&store_root, fs::Permissions::from_mode(0o700)).unwrap();
    let entry = ingest_read_only_sample_entry(&store_root, "masked", 0x68);
    let time = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
    let files = [
        ("package.json", 0),
        ("lib/empty.txt", 0),
        ("bin/cli.js", 0o111),
        ("bin/owner.sh", 0o100),
        ("lib/run.sh", 0o111),
    ];
    for (file, _) in files {
        let file = fs::File::open(entry.path().join(file)).unwrap();
        file.set_modified(time).unwrap();
    }
    let dev = sys::device_id(&fs::metadata(&store_root).unwrap());
    let masks = Masks {
        root: umask,
        contents: umask,
    };

    for acl in [
        None,
        Some("u::rwx,g::---,o::---"),
        Some("u::rwx,g::r--,o::r--"),
        Some("u::rwx,g::rwx,o::rwx"),
        Some("u::r-x,u:0:rwx,g::rwx,m::rwx,o::rwx"),
    ] {
        let parent = temp.path().join(format!("project-{}", acl.is_some()));
        fs::create_dir_all(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(acl) = acl {
            let set = Command::new("setfacl")
                .args(["-d", "--set", acl])
                .arg(&parent)
                .output();
            if !set.is_ok_and(|out| out.status.success()) {
                eprintln!("skipping the default ACL: setfacl can't set it here");
                break;
            }
        }
        #[cfg(target_os = "linux")]
        let strategies = [WalkStrategy::Copy, WalkStrategy::TryReflink];
        #[cfg(not(target_os = "linux"))]
        let strategies = [WalkStrategy::Copy];
        for strategy in strategies {
            let case = format!("umask {umask:?}, acl {acl:?}, {strategy:?}");
            let dst = parent.join("package");
            Materializer::with_umask(umask)
                .materialize_by_walk(
                    entry.path(),
                    &dst,
                    Mode::Mutable,
                    DevicePair {
                        src_dev: dev,
                        dst_dev: dev,
                    },
                    strategy,
                    masks,
                    Source::ReadOnlyEntry,
                )
                .unwrap();
            for (file, exec_bits) in files {
                let meta = fs::metadata(dst.join(file)).unwrap();
                assert_eq!(
                    meta.mode() & 0o7777,
                    umask.file_mode(exec_bits),
                    "{case}: {file}"
                );
                assert_eq!(meta.modified().unwrap(), time, "{case}: {file}");
            }
            for dir in ["", "bin", "lib", "lib/nested"] {
                assert_eq!(
                    mode_bits(&dst.join(dir)) & 0o7777,
                    umask.dir_mode(),
                    "{case}: folder {dir:?}"
                );
            }
            assert_trees_equal(entry.path(), &dst);

            let unfinished = parent.join("unfinished");
            create_file(&unfinished, umask.file_mode(0)).unwrap();
            assert_eq!(
                mode_bits(&unfinished) & 0o022,
                0,
                "{case}: writable while written"
            );
            fs::remove_file(&unfinished).unwrap();
            fs::remove_dir_all(&dst).unwrap();
        }
    }
}
