use super::*;

#[test]
fn untested_npm_major_installs_as_plain_npm_until_opted_in() {
    if !assert_npm_available() {
        return;
    }
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        assert!(
            !require_npm_parity(),
            "could not resolve the active npm directory"
        );
        return;
    };
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);

    let future_npm = scratch.path().join("npm");
    copy_dir_recursive(&npm_dir, &future_npm);
    let manifest = future_npm.join("package.json");
    let mut pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest).unwrap()).unwrap();
    pkg["version"] = serde_json::json!("99.0.0");
    write_json_file(&manifest, &pkg);

    let install = |opt_in: bool| {
        let npm = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        let mut cmd = Command::new("node");
        cmd.current_dir(proj.path());
        for (key, value) in npm.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            };
        }
        if opt_in {
            cmd.env("NPM_REFLINK_UNTESTED_NPM", "1");
        } else {
            cmd.env_remove("NPM_REFLINK_UNTESTED_NPM");
        }
        let out = cmd
            .arg(future_npm.join("bin/npm-cli.js"))
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "opt-in {opt_in}: {stderr}");
        assert!(
            proj.path()
                .join("node_modules/alpha-pkg/index.js")
                .is_file(),
            "opt-in {opt_in}: {stderr}"
        );
        stderr
    };

    let stderr = install(false);
    let acted: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("[npm-reflink]") && !line.contains(" hook timeline "))
        .collect();
    let [skip] = acted[..] else {
        panic!("the hook acted on an untested npm:\n{stderr}");
    };
    for part in [
        "npm 99.0.0",
        "newer npm-reflink",
        "npm-reflink enable",
        "NPM_REFLINK_UNTESTED_NPM=1",
    ] {
        assert!(skip.contains(part), "missing `{part}`: {skip}");
    }
    assert_eq!(
        fs::read_dir(store.path()).unwrap().count(),
        0,
        "the Package Store was used:\n{stderr}"
    );

    let stderr = install(true);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=done"),
        "expected the Fast-Path after opting in: {stderr}"
    );
}

#[test]
fn hook_changes_nothing_in_an_untested_npm_process() {
    const PRELOAD: &str = r"
const Module = require('node:module');
globalThis.npmState = () => ({
  load: Module._load,
  resolve: Module._resolveFilename,
  js: Module._extensions['.js'],
  compile: Module.prototype._compile,
  require: Module.prototype.require,
  emit: process.emit,
  stdout: process.stdout.write,
  stderr: process.stderr.write,
  fetch: globalThis.fetch,
  listeners: process.eventNames().filter((name) => name !== 'exit').map(String).join(),
  env: JSON.stringify(process.env),
});
globalThis.npmStateBefore = globalThis.npmState();
";
    const NPM_CLI: &str = r"
const { npmState, npmStateBefore } = globalThis;
const now = npmState();
const changed = Object.keys(now).filter((key) => now[key] !== npmStateBefore[key]);
process.stdout.write(changed.length === 0 ? 'unchanged' : `changed ${changed.join()}`);
process.exit(0);
";
    let scratch = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let preload = scratch.path().join("preload.cjs");
    fs::write(&preload, PRELOAD).unwrap();
    let npm = scratch.path().join("npm");
    let cli = npm.join("bin/npm-cli.js");
    fs::create_dir_all(npm.join("bin")).unwrap();
    fs::write(&cli, NPM_CLI).unwrap();

    let run = |version: &str, opt_in: Option<&str>, command: &str, debug: bool| {
        write_json_file(
            &npm.join("package.json"),
            &serde_json::json!({ "name": "npm", "version": version }),
        );
        let mut cmd = Command::new("node");
        cmd.arg("--require")
            .arg(&preload)
            .arg("--require")
            .arg(&hook_path)
            .arg(&cli)
            .arg(command)
            .current_dir(scratch.path())
            .env("NPM_REFLINK_BIN", scratch.path().join("no-binary"))
            .env("NPM_REFLINK_DIR", scratch.path().join("store"))
            .env_remove("NODE_OPTIONS")
            .env_remove("NPM_REFLINK")
            .env_remove("NPM_REFLINK_ACTIVE_DIRS")
            .env_remove("NPM_REFLINK_DEBUG")
            .env_remove("NPM_REFLINK_UNTESTED_NPM");
        if let Some(value) = opt_in {
            cmd.env("NPM_REFLINK_UNTESTED_NPM", value);
        }
        if debug {
            cmd.env("NPM_REFLINK_DEBUG", "1");
        }
        let out = cmd.output().unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "npm {version} {command}: {stderr}");
        (String::from_utf8_lossy(&out.stdout).into_owned(), stderr)
    };

    let majors = npm_reflink_core::npm_support::SUPPORTED_NPM_MAJORS;
    let [major, minor, patch] = npm_reflink_core::npm_support::MINIMUM_NPM_VERSION;
    let minimum = format!("{major}.{minor}.{patch}");
    let below_minimum = format!("{major}.{}.99", minor - 1);
    let older = majors[0] - 1;
    let newer = majors[majors.len() - 1] + 1;
    let mut cases = vec![
        (format!("{older}.9.9"), None, "ci", false),
        (format!("{newer}.0.0"), None, "ci", false),
        (format!("{newer}.0.0"), None, "install", false),
        (format!("{newer}.0.0"), None, "update", false),
        (format!("{newer}.0.0"), None, "rebuild", false),
        (format!("{newer}.0.0-pre.1"), None, "ci", false),
        (format!("{newer}.0.0"), Some("0"), "ci", false),
        (format!("{newer}.0.0-pre.1"), Some("1"), "ci", true),
        (format!("{older}.9.9"), Some("1"), "ci", true),
        (below_minimum.clone(), None, "ci", false),
        (below_minimum.clone(), Some("1"), "ci", true),
        (minimum.clone(), None, "ci", true),
        (format!("{}.0.0-pre.1", major + 1), None, "ci", true),
    ];
    cases.extend(majors.map(|major| (format!("{major}.99.99"), None, "ci", true)));
    for (version, opt_in, command, acts) in cases {
        let case = format!("npm {version} {command}, opt-in {opt_in:?}");
        let (stdout, stderr) = run(&version, opt_in, command, false);
        assert_eq!(stderr, "", "{case}");
        if acts {
            assert!(stdout.starts_with("changed "), "{case}: {stdout}");
        } else {
            assert_eq!(stdout, "unchanged", "{case}");
        }
    }

    let (stdout, stderr) = run(&below_minimum, None, "ci", true);
    assert_eq!(stdout, "unchanged");
    for part in [
        format!("npm {below_minimum} is too old"),
        format!("needs npm {minimum} or later"),
        format!("npm install -g npm@{major}"),
        "NPM_REFLINK_UNTESTED_NPM=1".to_owned(),
    ] {
        assert!(stderr.contains(&part), "missing `{part}`: {stderr}");
    }
}

#[test]
fn npm_modules_the_hook_loads_go_through_npms_compile_cache() {
    const PACOTE: &str = r"
globalThis.atHookLoad = require('node:module').getCompileCacheDir?.() ?? null;
";
    const NPM_CLI: &str = r"
require('../lib/cli.js');
if (process.argv[2] === 'ls') require('@npmcli/arborist');
const inNpm = require('node:module').getCompileCacheDir?.() ?? null;
const { atHookLoad = 'pacote not loaded' } = globalThis;
const { NODE_COMPILE_CACHE: env = null } = process.env;
process.stdout.write(JSON.stringify({ atHookLoad, inNpm, env }));
";
    const NPM_TURNS_IT_ON: &str = r"
try {
  const { enableCompileCache } = require('node:module')
  if (enableCompileCache) {
    enableCompileCache()
  }
} catch (e) {}
";
    let scratch = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm = scratch.path().join("npm");
    let cli = npm.join("bin/npm-cli.js");
    let pacote = npm.join("node_modules/pacote");
    let arborist = npm.join("node_modules/@npmcli/arborist/lib");
    for dir in [&npm.join("bin"), &npm.join("lib"), &pacote, &arborist] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(&cli, NPM_CLI).unwrap();
    fs::write(pacote.join("index.js"), PACOTE).unwrap();
    write_json_file(
        &npm.join("node_modules/@npmcli/arborist/package.json"),
        &serde_json::json!({ "name": "@npmcli/arborist", "main": "lib/index.js" }),
    );
    let [major, minor, patch] = npm_reflink_core::npm_support::MINIMUM_NPM_VERSION;
    write_json_file(
        &npm.join("package.json"),
        &serde_json::json!({ "name": "npm", "version": format!("{major}.{minor}.{patch}") }),
    );

    let own = scratch.path().join("own-cache");
    let own = own.to_str().unwrap();
    let with_folder = NPM_TURNS_IT_ON.replace("Cache()", "Cache('elsewhere')");
    let commented_out = "// enableCompileCache()\n/* enableCompileCache() */\n";
    let always = [true; 4];
    let never = [false; 4];
    let once_npm_filled_it = [false, false, true, false];
    for (index, (case, platform, lib_cli, env, used)) in [
        ("npm turns it on", "linux", NPM_TURNS_IT_ON, None, always),
        (
            "npm turns it on, on macOS",
            "darwin",
            NPM_TURNS_IT_ON,
            None,
            once_npm_filled_it,
        ),
        (
            "the user names a folder",
            "linux",
            NPM_TURNS_IT_ON,
            Some(("NODE_COMPILE_CACHE", own)),
            always,
        ),
        (
            "the user turns it off",
            "linux",
            NPM_TURNS_IT_ON,
            Some(("NODE_DISABLE_COMPILE_CACHE", "1")),
            never,
        ),
        ("npm doesn't know it", "linux", "", None, never),
        ("npm only mentions it", "linux", commented_out, None, never),
        ("npm names a folder", "linux", &with_folder, None, never),
    ]
    .into_iter()
    .enumerate()
    {
        let tmp = scratch.path().join(format!("tmp-{index}"));
        fs::create_dir(&tmp).unwrap();
        fs::write(npm.join("lib/cli.js"), lib_cli).unwrap();
        let on_platform = scratch.path().join("platform.cjs");
        let text =
            format!("Object.defineProperty(process, 'platform', {{ value: '{platform}' }});");
        fs::write(&on_platform, text).unwrap();
        let install_npm = || fs::write(arborist.join("index.js"), "").unwrap();
        install_npm();
        let node = |hook: Option<&Path>, command: &str| {
            let mut cmd = Command::new("node");
            cmd.arg("--require").arg(&on_platform);
            if let Some(hook) = hook {
                cmd.arg("--require").arg(hook);
            }
            cmd.arg(&cli)
                .arg(command)
                .current_dir(scratch.path())
                .env("TMPDIR", &tmp)
                .env("TEMP", &tmp)
                .env("TMP", &tmp)
                .env("NPM_REFLINK_BIN", scratch.path().join("no-binary"))
                .env("NPM_REFLINK_DIR", scratch.path().join("store"));
            for name in [
                "NODE_OPTIONS",
                "NODE_COMPILE_CACHE",
                "NODE_DISABLE_COMPILE_CACHE",
                "NPM_REFLINK",
                "NPM_REFLINK_ACTIVE_DIRS",
            ] {
                cmd.env_remove(name);
            }
            let out = cmd.envs(env).output().unwrap();
            assert!(out.status.success(), "{case}: {}", stderr_str(&out));
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
        };
        let own_folder = env.filter(|(name, _)| *name == "NODE_COMPILE_CACHE");
        let cache_states = [
            "empty",
            "without the installer",
            "filled",
            "of an older npm",
        ];
        for (cache, used) in cache_states.into_iter().zip(used) {
            match cache {
                "filled" => drop(node(None, "ls")),
                "of an older npm" => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    install_npm();
                }
                _ => {}
            }
            let seen = node(Some(&hook_path), "rebuild");
            if used {
                assert!(seen["inNpm"].is_string(), "{case}, cache {cache}: {seen}");
                assert_eq!(seen["atHookLoad"], seen["inNpm"], "{case}, cache {cache}");
            } else {
                assert!(
                    seen["atHookLoad"].is_null(),
                    "{case}, cache {cache}: {seen}"
                );
            }
            let folder = own_folder.map(|(_, dir)| dir);
            assert_eq!(seen["env"].as_str(), folder, "{case}, cache {cache}");
        }
    }
}
