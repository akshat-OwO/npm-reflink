use super::{damage::Sandbox, *};

fn end_waiting_check(store: &Path) {
    let store = store.canonicalize().unwrap();
    let pattern = format!("check-entries --store-dir {}", store.display());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !store.join("v2/pending-checks/merged").exists() {
        assert!(Instant::now() < deadline, "no check started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let is_running = |signal: &str| {
        let status = Command::new("pkill")
            .args([signal, "-f", &pattern])
            .status();
        status.unwrap().success()
    };
    assert!(is_running("-TERM"), "no check waits");
    while is_running("-0") {
        assert!(Instant::now() < deadline, "the check goes on");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_shutdown_lets_the_waiting_check_confirm_the_new_entries() {
    use std::os::unix::fs::PermissionsExt as _;

    let tools = TempDir::new().unwrap();
    let systemctl = tools.path().join("systemctl");
    let path = format!(
        "{}:{}",
        tools.path().display(),
        std::env::var("PATH").unwrap()
    );
    for (answer, is_shutdown) in [
        ("echo stopping", true),
        (
            "[ -e $0.asked ] && echo stopping || { touch $0.asked; kill -TERM $$; }",
            true,
        ),
        ("echo running", false),
        ("echo offline", false),
        ("exec sleep 60", false),
        ("kill -TERM $$", false),
        ("exit 1", false),
    ] {
        fs::write(&systemctl, format!("#!/bin/sh\n{answer}\n")).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        let sandbox = Sandbox::new();
        let out = sandbox
            .fast_path(&sandbox.project(), &[])
            .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
            .env(ENTRY_CHECK_IDLE_ENV, "600000")
            .env("PATH", &path)
            .output()
            .unwrap();
        assert_ok(&out, "fast-path run");
        end_waiting_check(sandbox.store.path());
        let sync_dir = sandbox.store.path().join("v2/sync");
        assert_eq!(sync_dir.join("confirmed").exists(), is_shutdown, "{answer}");
        assert_eq!(
            sync_dir.join("boot-this-boot").exists(),
            !is_shutdown,
            "{answer}"
        );
    }
}
