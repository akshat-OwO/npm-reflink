use std::path::PathBuf;

use super::*;

const LATER_PART: &str = "\nfunction npmReflinkLaterPart(";
const LATER_CACHE: &str = ".later-used-";
const PARTIAL_CACHE: &str = ".partial-";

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
    #[cfg(unix)]
    a_git_dependency_is_left_to_npm(scratch.path(), &cache, &store);
}

#[cfg(unix)]
fn a_git_dependency_is_left_to_npm(root: &Path, cache: &Path, store: &Path) {
    if !git_available() {
        return;
    }
    let manifest = r#"{"name":"from-git","version":"1.0.0"}"#;
    let from_git = bare_git_dependency(root, "from-git", &[("package.json", manifest)]);
    let [plain, hooked] = ["plain-git", "hooked-git"].map(|name| {
        let project = root.join(name);
        fs::create_dir_all(&project).unwrap();
        let manifest =
            serde_json::json!({ "name": "git", "dependencies": { "from-git": from_git } });
        fs::write(project.join("package.json"), manifest.to_string()).unwrap();
        if npm_major_version().unwrap_or(0) >= 12 {
            fs::write(project.join(".npmrc"), "allow-git=all\n").unwrap();
        }
        project
    });
    let quiet = ["--no-audit", "--no-fund"];
    let with_npm = |command: &str| {
        let out = isolated_npm_cmd(&plain, root, cache)
            .arg(command)
            .args(quiet)
            .output()
            .unwrap();
        assert_ok(&out, "npm");
        out
    };
    with_npm("install");
    fs::copy(
        plain.join("package-lock.json"),
        hooked.join("package-lock.json"),
    )
    .unwrap();
    let npm = with_npm("ci");

    let hook = write_isolated_hook(root);
    let with_the_hook = |shows_log: bool| {
        let out = hooked_npm_cmd(&hooked, root, cache, store, &hook, shows_log)
            .arg("ci")
            .args(quiet)
            .output()
            .unwrap();
        assert_ok(&out, "npm with the hook");
        out
    };
    with_the_hook(false);
    wait_for_git_records(store, 1);
    let log = stderr_str(&with_the_hook(true));
    assert!(log.contains("fast-path status=git "), "{log}");

    cut_off_in_the_later_part(&hook);
    let ours = with_the_hook(false);
    assert_eq!(npm_summary(&ours), npm_summary(&npm));
    assert_eq!(stderr_str(&ours), stderr_str(&npm));
    assert_project_parity(&plain, &hooked, &[], "ci with a Git dependency");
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

fn first_part_final_caches(hook: &Path) -> Vec<PathBuf> {
    code_caches(hook, ".v8cache")
        .into_iter()
        .filter(|path| {
            let file = path.file_name().unwrap().to_string_lossy();
            !file.contains(".later-") && !file.contains(PARTIAL_CACHE)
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
    assert_eq!(first_part_final_caches(&hook).len(), 1);
    assert!(code_caches(&hook, PARTIAL_CACHE).is_empty());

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

    for lost in code_caches(&hook, ".v8cache") {
        fs::remove_file(lost).unwrap();
    }
    install(&with_the_later_part);
    assert_eq!(code_caches(&hook, LATER_CACHE).len(), 1);
    assert!(first_part_final_caches(&hook).is_empty());
    let partial = code_caches(&hook, PARTIAL_CACHE);
    let [partial] = partial.as_slice() else {
        panic!("one partial cache after fallback: {partial:?}");
    };
    let partial_mtime = fs::metadata(partial).unwrap().modified().unwrap();

    install(&with_the_later_part);
    assert!(first_part_final_caches(&hook).is_empty());
    assert_eq!(
        fs::metadata(partial).unwrap().modified().unwrap(),
        partial_mtime,
        "a second fallback must not rewrite the partial cache"
    );

    install(&without_the_later_part);
    assert!(
        code_caches(&hook, PARTIAL_CACHE).is_empty(),
        "clean Fast-Path must remove the partial cache after upgrading"
    );
    let upgraded = first_part_final_caches(&hook);
    assert_eq!(upgraded.len(), 1);
    let upgraded_mtime = fs::metadata(&upgraded[0]).unwrap().modified().unwrap();

    let hit = hooked_npm_cmd(&project, scratch.path(), &cache, &store, &hook, false)
        .env("NPM_REFLINK_COUNTERS", "1")
        .args(without_the_later_part)
        .output()
        .unwrap();
    assert_ok(&hit, "warm ci after upgrade");
    let stderr = stderr_str(&hit);
    let line = stderr
        .lines()
        .find(|line| line.starts_with("[npm-reflink] counters ") && line.contains("\"hook\""))
        .unwrap_or_else(|| panic!("expected hook counters, got: {stderr}"));
    let parsed: serde_json::Value =
        serde_json::from_str(&line["[npm-reflink] counters ".len()..]).unwrap();
    assert_eq!(parsed["hook_v8_cache_hit"], 1);
    assert_eq!(parsed["hook_v8_cache_miss"], 0);
    assert_eq!(
        fs::metadata(&upgraded[0]).unwrap().modified().unwrap(),
        upgraded_mtime,
        "upgraded cache must not be rewritten"
    );

    for lost in code_caches(&hook, ".v8cache") {
        fs::remove_file(lost).unwrap();
    }
    let cold_cache = scratch.path().join("cold-cache");
    let cold_store = scratch.path().join("cold-store");
    let fetched = hooked_npm_cmd(
        &project,
        scratch.path(),
        &cold_cache,
        &cold_store,
        &hook,
        false,
    )
    .env("NPM_REFLINK_NATIVE_FETCH", "0")
    .args(without_the_later_part)
    .output()
    .unwrap();
    assert_ok(&fetched, "cold pacote ci");
    assert_eq!(code_caches(&hook, LATER_CACHE).len(), 1);
    assert!(
        first_part_final_caches(&hook).is_empty(),
        "pacote download must write only the partial first-part cache"
    );
    assert_eq!(code_caches(&hook, PARTIAL_CACHE).len(), 1);

    install(&without_the_later_part);
    assert!(code_caches(&hook, PARTIAL_CACHE).is_empty());
    assert_eq!(first_part_final_caches(&hook).len(), 1);
}
