use super::*;

#[test]
#[cfg(unix)]
fn hook_ctrl_c_during_dependency_script_rolls_back() {
    use std::{
        os::unix::process::{CommandExt, ExitStatusExt},
        thread,
        time::{Duration, Instant},
    };

    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_ctrl_c_during_dependency_script_rolls_back") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let gate = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let hook_cmd = |dir: &Path| {
        hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
    };

    let (tgz, int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"slow-build","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node build.js"}}"#,
            0o644,
        ),
        (
            "build.js",
            b"const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = process.env.NPM_REFLINK_TEST_GATE;\nfs.appendFileSync(path.join(dir, 'started'), 'x');\nconst end = Date.now() + 60000;\nwhile (!fs.existsSync(path.join(dir, 'release')) && Date.now() < end) {\n  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);\n}\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache.path(), &int, &tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/slow-build/-/slow-build-1.0.0.tgz".to_owned(), tgz);
    let reg = LocalTarballRegistry::start(routes);

    let dir = proj.path();
    fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
    write_json_file(
        &dir.join("package.json"),
        &serde_json::json!({
            "name": "ctrl-c-fixture",
            "version": "1.0.0",
            "dependencies": { "slow-build": "^1.0.0" },
            "allowScripts": { "slow-build": true }
        }),
    );
    write_json_file(
        &dir.join("package-lock.json"),
        &serde_json::json!({
            "name": "ctrl-c-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ctrl-c-fixture",
                    "version": "1.0.0",
                    "dependencies": { "slow-build": "^1.0.0" }
                },
                "node_modules/slow-build": {
                    "version": "1.0.0",
                    "resolved": reg.url("/slow-build/-/slow-build-1.0.0.tgz"),
                    "integrity": int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }),
    );
    let started = gate.path().join("started");
    let hidden = dir.join("node_modules/.package-lock.json");

    let mut first = hook_cmd(dir);
    first
        .env("NPM_REFLINK_TEST_GATE", gate.path())
        .env("NPM_REFLINK_BUILD_CACHE", "0")
        .args(["ci", "--no-audit", "--no-fund"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let first = first.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "the install never reached its script"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        hidden.is_file(),
        "the Fast-Path published before the script"
    );
    let killed = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", first.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    let interrupted_at = Instant::now();
    let first = first.wait_with_output().unwrap();
    let first_stderr = stderr_str(&first);
    assert!(
        interrupted_at.elapsed() < Duration::from_secs(15),
        "the install took {:?} to stop: {first_stderr}",
        interrupted_at.elapsed()
    );
    assert!(
        first.status.signal() == Some(2) || first.status.code() == Some(130),
        "expected an exit by SIGINT, got {:?}: {first_stderr}",
        first.status
    );
    assert!(
        first_stderr.contains("interrupted by SIGINT: rolling back the published tree"),
        "{first_stderr}"
    );
    assert!(
        !hidden.exists(),
        "an interrupted build must not leave a Hidden Lockfile: {first_stderr}"
    );

    fs::remove_file(&started).unwrap();
    fs::write(gate.path().join("release"), "").unwrap();
    let second = hook_cmd(dir)
        .env("NPM_REFLINK_TEST_GATE", gate.path())
        .env("NPM_REFLINK_BUILD_CACHE", "0")
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let second_stderr = stderr_str(&second);
    assert!(second.status.success(), "{second_stderr}");
    assert!(
        started.exists(),
        "the next install must run the interrupted script again: {second_stderr}"
    );
    assert!(hidden.is_file(), "{second_stderr}");
}

#[test]
#[cfg(unix)]
fn hook_ctrl_c_during_npm_reify_downloads_restores_the_tree() {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let pkg = |name: &str, version: &str| {
        build_tgz(&[
            (
                "package.json",
                format!(r#"{{"name":"{name}","version":"{version}","license":"MIT"}}"#).as_bytes(),
                0o644,
            ),
            ("index.js", b"module.exports = 1;\n", 0o644),
        ])
    };
    let old = [("keep", "1.0.0"), ("changer", "1.0.0"), ("gone", "1.0.0")];
    let new = [
        ("keep", "1.0.0"),
        ("changer", "2.0.0"),
        ("added", "1.0.0"),
        ("@scope/extra", "1.0.0"),
    ];
    let route = |name: &str, version: &str| {
        let base = name.rsplit('/').next().unwrap_or(name);
        format!("/{name}/-/{base}-{version}.tgz")
    };
    let mut tarballs = BTreeMap::new();
    for (name, version) in old.iter().chain(new.iter()) {
        tarballs
            .entry(route(name, version))
            .or_insert_with(|| pkg(name, version));
    }
    for (name, version) in old {
        let (tgz, int) = &tarballs[&route(name, version)];
        write_cacache_blob(cache.path(), int, tgz);
    }
    let held_registry = |requested: &Arc<AtomicBool>, release: &Arc<AtomicBool>| {
        let routes: BTreeMap<String, Vec<u8>> = tarballs
            .iter()
            .map(|(route, (tgz, _))| (route.clone(), tgz.clone()))
            .collect();
        let held: Vec<String> = [
            "/changer/-/changer-2.0.0.tgz",
            "/added/-/added-1.0.0.tgz",
            "/@scope/extra/-/extra-1.0.0.tgz",
        ]
        .map(str::to_owned)
        .to_vec();
        let (requested, release) = (Arc::clone(requested), Arc::clone(release));
        LocalTarballRegistry::serve(move |_| {
            move |path: &str, _head: &str| {
                if held.iter().any(|h| h == path) {
                    requested.store(true, Ordering::SeqCst);
                    let end = Instant::now() + Duration::from_secs(60);
                    while !release.load(Ordering::SeqCst) && Instant::now() < end {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        })
    };

    let dir = proj.path();
    let requested = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let reg = held_registry(&requested, &release);

    let write_project = |reg: &LocalTarballRegistry, deps: &[(&str, &str)]| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        let ranges: serde_json::Map<String, serde_json::Value> = deps
            .iter()
            .map(|(name, version)| ((*name).to_owned(), format!("^{version}").into()))
            .collect();
        let mut packages = serde_json::Map::new();
        packages.insert(
            String::new(),
            serde_json::json!({ "name": "reify-ctrl-c", "version": "1.0.0", "dependencies": ranges }),
        );
        for (name, version) in deps {
            let route = route(name, version);
            packages.insert(
                format!("node_modules/{name}"),
                serde_json::json!({
                    "version": version,
                    "resolved": reg.url(&route),
                    "integrity": tarballs[&route].1.to_sri(),
                    "license": "MIT"
                }),
            );
        }
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "dependencies": ranges
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages
            }),
        );
    };
    let npm = || {
        let mut c = hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        c.args(["--no-audit", "--no-fund"]);
        c.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
        c
    };
    let nm = dir.join("node_modules");
    let version_of = |name: &str| {
        fs::read_to_string(nm.join(name).join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
    };

    write_project(&reg, &old);
    let base = npm().arg("ci").output().unwrap();
    assert!(base.status.success(), "{}", stderr_str(&base));
    assert_eq!(version_of("changer").as_deref(), Some("1.0.0"));

    write_project(&reg, &new);
    let scope_target = TempDir::new().unwrap();
    std::os::unix::fs::symlink(scope_target.path(), nm.join("@scope")).unwrap();
    let trigger = scratch.path().join("press-ctrl-c");
    let mut first = npm();
    first.arg("install");
    let Some(first) = spawn_in_pty(&first, Some((&trigger, "\x03")), None) else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !requested.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "npm never requested the new tarballs"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(&trigger, "").unwrap();
    let interrupted_at = Instant::now();
    let first = first.wait_with_output().unwrap();
    let stopped_after = interrupted_at.elapsed();
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(
        stopped_after < Duration::from_secs(15),
        "the install took {stopped_after:?} to stop: {first_out}"
    );
    assert!(
        matches!(first.status.code(), Some(254 | 130)),
        "expected an exit by SIGINT, got {:?}: {first_out}",
        first.status
    );
    for line in [
        "fallback: status=fallback reason=existing-tree",
        "interrupted by SIGINT: reify undone",
        " interrupted after ",
        " · node_modules left as it was before this install",
    ] {
        assert!(first_out.contains(line), "lacks {line:?}: {first_out}");
    }
    let first_stderr = first_out;

    assert_eq!(version_of("changer").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("gone").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("keep").as_deref(), Some("1.0.0"));
    assert!(!nm.join("added").exists(), "{first_stderr}");
    assert!(
        fs::symlink_metadata(nm.join("@scope"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the `@scope` link Arborist moved aside is back: {first_stderr}"
    );
    let leftovers = || {
        fs::read_dir(&nm)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.') && name != ".package-lock.json" && name != ".bin")
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !leftovers().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        leftovers().is_empty(),
        "left in node_modules: {:?}",
        leftovers()
    );

    release.store(true, Ordering::SeqCst);
    let ci_requested = Arc::new(AtomicBool::new(false));
    let ci_release = Arc::new(AtomicBool::new(false));
    let ci_reg = held_registry(&ci_requested, &ci_release);
    write_project(&ci_reg, &new);
    let ci_trigger = scratch.path().join("press-ctrl-c-ci");
    let mut ci = npm();
    ci.env("NPM_REFLINK_FAST_PATH", "0")
        .args(["ci", "--no-color"]);
    let Some(ci) = spawn_in_pty(&ci, Some((&ci_trigger, "\x03")), None) else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ci_requested.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "npm ci never requested the new tarballs"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(&ci_trigger, "").unwrap();
    let ci_at = Instant::now();
    let ci = ci.wait_with_output().unwrap();
    let ci_stopped_after = ci_at.elapsed();
    let ci_out = String::from_utf8_lossy(&ci.stdout);
    assert!(
        ci_stopped_after < Duration::from_secs(15),
        "npm ci took {ci_stopped_after:?} to stop: {ci_out}"
    );
    assert!(
        matches!(ci.status.code(), Some(254 | 130)),
        "expected an exit by SIGINT, got {:?}: {ci_out}",
        ci.status
    );
    for line in [
        "interrupted by SIGINT: reify undone",
        "\u{1b}[2K✗ interrupted after ",
        " · npm ci had emptied node_modules; run npm ci again",
    ] {
        assert!(ci_out.contains(line), "lacks {line:?}: {ci_out}");
    }
    assert!(
        !ci_out.contains("\u{1b}[38;5;167m"),
        "red under --no-color: {ci_out}"
    );
    assert_eq!(version_of("keep"), None, "{ci_out}");
    assert_eq!(version_of("changer"), None, "{ci_out}");

    ci_release.store(true, Ordering::SeqCst);
    let second = npm().arg("install").output().unwrap();
    let second_stderr = stderr_str(&second);
    assert!(second.status.success(), "{second_stderr}");
    assert_eq!(version_of("changer").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("added").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("@scope/extra").as_deref(), Some("1.0.0"));
    assert!(!nm.join("gone").exists(), "{second_stderr}");
}
