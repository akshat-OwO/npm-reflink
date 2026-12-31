use super::*;

const MANIFEST: &str = r#"{
  "name": "hosted-url",
  "version": "1.0.0",
  "dependencies": {
    "hosted": "https://github.com/fixture/hosted.git#v1.0"
  }
}
"#;

#[test]
fn github_urls_take_the_fast_path() {
    if skip() {
        return;
    }
    let mut f = Fixture::new();
    f.package_json = MANIFEST.to_owned();
    let locked = vanilla_lockfile(&f, "locked");
    let locked = fs::read_to_string(locked.join("package-lock.json")).unwrap();
    let (before, listed) = locked.split_once("\"resolved\": \"git+").unwrap();
    let (_, after) = listed.split_once('#').unwrap();

    let mut cases = vec![("ssh", "git+ssh://git@github.com/fixture/hosted.git", "ci")];
    if npm_major_version().unwrap_or(0) >= 12 {
        cases.push((
            "https",
            "git+https://github.com/fixture/hosted.git",
            "install",
        ));
    }
    for (case, resolved, command) in cases {
        let project = |label: &str| {
            let dir = f.project(&format!("{case}-{label}"), true);
            let lock = format!("{before}\"resolved\": \"{resolved}#{after}");
            fs::write(dir.join("package-lock.json"), lock).unwrap();
            dir
        };
        f.hooked(&project("recorded"), PRIVATE, &[]);
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        for (command, status) in [(command, "done"), ("install", "noop")] {
            f.vanilla(&vanilla, &[command]);
            let out = f
                .hooked_args_cmd(&hooked, PRIVATE, &[], &[command])
                .output()
                .unwrap();
            assert_ok(&out, "hooked npm");
            let log = stderr_str(&out);
            assert!(
                log.contains(&format!("fast-path status={status} ")),
                "{case} {command}: {log}"
            );
            assert_project_matches(&vanilla, &hooked);
        }
    }
}

#[test]
fn github_urls_without_a_record_are_prepared_after_npm_resolves() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    for (label, flags) in [("no-lockfile", &[][..]), ("no-save", &["--no-save"])] {
        let log = install_both(&f, label, &[MANIFEST], PRIVATE, flags).log;
        assert!(
            log.contains("post-resolve fast-path: status=done")
                && log.contains(", 1 Git prepared, "),
            "{label}: {log}"
        );
    }
}

#[test]
fn unchecked_git_integrities_are_reported_in_the_order_npm_unpacks() {
    if skip() {
        return;
    }
    let mut f = Fixture::new();
    let locked = vanilla_lockfile(&f, "locked");
    let lock = fs::read_to_string(locked.join("package-lock.json")).unwrap();
    let mut lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
    let integrity = lock["packages"]["node_modules/hosted"]["integrity"].clone();
    lock["packages"]["node_modules/git-tool"]["integrity"] = integrity;
    let mut manifest: serde_json::Value = serde_json::from_str(&f.package_json).unwrap();
    let tool = manifest["dependencies"]["git-tool"].clone();
    let member = json!({ "name": "w", "version": "1.0.0", "dependencies": { "git-tool": tool } });
    manifest["workspaces"] = json!(["w"]);
    f.package_json = manifest.to_string();
    let packages = &mut lock["packages"];
    packages[""]["workspaces"] = json!(["w"]);
    packages["node_modules/w"] = json!({ "resolved": "w", "link": true });
    packages["w"] = member.clone();
    packages["w/node_modules/git-tool"] = packages["node_modules/git-tool"].clone();
    let sorted = format!("{lock:#}\n");
    let packages = lock["packages"].as_object_mut().unwrap();
    let hosted = packages.remove("node_modules/hosted").unwrap();
    let listed_first = format!("\"node_modules/hosted\": {hosted},\n\"node_modules/git-tool\":");
    let reversed = format!("{lock:#}\n").replace("\"node_modules/git-tool\":", &listed_first);
    let project = |label: &str, lock: &str| {
        let dir = f.project(label, true);
        fs::write(dir.join("package-lock.json"), lock).unwrap();
        fs::create_dir(dir.join("w")).unwrap();
        fs::write(dir.join("w/package.json"), member.to_string()).unwrap();
        dir
    };
    f.hooked(&project("recorded", &sorted), PRIVATE, &[]);
    let unchecked = |out: &Output| -> Vec<String> {
        npm_warnings(out)
            .into_iter()
            .filter(|line| line.contains("skipping integrity check"))
            .collect()
    };
    let mut orders = Vec::new();
    for (case, lock) in [("sorted", &sorted), ("reversed", &reversed)] {
        let vanilla = project(&format!("{case}-vanilla"), lock);
        let expected = f.vanilla(&vanilla, &["ci"]);
        let out = f.hooked(&project(&format!("{case}-hooked"), lock), PRIVATE, &[]);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done "), "{case}: {log}");
        assert_eq!(npm_warnings(&out), npm_warnings(&expected), "{case}: {log}");
        orders.push(unchecked(&expected));
    }
    let [sorted, reversed] = &orders[..] else {
        panic!("{orders:?}");
    };
    assert_eq!(sorted.len(), 3, "{orders:?}");
    assert_ne!(sorted[0], sorted[1], "{orders:?}");
    assert_eq!([&sorted[1], &sorted[0]], [&reversed[0], &reversed[1]]);
}
