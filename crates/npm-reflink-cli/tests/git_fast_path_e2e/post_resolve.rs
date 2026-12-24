use super::*;

const TARBALL: Net = Net {
    tarball: true,
    git: true,
};

struct Installed {
    vanilla: PathBuf,
    hooked: PathBuf,
    log: String,
    prepared: usize,
}

fn install_both(
    f: &Fixture,
    label: &str,
    package_jsons: &[&str],
    net: Net,
    flags: &[&str],
) -> Installed {
    let vanilla = f.project(&format!("{label}-vanilla"), true);
    let hooked = f.project(&format!("{label}-hooked"), true);
    let args = [&["install"], flags].concat();
    let mut last = None;
    for text in package_jsons {
        fs::write(vanilla.join("package.json"), text).unwrap();
        let plain = f.vanilla_net_cmd(&vanilla, &args, net).output().unwrap();
        assert_ok(&plain, label);
        fs::write(hooked.join("package.json"), text).unwrap();
        let before = f.prepare_runs();
        let fast = f
            .hooked_args_cmd(&hooked, net, &[], &args)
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
        last = Some((log, f.prepare_runs() - before));
    }
    let (log, prepared) = last.unwrap();
    Installed {
        vanilla,
        hooked,
        log,
        prepared,
    }
}

fn sorted_warnings(out: &Output) -> Vec<String> {
    let mut warnings = npm_warnings(out);
    warnings.sort();
    warnings
}

#[test]
fn installs_npm_resolves_first_take_the_fast_path_once_recorded() {
    if skip() {
        return;
    }
    let f = Fixture::with_deprecated_package();
    let all = f.package_json.as_str();
    let ignore = &["--ignore-scripts"];
    let served = |log: &str| log.contains("post-resolve fast-path: status=done");

    let first = install_both(&f, "first", &[all], PRIVATE, ignore);
    let log = &first.log;
    assert!(
        log.contains("post-resolve fast-path: fallback: status=fallback reason=git-miss"),
        "{log}"
    );
    assert_eq!(count(log, "hook git miss (not-recorded)"), 2, "{log}");
    wait_for_git_records(&f.store, 2);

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
    let command = beside_tool.hooked.join("node_modules/git-tool/dist/cli.js");
    assert_eq!(command.exists(), served(log), "{log}");
    assert!(
        command.exists() || log.contains("status=fallback reason=existing-tree"),
        "npm reinstalls a package whose command was never built: {log}"
    );

    let moved = install_both(&f, "moved", &[all], TARBALL, ignore);
    let log = &moved.log;
    assert!(
        log.contains("post-resolve fast-path: fallback: git-miss: no record of the tarball"),
        "{log}"
    );
    for project in [&moved.vanilla, &moved.hooked] {
        assert!(!project.join("node_modules/hosted/extra.txt").exists());
    }

    if npm_major_version().unwrap_or(0) < 12 {
        records += 1;
        wait_for_git_records(&f.store, records);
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
