use super::*;

const LATER_PART: &str = "\nfunction npmReflinkLaterPart(";

fn cut_off_in_the_later_part(hook: &Path) {
    let main = fs::read_dir(hook.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".cjs") && path != hook)
        .unwrap();
    let text = fs::read_to_string(&main).unwrap();
    let later = text.find(LATER_PART).unwrap();
    fs::write(&main, &text[..later + (text.len() - later) / 2]).unwrap();
}

#[test]
fn an_install_whose_later_hook_part_cannot_load_is_left_to_npm() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(scratch.path());
    let manifest = br#"{"name":"added","version":"1.0.0"}"#;
    let (tarball, _) = build_tgz(&[("package.json", manifest, 0o644)]);
    fs::write(scratch.path().join("added.tgz"), tarball).unwrap();
    let cache = scratch.path().join("cache");
    let [plain, hooked] = ["plain", "hooked"].map(|name| scratch.path().join(name));
    let _registry = create_warm_fixtures_shared_registry(
        &[
            (&plain, serde_json::Value::Null),
            (&hooked, serde_json::Value::Null),
        ],
        &cache,
    );
    let store = scratch.path().join("store");
    cut_off_in_the_later_part(&hook);
    let fast = hooked_npm_cmd(&hooked, scratch.path(), &cache, &store, &hook, true)
        .arg("ci")
        .output()
        .unwrap();
    let stderr = stderr_str(&fast);
    assert!(stderr.contains("fast-path status=done"), "{stderr}");

    let explained = hooked_npm_cmd(&hooked, scratch.path(), &cache, &store, &hook, true)
        .args(["ci", "--install-strategy=nested"])
        .output()
        .unwrap();
    let stderr = stderr_str(&explained);
    assert!(
        stderr.contains("the rest of the hook can't be loaded"),
        "{stderr}"
    );

    let quiet = ["--no-audit", "--no-fund"];
    for args in [
        &["ci", "--install-strategy=nested"][..],
        &["rebuild"],
        &["install", "../added.tgz"],
    ] {
        let npm = isolated_npm_cmd(&plain, scratch.path(), &cache)
            .args(args)
            .args(quiet)
            .output()
            .unwrap();
        cut_off_in_the_later_part(&write_isolated_hook(scratch.path()));
        let ours = hooked_npm_cmd(&hooked, scratch.path(), &cache, &store, &hook, false)
            .args(args)
            .args(quiet)
            .output()
            .unwrap();
        assert_ok(&npm, "npm");
        assert_ok(&ours, "npm with the hook");
        assert_eq!(npm_summary(&ours), npm_summary(&npm), "{args:?}");
        assert_eq!(stderr_str(&ours), stderr_str(&npm), "{args:?}");
        assert_project_parity(&plain, &hooked, &[], &args.join(" "));
    }
    assert!(hooked.join("node_modules/added/package.json").is_file());
}
