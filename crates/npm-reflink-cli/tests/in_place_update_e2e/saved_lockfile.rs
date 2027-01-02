use super::*;

#[test]
fn install_restores_the_version_and_key_order_npm_saves() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let mut files = h.project_files("gen-saved", &[("keep", "^1.0.0"), ("holder", "^1.0.0")]);
    let (_, lock) = files
        .iter_mut()
        .find(|(rel, _)| rel == "package-lock.json")
        .unwrap();
    let by_npm = lock.clone();
    let mut outdated: Value = serde_json::from_str(lock).unwrap();
    outdated["version"] = json!("0.9.0");
    *lock = format!("{outdated:#}\n");
    let outdated = lock.clone();

    for (case, steps) in [
        (
            "kept",
            &[
                (&["ci"][..], "done", &outdated),
                (&["install", "--no-save"], "noop", &outdated),
                (&["install"], "noop", &by_npm),
            ][..],
        ),
        (
            "saved",
            &[
                (&["install"], "done", &by_npm),
                (&["install"], "noop", &by_npm),
            ],
        ),
    ] {
        let vanilla = h.dir(&format!("{case}-vanilla"));
        let hooked = h.dir(&format!("{case}-hooked"));
        for dir in [&vanilla, &hooked] {
            write_project(dir, &files);
        }
        for (args, status, saved) in steps {
            let plain = h.npm(&vanilla, false, args);
            let fast = h.npm(&hooked, true, args);
            let stderr = String::from_utf8_lossy(&fast.stderr);
            assert!(
                stderr.contains(&format!("[npm-reflink] fast-path status={status}")),
                "{case} {args:?}: {stderr}"
            );
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case} {args:?}");
            let lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
            assert_eq!(&lock, *saved, "npm after {case} {args:?}");
            assert_projects_match(&vanilla, &hooked);
        }
    }
}

#[test]
fn hidden_lockfile_preserves_unknown_top_level_keys_and_refreshes_descriptive_fields() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let mut files = h.project_files("gen-meta", &[("keep", "^1.0.0"), ("holder", "^1.0.0")]);
    let (_, lock_text) = files
        .iter_mut()
        .find(|(rel, _)| rel == "package-lock.json")
        .unwrap();
    let mut lock_json: Value = serde_json::from_str(lock_text).unwrap();
    lock_json["zzz"] = json!(1);
    lock_json["aaa"] = json!({ "b": 1, "a": 2 });
    *lock_text = serde_json::to_string_pretty(&lock_json).unwrap() + "\n";

    let vanilla = h.dir("meta-vanilla");
    let hooked = h.dir("meta-hooked");
    for dir in [&vanilla, &hooked] {
        write_project(dir, &files);
    }

    let run_step = |label: &str, args: &[&str], expected_status: &str| {
        let plain = h.npm(&vanilla, false, args);
        let fast = h.npm(&hooked, true, args);
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            stderr.contains(&format!("[npm-reflink] fast-path status={expected_status}")),
            "{label} {args:?}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label} {args:?}");
        assert_projects_match(&vanilla, &hooked);
    };

    run_step("ci-unknown-keys", &["ci"], "done");
    let hidden: Value = serde_json::from_str(
        &fs::read_to_string(hooked.join("node_modules/.package-lock.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(hidden["zzz"], json!(1));
    assert_eq!(hidden["aaa"], json!({ "a": 2, "b": 1 }));

    let edit_both = |edit: &dyn Fn(&mut Value)| {
        for dir in [&vanilla, &hooked] {
            let path = dir.join("package-lock.json");
            let mut lock: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            edit(&mut lock);
            fs::write(path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
        }
    };

    edit_both(&|lock| {
        lock["zzz"] = json!(2);
        let keep = lock["packages"]["node_modules/keep"]
            .as_object_mut()
            .unwrap();
        keep.insert("engines".to_owned(), json!({ "a": "1", "b": "2" }));
        keep.insert("license".to_owned(), json!("Apache-2.0"));
        keep.insert(
            "funding".to_owned(),
            json!({ "url": "https://example.com" }),
        );
        keep.insert("deprecated".to_owned(), json!("use something else"));
        keep.insert(
            "os".to_owned(),
            json!(["linux", "darwin", "win32", "freebsd"]),
        );
        keep.insert("cpu".to_owned(), json!(["x64", "arm64", "arm", "ia32"]));
        keep.insert("acceptDependencies".to_owned(), json!({ "x": "1.0.0" }));
        lock["packages"]["node_modules/holder"]
            .as_object_mut()
            .unwrap()
            .remove("license");
    });
    run_step("noop-nosave-refresh", &["install", "--no-save"], "noop");

    edit_both(&|lock| {
        lock.as_object_mut().unwrap().remove("zzz");
        lock["packages"]["node_modules/keep"]["engines"] = json!({ "c": "3" });
    });
    run_step("noop-install-refresh", &["install"], "noop");
    run_step("noop-install-steady", &["install"], "noop");
}

#[test]
fn install_respects_format_package_lock_false() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = h.project_files("gen-fmt", &[("keep", "^1.0.0"), ("holder", "^1.0.0")]);

    for (case, steps) in [
        (
            "ci-then-noop",
            &[
                (&["ci"][..], "done", false),
                (&["install", "--no-save"], "noop", false),
                (&["install"], "noop", true),
                (&["install"], "noop", true),
            ][..],
        ),
        (
            "fresh-install",
            &[
                (&["install"][..], "done", true),
                (&["install"], "noop", true),
            ][..],
        ),
    ] {
        let vanilla = h.dir(&format!("{case}-vanilla"));
        let hooked = h.dir(&format!("{case}-hooked"));
        for dir in [&vanilla, &hooked] {
            write_project(dir, &files);
            let npmrc_path = dir.join(".npmrc");
            let mut npmrc = fs::read_to_string(&npmrc_path).unwrap();
            npmrc.push_str("format-package-lock=false\n");
            fs::write(npmrc_path, npmrc).unwrap();
        }
        for (args, expected_status, expect_compact) in steps {
            let plain = h.npm(&vanilla, false, args);
            let fast = h.npm(&hooked, true, args);
            let stderr = String::from_utf8_lossy(&fast.stderr);
            assert!(
                stderr.contains(&format!("[npm-reflink] fast-path status={expected_status}")),
                "{case} {args:?}: {stderr}"
            );
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case} {args:?}");
            let lock = fs::read_to_string(hooked.join("package-lock.json")).unwrap();
            assert_eq!(!lock.contains('\n'), *expect_compact, "{case} {args:?}");
            let hidden =
                fs::read_to_string(hooked.join("node_modules/.package-lock.json")).unwrap();
            assert!(hidden.contains('\n'), "{case} {args:?}");
            assert_projects_match(&vanilla, &hooked);
        }
    }
}
