use super::*;

pub(super) fn trees_aside(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter(|name| name.starts_with(".npm-reflink-old-node_modules-"))
        .collect()
}

#[test]
fn git_preparation_recovers_before_and_after_publication() {
    if skip() {
        return;
    }
    let mut f = Fixture::new();
    let (vanilla, _) = vanilla_reference(&f, "vanilla");
    an_interrupted_preparation_puts_the_old_tree_back(&f, &vanilla);
    f.store = f.tmp.path().join("killed-store");
    the_next_install_retires_a_tree_a_killed_one_left_aside(&f, &vanilla);
}

fn an_interrupted_preparation_puts_the_old_tree_back(f: &Fixture, vanilla: &Path) {
    use std::{
        os::unix::process::CommandExt as _,
        thread,
        time::{Duration, Instant},
    };
    let dir = f.project("interrupted", true);
    f.copy_lockfile(vanilla, &dir);
    fs::create_dir_all(dir.join("node_modules/stale")).unwrap();
    let started = f.tmp.path().join("interrupt-started");
    let mut cmd = f.hooked_cmd(
        &dir,
        PRIVATE,
        &[("GIT_PREP_HOLD", started.to_str().unwrap())],
    );
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(Instant::now() < deadline, "prepare never started");
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!dir.join("node_modules/stale").exists());
    assert_eq!(trees_aside(&dir).len(), 1);
    let killed = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", child.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    let out = child.wait_with_output().unwrap();
    let log = stderr_str(&out);
    assert!(!out.status.success(), "{log}");
    assert!(
        log.contains("git prepare: put 1 node_modules back"),
        "{log}"
    );
    assert!(dir.join("node_modules/stale").is_dir(), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    let records = fs::read_dir(f.store.join("v2/aside")).unwrap().count();
    assert_eq!(records, 0, "{log}");
}

fn the_next_install_retires_a_tree_a_killed_one_left_aside(f: &Fixture, vanilla: &Path) {
    use std::{
        os::unix::process::CommandExt as _,
        thread,
        time::{Duration, Instant},
    };
    let dir = f.project("killed", true);
    f.copy_lockfile(vanilla, &dir);
    fs::create_dir_all(dir.join("node_modules/stale")).unwrap();
    let started = f.tmp.path().join("kill-started");
    let mut cmd = f.hooked_cmd(
        &dir,
        PRIVATE,
        &[("GIT_PREP_HOLD", started.to_str().unwrap())],
    );
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(Instant::now() < deadline, "prepare never started");
        thread::sleep(Duration::from_millis(25));
    }
    let killed = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    child.wait().unwrap();
    let records = f.store.join("v2/aside");
    assert_eq!(trees_aside(&dir).len(), 1);
    assert_eq!(fs::read_dir(&records).unwrap().count(), 1);
    assert_eq!(fs::read_dir(dir.join("node_modules")).unwrap().count(), 0);

    let log = stderr_str(&f.hooked(&dir, PRIVATE, &[]));
    assert!(
        log.contains("retired 1 node_modules an interrupted install left aside"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 0, "{log}");
    assert!(!dir.join("node_modules/stale").exists(), "{log}");
    assert_project_matches(vanilla, &dir);
}
