use std::{
    fs, io,
    path::Path,
    sync::{Arc, atomic::Ordering},
    thread,
};

use npm_reflink_core::umask::Umask;
use npm_reflink_testing::TempDir;

#[cfg(unix)]
use super::publish::fallback_three_step_swap;
use super::{staging::parse_leading_pid, *};

const TEST_UMASK: Umask = Umask::new(0o022);

#[test]
fn owned_staging_announces_each_candidate_before_creating_it() {
    let root = TempDir::new().unwrap();
    let target = root.path().join("node_modules");
    let pid = std::process::id();
    let announced = std::sync::Mutex::new(Vec::new());
    let announce = |path: &Path| {
        announced
            .lock()
            .unwrap()
            .push((path.to_path_buf(), path.exists()));
        Ok(())
    };
    let first = create_owned_staging(&target, TEST_UMASK, "ab12", &announce).unwrap();
    assert_eq!(
        first.file_name().unwrap().to_str().unwrap(),
        format!("node_modules.npm-reflink-tmp-{pid}-ab12")
    );
    let second = create_owned_staging(&target, TEST_UMASK, "ab12", &announce).unwrap();
    assert_eq!(
        second.file_name().unwrap().to_str().unwrap(),
        format!("node_modules.npm-reflink-tmp-{pid}-ab12-1")
    );
    assert_eq!(
        *announced.lock().unwrap(),
        vec![
            (first.clone(), false),
            (first.clone(), true),
            (second, false)
        ]
    );
    let refused = |_: &Path| Err(io::Error::other("hook gone"));
    let other = root.path().join("ws/node_modules");
    fs::create_dir_all(root.path().join("ws")).unwrap();
    assert!(create_owned_staging(&other, TEST_UMASK, "ab12", &refused).is_err());
    assert_eq!(fs::read_dir(root.path().join("ws")).unwrap().count(), 0);
    for tag in ["", "a/b", "a-b", ".."] {
        assert!(create_owned_staging(&other, TEST_UMASK, tag, &announce).is_err());
    }
    assert_eq!(fs::read_dir(root.path().join("ws")).unwrap().count(), 0);
    assert!(parse_leading_pid(&format!("{pid}-ab12-1")) == Some(pid));
}

#[test]
fn swap_into_fresh_and_existing_target_preserves_or_wipes_dot_entries() {
    let root = TempDir::new().unwrap();
    let target = root.path().join("node_modules");

    let s1 = create_staging(&target, TEST_UMASK).unwrap();
    assert!(
        s1.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("node_modules.npm-reflink-tmp-")
    );
    fs::write(s1.join("a.txt"), "v1").unwrap();
    fs::write(s1.join(".package-lock.json"), "{}\n").unwrap();
    commit_staging(&s1, &target, false, None).unwrap();
    assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v1");
    assert!(!s1.exists());

    fs::create_dir_all(target.join("extra-pkg")).unwrap();
    fs::write(target.join("extra-pkg/index.js"), "extra").unwrap();
    fs::create_dir_all(target.join(".cache")).unwrap();
    fs::write(target.join(".cache/data"), "keep-me").unwrap();

    let s2 = create_staging(&target, TEST_UMASK).unwrap();
    fs::write(s2.join("a.txt"), "v2").unwrap();
    fs::write(s2.join(".package-lock.json"), "{}\n").unwrap();
    commit_staging(&s2, &target, true, Some(".package-lock.json")).unwrap();
    assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v2");
    assert!(!target.join("extra-pkg").exists());
    assert_eq!(
        fs::read_to_string(target.join(".cache/data")).unwrap(),
        "keep-me"
    );
    assert!(!s2.exists());

    let s3 = create_staging(&target, TEST_UMASK).unwrap();
    fs::write(s3.join("a.txt"), "v3").unwrap();
    commit_staging(&s3, &target, false, None).unwrap();
    assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "v3");
    assert!(!target.join(".cache").exists());
    assert!(!s3.exists());
}

#[cfg(unix)]
#[test]
fn rollback_restores_preexisting_empty_target_with_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    for preserve_dot_entries in [false, true] {
        let root = TempDir::new().unwrap();
        let target = root.path().join("node_modules");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();

        let staging = create_staging(&target, TEST_UMASK).unwrap();
        fs::write(staging.join("a.txt"), "new").unwrap();
        let swap = stage_swap(&staging, &target, preserve_dot_entries, None).unwrap();
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "new");

        swap.rollback().unwrap();
        let meta = fs::metadata(&target).unwrap();
        assert!(meta.is_dir(), "empty target was not restored");
        assert_eq!(meta.permissions().mode() & 0o777, 0o750);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        assert!(!staging.exists());
    }
}

#[cfg(unix)]
#[test]
fn swap_replaces_symlink_target_without_deleting_symlink_destination() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let outside = root.path().join("outside-precious");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "precious").unwrap();

    let target = root.path().join("node_modules");
    symlink(&outside, &target).unwrap();

    let staged = create_staging(&target, TEST_UMASK).unwrap();
    fs::write(staged.join("ok.txt"), "real").unwrap();
    commit_staging(&staged, &target, false, None).unwrap();

    assert!(fs::symlink_metadata(&target).unwrap().file_type().is_dir());
    assert_eq!(fs::read_to_string(target.join("ok.txt")).unwrap(), "real");
    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn concurrent_swaps_all_succeed_and_leave_intact_tree() {
    use std::{
        panic::{self, AssertUnwindSafe},
        sync::{Barrier, atomic::AtomicUsize},
    };

    const WORKERS: usize = 8;
    const ITERS: usize = 4;

    let root = Arc::new(TempDir::new().unwrap());
    let target = root.path().join("node_modules");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("id.txt"), "seed").unwrap();
    fs::write(target.join("check.txt"), "seed").unwrap();
    let barrier = Arc::new(Barrier::new(WORKERS + 1));
    let swaps_done = Arc::new(AtomicUsize::new(0));

    let reader = {
        let target = target.clone();
        let barrier = Arc::clone(&barrier);
        let swaps_done = Arc::clone(&swaps_done);
        thread::spawn(move || {
            let mut missing = 0usize;
            let mut first_missing = None;
            for iter in 0..ITERS {
                loop {
                    let all_swapped = swaps_done.load(Ordering::SeqCst) >= WORKERS * (iter + 1);
                    match fs::metadata(&target) {
                        Ok(meta) if meta.is_dir() => {}
                        other => {
                            missing += 1;
                            first_missing.get_or_insert(format!("iter {iter}: {other:?}"));
                        }
                    }
                    if all_swapped {
                        break;
                    }
                }
                barrier.wait();
                barrier.wait();
            }
            (missing, first_missing)
        })
    };

    let mut handles = Vec::new();
    for worker in 0..WORKERS {
        let root = Arc::clone(&root);
        let barrier = Arc::clone(&barrier);
        let swaps_done = Arc::clone(&swaps_done);
        handles.push(thread::spawn(move || {
            let target = root.path().join("node_modules");
            let mut first_panic = None;
            for iter in 0..ITERS {
                let swapped = panic::catch_unwind(AssertUnwindSafe(|| {
                    let staged = create_staging(&target, TEST_UMASK).unwrap();
                    let payload = format!("worker-{worker}-iter-{iter}");
                    fs::write(staged.join("id.txt"), &payload).unwrap();
                    fs::write(staged.join("check.txt"), &payload).unwrap();
                    let swap = stage_swap(&staged, &target, false, None).unwrap();
                    assert!(target.is_dir(), "worker {worker} iter {iter}");
                    swap
                }));
                swaps_done.fetch_add(1, Ordering::SeqCst);

                barrier.wait();
                let committed = swapped.and_then(|swap| {
                    panic::catch_unwind(AssertUnwindSafe(|| swap.commit().unwrap()))
                });
                if let Err(payload) = committed {
                    first_panic.get_or_insert(payload);
                }
                barrier.wait();
            }
            if let Some(payload) = first_panic {
                panic::resume_unwind(payload);
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    let (missing, first_missing) = reader.join().unwrap();
    assert_eq!(
        missing, 0,
        "target was missing during concurrent swaps, first: {first_missing:?}"
    );

    let id = fs::read_to_string(target.join("id.txt")).unwrap();
    let check = fs::read_to_string(target.join("check.txt")).unwrap();
    assert_eq!(
        id, check,
        "final node_modules must be internally consistent"
    );
    assert!(
        id.starts_with("worker-"),
        "final node_modules must be a published worker tree, not the seed: {id:?}"
    );

    let leftovers: Vec<String> = fs::read_dir(root.path())
        .unwrap()
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            if name.contains(SWAP_TMP_MARKER) || name.contains(SWAP_OLD_MARKER) {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    assert!(leftovers.is_empty(), "leftover swap dirs: {leftovers:?}");
}

#[cfg(unix)]
#[test]
fn swap_rolls_back_without_losing_dot_entries_on_readonly_displaced_dir() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = TempDir::new().unwrap();

    let probe_dir = root.path().join("ro-probe");
    fs::create_dir(&probe_dir).unwrap();
    fs::set_permissions(&probe_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let enforced = fs::write(probe_dir.join("x"), "1").is_err();
    fs::set_permissions(&probe_dir, fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        eprintln!("skipping readonly displaced dir test (running with DAC override)");
        return;
    }

    let target = root.path().join("node_modules");
    fs::create_dir_all(target.join(".cache")).unwrap();
    fs::write(target.join(".cache/data"), "precious").unwrap();
    fs::write(target.join("old.txt"), "v1").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();

    let staged = create_staging(&target, TEST_UMASK).unwrap();
    fs::write(staged.join("new.txt"), "v2").unwrap();

    let err = commit_staging(&staged, &target, true, None)
        .expect_err("commit_staging must fail when moving dot-entries out of readonly dir");
    assert!(
        matches!(
            err,
            FsError::Io {
                operation: "preserve_dot_entry",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    assert_eq!(
        fs::read_to_string(target.join(".cache/data")).unwrap(),
        "precious"
    );
    assert_eq!(fs::read_to_string(target.join("old.txt")).unwrap(), "v1");
    assert!(!target.join("new.txt").exists());
    assert_eq!(fs::read_to_string(staged.join("new.txt")).unwrap(), "v2");
    abort_staging(&staged).unwrap();

    let staged_fb = create_staging(&target, TEST_UMASK).unwrap();
    fs::write(staged_fb.join("new-fb.txt"), "v3").unwrap();
    let fb_err =
        fallback_three_step_swap(&staged_fb, &target, root.path(), "node_modules", true, None)
            .expect_err("fallback_three_step_swap must fail on readonly displaced dir");
    assert!(
        matches!(
            fb_err,
            FsError::Io {
                operation: "preserve_dot_entry",
                ..
            }
        ),
        "unexpected error: {fb_err}"
    );

    assert_eq!(
        fs::read_to_string(target.join(".cache/data")).unwrap(),
        "precious"
    );
    assert_eq!(fs::read_to_string(target.join("old.txt")).unwrap(), "v1");
    assert!(!target.join("new-fb.txt").exists());
    assert_eq!(
        fs::read_to_string(staged_fb.join("new-fb.txt")).unwrap(),
        "v3"
    );
    abort_staging(&staged_fb).unwrap();

    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn project_lock_serializes_threads_recovers_after_stale_file_and_cleans_up_on_drop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = Arc::new(TempDir::new().unwrap());
    let target = root.path().join("node_modules");
    let lock_file = root.path().join(format!("node_modules{LOCK_MARKER}"));

    fs::write(&lock_file, b"").unwrap();
    {
        let _guard = acquire_project_lock(&target).unwrap();
        assert!(lock_file.exists());
    }
    #[cfg(unix)]
    assert!(
        !lock_file.exists(),
        "lock file should be removed when ProjectLock drops"
    );

    let in_critical = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..6 {
        let root = Arc::clone(&root);
        let in_critical = Arc::clone(&in_critical);
        let max_concurrent = Arc::clone(&max_concurrent);
        handles.push(thread::spawn(move || {
            let target = root.path().join("node_modules");
            for _ in 0..5 {
                let _guard = acquire_project_lock(&target).unwrap();
                let active = in_critical.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(active, Ordering::SeqCst);
                thread::sleep(std::time::Duration::from_millis(2));
                in_critical.fetch_sub(1, Ordering::SeqCst);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
    #[cfg(unix)]
    assert!(!lock_file.exists());
}

mod model;
#[cfg(unix)]
mod recovery;
mod script_rollback_model;
