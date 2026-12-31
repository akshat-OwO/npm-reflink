use super::*;

fn fast_path_install(h: &Harness, dir: &Path, fault: &str) -> Output {
    let (node, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");
    let mut cmd = fast_path_cli_cmd(
        dir,
        &h.tmp.path().join("store"),
        &dir.with_extension("cache"),
        h.tmp.path(),
        Some((&node, &npm_dir)),
        &["--command", "install"],
        true,
    );
    cmd.env("HOME", h.tmp.path().join("home"))
        .env("NPM_REFLINK_TEST_FAULT", fault);
    cmd.output().unwrap()
}

#[test]
fn in_place_update_rolls_back_when_the_hidden_lockfile_fails() {
    if !assert_npm_available() || !cfg!(debug_assertions) {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    let warm = h.dir("rollback-warm");
    write_project(&warm, &new);
    h.npm(&warm, true, &["ci"]);
    for strategy in [Strategy::Hoisted, Strategy::Linked] {
        if expect(strategy) != Expect::InPlace {
            continue;
        }
        let label = match strategy {
            Strategy::Hoisted | Strategy::Shallow => "rollback",
            Strategy::Linked => "rollback-linked",
        };
        let dir = h.dir_for(label, strategy);
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        add_build_output(&dir);
        write_project(&dir, &new);
        let before = snapshot_tree(&dir.join("node_modules"));
        assert!(
            before.keys().any(|rel| rel.starts_with(".bin/")),
            "{label}: the tree links commands"
        );

        let failed = fast_path_install(&h, &dir, "in-place-hidden-lockfile=ENOSPC");
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{label}:\n{stderr}");
        assert!(
            stderr.contains("injected fault") && failed.stdout.is_empty(),
            "{label}: the run fails at the Hidden Lockfile, without an answer:\n{stderr}"
        );
        assert_eq!(
            snapshot_tree(&dir.join("node_modules")),
            before,
            "{label}: node_modules must be left as it was"
        );

        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        write_project(&vanilla, &old);
        h.npm(&vanilla, false, &["ci"]);
        add_build_output(&vanilla);
        write_project(&vanilla, &new);
        h.npm(&vanilla, false, &["install"]);
        add_build_output(&dir);
        let step = match strategy {
            Strategy::Hoisted | Strategy::Shallow => "no-exchange,swap-aside@2",
            Strategy::Linked => "bin-linked@3",
        };
        let killed = fast_path_install(&h, &dir, step);
        assert_eq!(
            killed.status.code(),
            Some(86),
            "{label}: the update is killed at {step}:\n{}",
            String::from_utf8_lossy(&killed.stderr)
        );
        h.npm(&dir, true, &["install"]);
        assert_projects_match(&vanilla, &dir);
        assert_eq!(
            reflink_temps(&dir),
            Vec::<String>::new(),
            "{label}: the next install clears what the killed one left"
        );
    }
}

#[test]
fn killing_npm_itself_leaves_a_tree_the_next_install_completes() {
    if !assert_npm_available() || !cfg!(debug_assertions) {
        return;
    }
    let h = Harness::new();
    let files = h.project_files("gen", NEW);
    let vanilla = h.dir("npm-killed-vanilla");
    write_project(&vanilla, &files);
    h.npm(&vanilla, false, &["ci"]);
    let warm = h.dir("npm-killed-warm");
    write_project(&warm, &files);
    h.npm(&warm, true, &["ci"]);
    for (label, fast_path, fault) in [
        ("fast-path", "1", "workspaces-published=KILL_NPM"),
        ("extract-hook", "0", "extract-staged@2=KILL_NPM"),
        ("extract-hook-and-worker", "0", "extract-staged@2=KILL_BOTH"),
    ] {
        let dir = h.dir(&format!("npm-killed-{label}"));
        write_project(&dir, &files);
        let killed = h
            .npm_cmd(&dir, true)
            .env("NPM_REFLINK_FAST_PATH", fast_path)
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .arg("ci")
            .output()
            .unwrap();
        assert!(
            !killed.status.success() && dir.join("node_modules").is_dir(),
            "{label}: npm dies with the install under way:\n{}",
            String::from_utf8_lossy(&killed.stderr)
        );
        h.npm(&dir, true, &["install"]);
        assert_projects_match(&vanilla, &dir);
        assert_eq!(
            find_all_leftovers(&dir),
            Vec::<String>::new(),
            "{label}: the next install clears what the killed one left"
        );
    }
}

const STAGING_TAG: &str = "0123456789abcdef0123456789abcdef";

fn reflink_temps(dir: &Path) -> Vec<String> {
    let mut out = find_all_leftovers(dir);
    out.retain(|rel| rel.contains(".npm-reflink-tmp-") || rel.contains(".npm-reflink-old-"));
    out
}

fn find_all_leftovers(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".npm-reflink-") {
                let rel = path.strip_prefix(root).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn read_or_kill<R: Send + 'static>(
    child: &mut Child,
    stdout: BufReader<ChildStdout>,
    log: &Path,
    label: &str,
    read: impl FnOnce(BufReader<ChildStdout>) -> io::Result<R> + Send + 'static,
) -> R {
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let _ = tx.send(read(stdout));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(30)) {
        Ok(res) => {
            reader.join().unwrap();
            res.unwrap()
        }
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            panic!(
                "{label}: timed out reading the run's output ({err}):\n{}",
                fs::read_to_string(log).unwrap_or_default()
            );
        }
    }
}

fn read_all(mut stdout: BufReader<ChildStdout>) -> io::Result<String> {
    let mut answer = String::new();
    stdout.read_to_string(&mut answer).map(|_| answer)
}

#[test]
fn post_resolve_run_publishes_only_once_granted() {
    use std::{
        io::{BufRead as _, Write as _},
        process::Stdio,
    };

    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    let lock = new
        .iter()
        .find(|(rel, _)| rel == "package-lock.json")
        .map(|(_, text)| text.clone())
        .unwrap();
    let warm = h.dir("grant-warm");
    write_project(&warm, &new);
    h.npm(&warm, true, &["ci"]);
    let (node, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");
    for grant in [false, true] {
        let label = if grant { "granted" } else { "refused" };
        let dir = h.dir(label);
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        write_project(&dir, &manifest_only(&new));
        let before = snapshot_tree(&dir.join("node_modules"));
        let log = dir.with_extension("stderr");
        let mut child = fast_path_cli_cmd(
            &dir,
            &h.tmp.path().join("store"),
            &dir.with_extension("cache"),
            h.tmp.path(),
            Some((&node, &npm_dir)),
            &[
                "--command",
                "install",
                "--resolved-lockfile-stdin",
                "--staging-tag",
                STAGING_TAG,
            ],
            true,
        )
        .env("HOME", h.tmp.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
        let marker = format!(".npm-reflink-tmp-{}-{STAGING_TAG}", child.id());
        let mut stdin = child.stdin.take().unwrap();
        write!(stdin, "{}\n{lock}", lock.len()).unwrap();
        stdin.flush().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = || fs::read_to_string(&log).unwrap_or_default();
        let (asked, announced, stdout) =
            read_or_kill(&mut child, stdout, &log, label, |mut stdout| {
                let mut announced = Vec::new();
                loop {
                    let mut line = String::new();
                    let n = stdout.read_line(&mut line)?;
                    if n == 0 || !line.starts_with("{\"notice\":\"staging\"") {
                        return Ok((line, announced, stdout));
                    }
                    announced.push(line);
                }
            });
        assert_eq!(
            asked,
            "{\"notice\":\"publishing\"}\n",
            "{label}: the run asks first:\n{}",
            stderr()
        );
        let announced: Vec<String> = announced
            .iter()
            .map(|line| {
                let notice: Value = serde_json::from_str(line).unwrap();
                notice["path"].as_str().unwrap().to_owned()
            })
            .collect();
        assert!(
            !announced.is_empty()
                && announced
                    .iter()
                    .all(|rel| rel.starts_with(&format!("node_modules{marker}"))),
            "{label}: each staging tree is announced beside node_modules: {announced:?}"
        );
        assert_eq!(
            reflink_temps(&dir),
            announced,
            "{label}: the run created only the staging trees it announced"
        );
        assert_eq!(
            snapshot_tree(&dir.join("node_modules")),
            before,
            "{label}: nothing changes in node_modules before the grant"
        );
        if grant {
            stdin.write_all(b"{\"publish\":true}\n").unwrap();
        }
        drop(stdin);
        let answer = read_or_kill(&mut child, stdout, &log, label, read_all);
        let status = child.wait().unwrap();
        let stderr = stderr();
        if grant {
            assert!(status.success(), "{label}:\n{stderr}");
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(answer["status"], "done", "{label}:\n{stderr}");
            assert!(
                stderr.contains("post-resolve: publication granted in ")
                    && dir.join("node_modules/added").is_dir()
                    && !dir.join("node_modules/gone").exists(),
                "{label}: the run updates the tree:\n{stderr}"
            );
        } else {
            assert_eq!(status.code(), Some(1), "{label}:\n{stderr}");
            assert!(
                answer.is_empty() && stderr.contains("post-resolve: publication refused in "),
                "{label}: the run ends without an answer:\n{answer}\n{stderr}"
            );
            assert_eq!(
                snapshot_tree(&dir.join("node_modules")),
                before,
                "{label}: node_modules must be left as it was"
            );
        }
        assert_eq!(
            reflink_temps(&dir),
            Vec::<String>::new(),
            "{label}: the run removes its staging trees"
        );
    }

    let dir = h.dir("noop-compact-hidden");
    write_project(&dir, &old);
    h.npm(&dir, true, &["ci"]);
    let old_lock = old
        .iter()
        .find(|(rel, _)| rel == "package-lock.json")
        .map(|(_, text)| text.clone())
        .unwrap();
    fs::remove_file(dir.join("package-lock.json")).unwrap();
    let hidden_path = dir.join("node_modules/.package-lock.json");
    let installed_hidden = fs::read_to_string(&hidden_path).unwrap();
    let parsed_hidden: Value = serde_json::from_str(&installed_hidden).unwrap();
    let compact_hidden = serde_json::to_string(&parsed_hidden).unwrap();
    fs::write(&hidden_path, &compact_hidden).unwrap();
    for grant in [false, true] {
        let label = if grant {
            "granted no-op"
        } else {
            "refused no-op"
        };
        let log = dir.with_extension("stderr");
        let mut child = fast_path_cli_cmd(
            &dir,
            &h.tmp.path().join("store"),
            &dir.with_extension("cache"),
            h.tmp.path(),
            Some((&node, &npm_dir)),
            &["--command", "install", "--resolved-lockfile-stdin"],
            true,
        )
        .env("HOME", h.tmp.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        write!(stdin, "{}\n{old_lock}", old_lock.len()).unwrap();
        stdin.flush().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (asked, stdout) = read_or_kill(&mut child, stdout, &log, label, |mut stdout| {
            let mut line = String::new();
            stdout.read_line(&mut line)?;
            Ok((line, stdout))
        });
        let stderr = || fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            asked,
            "{\"notice\":\"publishing\"}\n",
            "{label}: the run asks first:\n{}",
            stderr()
        );
        assert_eq!(
            fs::read_to_string(&hidden_path).unwrap(),
            compact_hidden,
            "{label}: the Hidden Lockfile stays as it was before the grant"
        );
        if grant {
            stdin.write_all(b"{\"publish\":true}\n").unwrap();
        }
        drop(stdin);
        let answer = read_or_kill(&mut child, stdout, &log, label, read_all);
        let status = child.wait().unwrap();
        let stderr = stderr();
        let hidden = fs::read_to_string(&hidden_path).unwrap();
        if grant {
            assert!(status.success(), "{label}:\n{stderr}");
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(answer["status"], "noop", "{label}:\n{stderr}");
            assert_eq!(hidden, installed_hidden, "{label}: npm's format is back");
        } else {
            assert_eq!(status.code(), Some(1), "{label}:\n{stderr}");
            assert_eq!(
                (answer.as_str(), hidden),
                ("", compact_hidden.clone()),
                "{label}: the run ends without an answer or a write"
            );
        }
    }
}

#[test]
fn post_resolve_never_reifies_over_a_run_that_stopped_publishing() {
    if !assert_npm_available() || !cfg!(debug_assertions) {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = manifest_only(&h.project_files("gen-new", NEW));
    let vanilla = h.dir("stopped-vanilla");
    write_project(&vanilla, &old);
    h.npm(&vanilla, false, &["ci"]);
    write_project(&vanilla, &new);
    let plain = h.npm(&vanilla, false, &["install"]);

    let rolled_back = h.dir("stopped-rolled-back");
    let stopped = h.dir("stopped-committed");
    let slow = h.dir("stopped-slow");
    for dir in [&rolled_back, &stopped, &slow] {
        write_project(dir, &old);
        h.npm(dir, true, &["ci"]);
        write_project(dir, &new);
    }
    let npm_with_fault = |dir: &Path, fault: &str| {
        h.npm_cmd(dir, true)
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .arg("install")
            .output()
            .unwrap()
    };

    let fast = h
        .npm_cmd(&slow, true)
        .env("NPM_REFLINK_TIMEOUT_MS", "3000")
        .env("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS", "5000")
        .arg("install")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&fast.stderr);
    assert!(
        fast.status.success()
            && stderr.contains("post-resolve: publication granted in ")
            && stderr.contains("test delay: NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS=5000")
            && post_resolved(&stderr),
        "the granted run outlives the timeout and installs the tree:\n{stderr}"
    );
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "summary");
    assert_projects_match(&vanilla, &slow);

    let fast = npm_with_fault(&rolled_back, "in-place-hidden-lockfile=ENOSPC");
    let stderr = String::from_utf8_lossy(&fast.stderr);
    assert!(
        fast.status.success()
            && stderr.contains(
                "post-resolve fast-path: fallback: fast-path exited with status 1, rolled back"
            )
            && !stderr.contains("post-resolve fast-path: status="),
        "the rolled-back run declines and npm installs:\n{stderr}"
    );
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "summary");
    assert_projects_match(&vanilla, &rolled_back);

    let lock_before = fs::read_to_string(stopped.join("package-lock.json")).unwrap();
    let fast = npm_with_fault(&stopped, "in-place-committed");
    let stderr = String::from_utf8_lossy(&fast.stderr);
    assert!(
        !fast.status.success()
            && stderr.contains("the Fast-Path Install stopped while it updated node_modules")
            && stderr.contains("fast-path exited with status 86")
            && !stderr.contains("post-resolve fast-path: fallback"),
        "the install fails without npm's reify:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(stopped.join("package-lock.json")).unwrap(),
        lock_before,
        "package-lock.json is left alone"
    );
    h.npm(&stopped, true, &["install"]);
    assert_projects_match(&vanilla, &stopped);
}

#[test]
fn post_resolve_removes_what_a_run_it_ended_staged() {
    if !assert_npm_available() || !cfg!(debug_assertions) {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = manifest_only(&h.project_files("gen-new", NEW));
    let warm = h.dir("ended-warm");
    write_project(&warm, &new);
    h.npm(&warm, true, &["install"]);
    for (label, strategy) in [
        ("ended", Strategy::Hoisted),
        ("ended-linked", Strategy::Linked),
    ] {
        if !resolves_with_fast_path(strategy) {
            continue;
        }
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
        for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, &old);
            h.npm(dir, is_hooked, &["ci"]);
            write_project(dir, &new);
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h
            .npm_cmd(&hooked, true)
            .env("NPM_REFLINK_TIMEOUT_MS", "3000")
            .env("NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS", "60000")
            .arg("install")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert_eq!(
            reflink_temps(&hooked),
            Vec::<String>::new(),
            "{label}: no staging tree is left:\n{stderr}"
        );
        assert!(
            fast.status.success()
                && stderr.contains("test delay: NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS")
                && stderr.contains(
                    "post-resolve fast-path: fallback: fast-path timed out after 3000 ms"
                )
                && stderr.contains("post-resolve fast-path: removing ")
                && !stderr.contains("post-resolve: publication granted"),
            "{label}: the hook ends the run, removes its staging trees and npm installs:\n{stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
        assert_projects_match(&vanilla, &hooked);
    }
}
