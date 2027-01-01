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
