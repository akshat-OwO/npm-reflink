use super::*;

pub(super) const TARBALL: Net = Net {
    tarball: true,
    git: true,
};

pub(super) struct Installed {
    pub(super) vanilla: PathBuf,
    pub(super) hooked: PathBuf,
    pub(super) log: String,
    pub(super) npm_prepared: usize,
    pub(super) prepared: usize,
}

pub(super) fn install_both(
    f: &Fixture,
    label: &str,
    package_jsons: &[&str],
    net: Net,
    flags: &[&str],
) -> Installed {
    install_both_with(f, label, package_jsons, net, flags, &[])
}

pub(super) fn install_both_with(
    f: &Fixture,
    label: &str,
    package_jsons: &[&str],
    net: Net,
    flags: &[&str],
    hook_env: &[(&str, &str)],
) -> Installed {
    let vanilla = f.project(&format!("{label}-vanilla"), true);
    let hooked = f.project(&format!("{label}-hooked"), true);
    let args = [&["install"], flags].concat();
    let mut last = None;
    for text in package_jsons {
        fs::write(vanilla.join("package.json"), text).unwrap();
        let start = f.prepare_runs();
        let plain = f.vanilla_net_cmd(&vanilla, &args, net).output().unwrap();
        assert_ok(&plain, label);
        fs::write(hooked.join("package.json"), text).unwrap();
        let before = f.prepare_runs();
        let fast = f
            .hooked_args_cmd(&hooked, net, hook_env, &args)
            .output()
            .unwrap();
        assert_ok(&fast, label);
        let log = stderr_str(&fast);
        assert_project_matches(&vanilla, &hooked);
        assert_eq!(
            sorted_warnings(&fast),
            sorted_warnings(&plain),
            "{label}: {log}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {log}");
        last = Some((log, before - start, f.prepare_runs() - before));
    }
    let (log, npm_prepared, prepared) = last.unwrap();
    Installed {
        vanilla,
        hooked,
        log,
        npm_prepared,
        prepared,
    }
}

fn sorted_warnings(out: &Output) -> Vec<String> {
    let mut warnings = npm_warnings(out);
    warnings.sort();
    warnings
}

#[test]
fn installs_npm_resolves_first_take_the_fast_path() {
    if skip() {
        return;
    }
    let f = Fixture::with_deprecated_package();
    let all = f.package_json.as_str();
    let ignore = &["--ignore-scripts"];
    let served = |log: &str| log.contains("post-resolve fast-path: status=done");

    let first = install_both(&f, "first", &[all], PRIVATE, ignore);
    let log = &first.log;
    assert!(served(log), "{log}");
    assert!(
        log.contains("post-resolve fast-path: 1 packages, 2 Git prepared, 0 probed in ")
            || log.contains("post-resolve fast-path: 0 packages, 2 Git prepared, 0 probed in "),
        "{log}"
    );
    assert_eq!(count(log, "hook git miss"), 0, "{log}");
    assert_eq!(first.prepared, first.npm_prepared, "{log}");
    assert_eq!(git_record_count(&f.store), 2, "{log}");

    let assert_warm = |label: &str, flags: &[&str]| {
        let warm = install_both(&f, label, &[all], PRIVATE, flags);
        let log = &warm.log;
        assert!(served(log), "{label}: {log}");
        assert!(
            log.contains("npm warn deprecated reg-dep"),
            "{label}: {log}"
        );
        assert!(
            log.rfind("npm warn deprecated") < log.rfind("npm warn gitignore-fallback")
                || !log.contains("npm warn gitignore-fallback"),
            "npm packs a clone after it unpacked the registry's packages: {label}: {log}"
        );
        assert!(log.contains("hook git keys: 2 in "), "{label}: {log}");
        assert!(log.contains("hook git probes: 1 in "), "{label}: {log}");
        assert_eq!(warm.prepared, 0, "{label}: {log}");
    };
    assert_warm("warm", ignore);
    let record = |label: &str, flags: &[&str], net: Net, records: usize| {
        let project = f.project(label, true);
        let args = [&["install"], flags].concat();
        let out = f
            .hooked_args_cmd(&project, net, &[], &args)
            .output()
            .unwrap();
        assert_ok(&out, label);
        wait_for_git_records(&f.store, records);
        records
    };
    let mut records = 2;
    if active_npm_supports_modern_linked_layout() {
        let linked = &["--ignore-scripts", "--install-strategy=linked"];
        records = record("linked-first", linked, PRIVATE, records + 2);
        assert_warm("linked", linked);
    }

    let without = |name: &str| {
        let mut manifest: serde_json::Value = serde_json::from_str(all).unwrap();
        let dependencies = manifest["dependencies"].as_object_mut().unwrap();
        dependencies.remove(name).unwrap();
        serde_json::to_string_pretty(&manifest).unwrap()
    };
    let added = install_both(&f, "added", &[&without("git-tool"), all], PRIVATE, ignore);
    let log = &added.log;
    assert!(served(log), "{log}");
    assert!(log.contains("in-place update: added=2 "), "{log}");
    assert!(
        log.contains("hook git keys: 1 in "),
        "the kept Git dependency needs no key: {log}"
    );

    let beside_tool = install_both(
        &f,
        "beside-tool",
        &[&without("hosted"), all],
        PRIVATE,
        ignore,
    );
    let log = &beside_tool.log;
    assert!(served(log), "{log}");
    let command = beside_tool
        .vanilla
        .join("node_modules/git-tool/dist/cli.js");
    let changed = usize::from(!command.exists());
    assert!(
        log.contains(&format!("in-place update: added=1 changed={changed} ")),
        "{log}"
    );

    let moved = install_both(&f, "moved", &[all], TARBALL, ignore);
    let log = &moved.log;
    assert!(served(log), "{log}");
    assert!(
        log.contains("git prepared tarball node_modules/hosted"),
        "{log}"
    );
    assert_eq!(moved.prepared, 0, "{log}");
    records += 1;
    assert_eq!(git_record_count(&f.store), records, "{log}");
    for project in [&moved.vanilla, &moved.hooked] {
        assert!(!project.join("node_modules/hosted/extra.txt").exists());
    }

    if npm_major_version().unwrap_or(0) < 12 {
        records = record("scripts-first", &[], PRIVATE, records + 2);
        records = record("scripts-tarball", &[], TARBALL, records + 1);
        assert_eq!(git_record_count(&f.store), records);
        let scripts = install_both(&f, "scripts", &[all], PRIVATE, &[]);
        let log = &scripts.log;
        assert!(
            log.contains(
                "post-resolve fast-path: fallback: status=fallback reason=post-resolve-scripts"
            ),
            "{log}"
        );
        assert!(
            !log.contains("hook git probes: "),
            "a script runs whichever source the host has: {log}"
        );
        assert!(
            scripts
                .hooked
                .join("node_modules/git-tool/built.txt")
                .is_file()
        );
    }
}

#[test]
fn an_unchanged_tree_with_git_dependencies_needs_no_git_keys() {
    if skip() {
        return;
    }
    let f = Fixture::with_deprecated_package();
    let mut manifest: serde_json::Value = serde_json::from_str(&f.package_json).unwrap();
    manifest["workspaces"] = json!(["ws"]);
    manifest["dependencies"]["reg-dep"] = json!("^1.0.0");
    let with_tool = format!("{manifest:#}\n");
    let dependencies = manifest["dependencies"].as_object_mut().unwrap();
    dependencies.remove("git-tool").unwrap();
    let complete = format!("{manifest:#}\n");
    let npm_resolves_every_time =
        r#"{"name":"ws","version":"1.0.0","peerDependencies":{"reg-dep":"^1.0.0beta"}}"#;
    let private = &[("NPM_REFLINK_HARDLINKS", "0")];

    for (label, package_json, env, noop) in [
        (
            "hardlinks",
            &complete,
            &[][..],
            "fast-path status=noop from the first run",
        ),
        ("private", &complete, private, "fast-path: status=noop"),
        (
            "private-tool",
            &with_tool,
            private,
            "fast-path: status=noop",
        ),
    ] {
        for side in ["vanilla", "hooked"] {
            let workspace = f.project(&format!("{label}-{side}"), true).join("ws");
            fs::create_dir_all(&workspace).unwrap();
            fs::write(workspace.join("package.json"), npm_resolves_every_time).unwrap();
        }
        let twice = [package_json.as_str(); 2];
        let flags = &["--ignore-scripts"];
        let installed = install_both_with(&f, label, &twice, PRIVATE, flags, env);
        let modules = installed.vanilla.join("node_modules");
        let lacks_command =
            modules.join("git-tool").exists() && !modules.join("git-tool/dist/cli.js").exists();
        let log = &installed.log;
        if lacks_command {
            assert!(
                log.contains("post-resolve fast-path: status=done added=0 changed=1 "),
                "{label}: {log}"
            );
        } else {
            assert!(log.contains(noop), "{label}: {log}");
            assert!(!log.contains("hook git keys: "), "{label}: {log}");
        }
    }
}
