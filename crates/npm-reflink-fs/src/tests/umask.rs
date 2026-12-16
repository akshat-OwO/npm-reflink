use super::*;

const UMASK_CHILD_ENV: &str = "NPM_REFLINK_TEST_UMASK_CHILD";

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

    let exe = env::current_exe().unwrap();
    for umask in ["027", "002", "022"] {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "umask {umask} && exec \"$0\" --exact \
                 tests::umask::process_umask_reads_the_inherited_umask --test-threads=1"
            ))
            .arg(&exe)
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
}
