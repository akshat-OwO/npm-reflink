use std::path::PathBuf;

use super::*;

const LATER_PART: &str = "\nfunction npmReflinkLaterPart(";
const LATER_CACHE: &str = ".later-used-";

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

fn code_caches(hook: &Path, name: &str) -> Vec<PathBuf> {
    fs::read_dir(hook.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            file.ends_with(".v8cache") && file.contains(name)
        })
        .collect()
}

#[test]
fn the_later_hook_part_keeps_a_code_cache_that_may_be_lost() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(scratch.path());
    let cache = scratch.path().join("cache");
    let project = scratch.path().join("project");
    let _registry =
        create_warm_fixtures_shared_registry(&[(&project, serde_json::Value::Null)], &cache);
    let store = scratch.path().join("store");
    let install = |args: &[&str]| {
        let out = hooked_npm_cmd(&project, scratch.path(), &cache, &store, &hook, false)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&out, "npm with the hook");
        assert_eq!(stderr_str(&out), "", "{args:?}");
    };
    let without_the_later_part = ["ci"];
    let with_the_later_part = ["ci", "--install-strategy=nested"];

    install(&without_the_later_part);
    assert_eq!(code_caches(&hook, ".later-").len(), 1);

    install(&with_the_later_part);
    let kept = code_caches(&hook, LATER_CACHE);
    let [kept] = kept.as_slice() else {
        panic!("one cache of the later part: {kept:?}");
    };
    let whole = fs::metadata(kept).unwrap().len();

    fs::write(kept, "damaged").unwrap();
    install(&with_the_later_part);
    assert!(
        fs::metadata(kept).unwrap().len() > whole / 2,
        "not replaced"
    );

    for lost in code_caches(&hook, ".v8cache") {
        fs::remove_file(lost).unwrap();
    }
    let folder = hook.parent().unwrap();
    let writable = fs::metadata(folder).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(folder, read_only).unwrap();
    install(&without_the_later_part);
    install(&with_the_later_part);
    fs::set_permissions(folder, writable).unwrap();

    install(&with_the_later_part);
    assert_eq!(code_caches(&hook, LATER_CACHE).len(), 1);
}
