use super::*;

fn unpack_warnings(out: &Output) -> Vec<String> {
    let mut warnings = npm_warnings(out);
    warnings.retain(|line| {
        line.contains("npm warn deprecated") || line.contains("skipping integrity check")
    });
    warnings
}

#[test]
fn git_warnings_follow_the_deprecation_of_a_package_with_bundles() {
    if skip() {
        return;
    }
    let f = Fixture::with_deprecated_package();
    let vanilla = vanilla_lockfile(&f, "vanilla");
    let hooked = f.project("hooked", true);
    f.copy_lockfile(&vanilla, &hooked);
    let mut manifest: serde_json::Value = serde_json::from_str(&f.package_json).unwrap();
    manifest["dependencies"]["bundler"] = json!("1.0.0");
    for project in [&vanilla, &hooked] {
        fs::write(project.join("package.json"), manifest.to_string()).unwrap();
    }
    for (command, path) in [
        ("install", "post-resolve fast-path: status=done"),
        ("ci", "fast-path status=done"),
    ] {
        let _ = fs::remove_dir_all(vanilla.join("node_modules"));
        let _ = fs::remove_dir_all(hooked.join("node_modules"));
        let args = [command, "--ignore-scripts"];
        let plain = f.vanilla(&vanilla, &args);
        let fast = f
            .hooked_args_cmd(&hooked, PRIVATE, &[], &args)
            .output()
            .unwrap();
        assert_ok(&fast, command);
        wait_for_git_records(&f.store, 2);
        let log = stderr_str(&fast);
        assert!(log.contains(path), "{command}: {log}");
        let expected = unpack_warnings(&plain);
        let kinds: Vec<bool> = expected
            .iter()
            .map(|line| line.contains("skipping integrity check"))
            .collect();
        assert_eq!(kinds, [false, true, false], "{command}: {expected:?}");
        assert_eq!(unpack_warnings(&fast), expected, "{command}: {log}");
    }
}
