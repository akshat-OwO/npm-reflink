use super::*;

const VICTIM_FILES: &[(&str, &[u8], u32)] = &[
    (
        "package.json",
        br#"{"name":"victim","version":"1.0.0"}"#,
        0o644,
    ),
    ("index.js", b"module.exports = require('./lib');\n", 0o644),
    ("lib/index.js", b"module.exports = () => 1;\n", 0o644),
    ("bin/cli.js", b"#!/usr/bin/env node\n", 0o755),
];

struct Sandbox {
    scratch: TempDir,
    store: TempDir,
    cache: TempDir,
    integrity: Integrity,
}

impl Sandbox {
    fn new() -> Self {
        let cache = TempDir::new().unwrap();
        let (tgz, integrity) = build_tgz(VICTIM_FILES);
        write_cacache_blob(cache.path(), &integrity, &tgz);
        Self {
            scratch: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
            cache,
            integrity,
        }
    }

    fn entry(&self) -> PathBuf {
        let entries = store_entry_dirs(self.store.path());
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.into_iter().next().unwrap()
    }

    fn project(&self) -> TempDir {
        let project = TempDir::new().unwrap();
        write_json_file(
            &project.path().join("package.json"),
            &serde_json::json!({
                "name": "app",
                "version": "1.0.0",
                "dependencies": { "victim": "1.0.0" }
            }),
        );
        write_json_file(
            &project.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "app",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "app",
                        "version": "1.0.0",
                        "dependencies": { "victim": "1.0.0" }
                    },
                    "node_modules/victim": {
                        "version": "1.0.0",
                        "resolved": "https://registry.npmjs.org/victim/-/victim-1.0.0.tgz",
                        "integrity": self.integrity.to_sri()
                    }
                }
            }),
        );
        project
    }

    fn fast_path(&self, project: &TempDir, extra: &[&str]) -> Command {
        let fake_node = self.scratch.path().join("bin/node");
        let fake_npm = self.scratch.path().join("lib/node_modules/npm");
        let mut args = extra.to_vec();
        args.extend(["--command", "ci", "--", "--no-audit"]);
        let mut cmd = fast_path_cli_cmd(
            project.path(),
            self.store.path(),
            self.cache.path(),
            self.scratch.path(),
            Some((&fake_node, &fake_npm)),
            &args,
            false,
        );
        cmd.env("NPM_REFLINK_TEST_BOOT_ID", "this-boot");
        cmd
    }

    fn install(&self, extra: &[&str]) -> (TempDir, serde_json::Value) {
        let project = self.project();
        let out = self.fast_path(&project, extra).output().unwrap();
        assert_ok(&out, "fast-path run");
        let answer = parse_single_json_stdout(&out);
        (project, answer)
    }
}

fn installed(project: &TempDir) -> BTreeMap<String, TreeEntry> {
    snapshot_tree(&project.path().join("node_modules/victim"))
}

#[cfg(unix)]
fn unlock(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = fs::symlink_metadata(path).unwrap().permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200)).unwrap();
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn the_install_after_one_that_used_a_damaged_store_entry_gets_a_sound_one() {
    type Damage = fn(&Path);
    let cases: &[(&str, Damage)] = &[
        ("emptied file", |entry| {
            unlock(&entry.join("index.js"));
            fs::write(entry.join("index.js"), "").unwrap();
        }),
        ("truncated file", |entry| {
            unlock(&entry.join("lib/index.js"));
            fs::write(entry.join("lib/index.js"), "module").unwrap();
        }),
        ("edited file of the same size", |entry| {
            unlock(&entry.join("lib/index.js"));
            fs::write(entry.join("lib/index.js"), b"module.exports = () => 2;\n").unwrap();
        }),
        ("missing file", |entry| {
            unlock(entry);
            fs::remove_file(entry.join("index.js")).unwrap();
        }),
        ("missing directory", |entry| {
            unlock(entry);
            unlock(&entry.join("lib"));
            fs::remove_dir_all(entry.join("lib")).unwrap();
        }),
        ("extra file", |entry| {
            unlock(&entry.join("lib"));
            fs::write(entry.join("lib/extra.js"), "").unwrap();
        }),
        ("extra directory", |entry| {
            unlock(entry);
            fs::create_dir(entry.join("extra")).unwrap();
        }),
        ("file replaced by a symlink", |entry| {
            unlock(entry);
            fs::remove_file(entry.join("index.js")).unwrap();
            std::os::unix::fs::symlink("lib/index.js", entry.join("index.js")).unwrap();
        }),
    ];
    for (case, damage) in cases {
        let sandbox = Sandbox::new();
        let (first, _) = sandbox.install(&[]);
        let pristine = installed(&first);
        assert_eq!(pristine.len(), 6, "{case}: {pristine:?}");
        damage(&sandbox.entry());

        let (second, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{case}: {answer}");
        assert_eq!(answer.get("repaired"), None, "{case}: {answer}");

        let (third, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{case}: {answer}");
        assert_eq!(installed(&third), pristine, "{case}");
        let repaired = &answer["repaired"][0];
        assert_eq!(repaired["package"], "victim@1.0.0", "{case}: {answer}");
        assert_eq!(
            repaired["project"].as_str().map(Path::new),
            Some(second.path()),
            "{case}: {answer}"
        );

        let (fourth, answer) = sandbox.install(&[]);
        assert_eq!(installed(&fourth), pristine, "{case}");
        assert_eq!(answer.get("repaired"), None, "{case}: {answer}");
    }
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn an_edit_through_one_projects_node_modules_reaches_at_most_one_more_install() {
    let sandbox = Sandbox::new();
    let (editor, _) = sandbox.install(&[]);
    let pristine = installed(&editor);
    let edited = editor.path().join("node_modules/victim/index.js");
    unlock(&edited);
    fs::write(&edited, "module.exports = 'edited';\n").unwrap();

    sandbox.install(&[]);
    let (next, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(installed(&next), pristine);
    assert_eq!(
        fs::read_to_string(&edited).unwrap(),
        "module.exports = 'edited';\n"
    );
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn a_store_entry_npms_cache_lacks_is_asked_for_again_once_it_is_damaged_or_copied_without_mtimes() {
    for (case, contents) in [
        ("emptied", ""),
        ("new mtime", "module.exports = require('./lib');\n"),
    ] {
        let sandbox = Sandbox::new();
        sandbox.install(&[]);
        unlock(&sandbox.entry().join("index.js"));
        fs::write(sandbox.entry().join("index.js"), contents).unwrap();
        fs::remove_dir_all(sandbox.cache.path().join("_cacache")).unwrap();
        sandbox.install(&[]);
        assert_eq!(
            store_entry_dirs(sandbox.store.path()),
            Vec::<PathBuf>::new(),
            "{case}"
        );

        let (project, answer) = sandbox.install(&["--prefetch"]);
        assert_eq!(answer["status"], "prefetch", "{case}: {answer}");
        assert_eq!(
            answer["repaired"][0]["package"], "victim@1.0.0",
            "{case}: {answer}"
        );
        assert!(!project.path().join("node_modules").exists(), "{case}");
    }
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn a_store_without_records_keeps_the_fast_path_and_is_compared_with_npms_cache() {
    for damaged in [false, true] {
        let sandbox = Sandbox::new();
        let (first, _) = sandbox.install(&[]);
        let pristine = installed(&first);
        let entry = sandbox.entry();
        forget_entry_records(sandbox.store.path());
        if damaged {
            unlock(&entry.join("index.js"));
            fs::write(entry.join("index.js"), "").unwrap();
        }

        let (_, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "damaged={damaged}: {answer}");
        assert_eq!(
            entry_records(sandbox.store.path()).len(),
            1,
            "damaged={damaged}"
        );

        let (after, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "damaged={damaged}: {answer}");
        assert_eq!(installed(&after), pristine, "damaged={damaged}");
        assert_eq!(
            answer.get("repaired").is_some(),
            damaged,
            "damaged={damaged}: {answer}"
        );
    }
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn the_first_install_after_a_power_loss_replaces_what_was_not_synced() {
    use std::os::unix::fs::MetadataExt as _;

    let sandbox = Sandbox::new();
    let (first, _) = sandbox.install(&[]);
    let pristine = installed(&first);
    let sync_dir = sandbox.store.path().join("v2/sync");
    let files_in = |dir: &Path| -> Vec<_> {
        fs::read_dir(dir)
            .unwrap()
            .map(|file| file.unwrap().file_name())
            .collect()
    };
    assert_eq!(
        files_in(&sync_dir),
        ["confirmed"],
        "synced after npm exited"
    );

    let file = sandbox.entry().join("index.js");
    let before = fs::metadata(&file).unwrap();
    unlock(&file);
    fs::write(&file, vec![0; usize::try_from(before.len()).unwrap()]).unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    fs::remove_file(sync_dir.join("confirmed")).unwrap();
    fs::write(sync_dir.join("boot-that-lost-power"), "").unwrap();

    let (rebooted, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(installed(&rebooted), pristine);
    assert!(answer.get("repaired").is_none(), "{answer}");
    assert_eq!(files_in(&sync_dir), ["confirmed"], "settled");

    let unpacked_again = fs::metadata(sandbox.entry()).unwrap().ino();
    let (next, _) = sandbox.install(&[]);
    assert_eq!(installed(&next), pristine);
    assert_eq!(fs::metadata(sandbox.entry()).unwrap().ino(), unpacked_again);
}

#[cfg(unix)]
#[test]
fn the_entry_check_runs_once_npm_has_exited() {
    use std::process::Stdio;

    let sandbox = Sandbox::new();
    let (first, _) = sandbox.install(&[]);
    let pristine = installed(&first);
    let damaged = sandbox.entry().join("index.js");
    unlock(&damaged);
    fs::write(&damaged, "").unwrap();

    let project = sandbox.project();
    let fast_path = sandbox.fast_path(&project, &[]);
    let mut npm = Command::new("sh");
    npm.args(["-c", "\"$@\"; read -r _", "sh"])
        .arg(fast_path.get_program())
        .args(fast_path.get_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    for (name, value) in fast_path.get_envs() {
        match value {
            Some(value) => npm.env(name, value),
            None => npm.env_remove(name),
        };
    }
    let mut npm = npm
        .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
        .env(ENTRY_CHECK_IDLE_ENV, "1")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_for("the install", &|| {
        project.path().join("node_modules/victim").is_dir()
    });
    std::thread::sleep(Duration::from_millis(300));
    let store = Store::new(sandbox.store.path());
    let repairs_before_exit = store.logged_repairs().len();
    drop(npm.stdin.take());
    npm.wait().unwrap();
    assert_eq!(repairs_before_exit, 0, "the check ran before npm exited");

    wait_for("the repair", &|| {
        damaged.metadata().is_ok_and(|m| m.len() > 0)
    });
    let (after, _) = sandbox.install(&[]);
    assert_eq!(installed(&after), pristine);
}

#[cfg(all(unix, debug_assertions))]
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

#[cfg(all(unix, debug_assertions))]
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
    for (state, is_shutdown) in [("stopping", true), ("running", !cfg!(target_os = "linux"))] {
        fs::write(&systemctl, format!("#!/bin/sh\necho {state}\n")).unwrap();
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
        assert_eq!(sync_dir.join("confirmed").exists(), is_shutdown, "{state}");
        assert_eq!(
            sync_dir.join("boot-this-boot").exists(),
            !is_shutdown,
            "{state}"
        );
    }
}

#[cfg(unix)]
#[test]
fn an_entry_check_does_not_inherit_the_terminal_progress_is_drawn_on() {
    use std::{process::Stdio, sync::mpsc};

    let sandbox = Sandbox::new();
    sandbox.install(&[]);

    let project = sandbox.project();
    let fast_path = sandbox.fast_path(&project, &["--progress-fd", "3"]);
    let mut npm = Command::new("sh");
    npm.args(["-c", "\"$@\" 3>&1 >/dev/null", "sh"])
        .arg(fast_path.get_program())
        .args(fast_path.get_args())
        .stdout(Stdio::piped());
    for (name, value) in fast_path.get_envs() {
        match value {
            Some(value) => npm.env(name, value),
            None => npm.env_remove(name),
        };
    }
    let npm = npm
        .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
        .env(ENTRY_CHECK_IDLE_ENV, "600000")
        .spawn()
        .unwrap();
    let (send, output) = mpsc::channel();
    std::thread::spawn(move || send.send(npm.wait_with_output()));
    let out = output
        .recv_timeout(Duration::from_secs(30))
        .expect("the check holds the progress descriptor open");
    assert_ok(&out.unwrap(), "fast-path with a progress descriptor");
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn a_check_killed_at_any_step_leaves_a_store_the_next_install_can_use() {
    for step in ["check-set-aside", "ingest-staged", "ingest-finalized"] {
        let sandbox = Sandbox::new();
        let (first, _) = sandbox.install(&[]);
        let pristine = installed(&first);
        let entry = sandbox.entry();
        unlock(&entry.join("index.js"));
        fs::write(entry.join("index.js"), "").unwrap();

        let project = sandbox.project();
        let out = sandbox
            .fast_path(&project, &[])
            .env("NPM_REFLINK_TEST_FAULT", step)
            .output()
            .unwrap();
        assert_ok(&out, step);
        assert!(!entry.exists(), "{step}: the check died before its repair");

        let (after, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{step}: {answer}");
        assert_eq!(installed(&after), pristine, "{step}");
        assert_eq!(
            answer["repaired"][0]["package"], "victim@1.0.0",
            "{step}: the notice survives: {answer}"
        );
    }
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn an_entry_too_damaged_to_link_is_repaired_even_when_the_run_fails() {
    let sandbox = Sandbox::new();
    let (first, _) = sandbox.install(&[]);
    let pristine = installed(&first);
    let entry = sandbox.entry();
    unlock(&entry);
    std::os::unix::fs::symlink("nowhere", entry.join("dangling")).unwrap();

    let project = sandbox.project();
    let may_clone_whole_folders =
        entry.starts_with(sandbox.store.path().join("v2/writable-packages"));
    let out = sandbox.fast_path(&project, &[]).output().unwrap();
    let installed_damage = out.status.success();
    assert!(!installed_damage || may_clone_whole_folders);
    assert_eq!(
        project.path().join("node_modules").exists(),
        installed_damage
    );

    let (after, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(installed(&after), pristine);
}
