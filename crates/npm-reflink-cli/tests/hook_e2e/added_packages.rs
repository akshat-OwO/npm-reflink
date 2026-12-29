use super::*;

const READ_ARGUMENTS: &str = r#"
const assert = require('node:assert/strict');
const [node, bundle, npmDir] = process.argv;
const { parseNpmCommand, packagesToAdd } = require(bundle);
const usesConfig = () => Object.keys(require.cache).some((file) => file.includes('@npmcli/config'));

for (const [args, packages, asksNpm] of [
  ['install', [], false],
  ['install --omit dev', [], false],
  ['--omit dev install', [], false],
  ['install --include dev --omit optional --loglevel warn --install-strategy hoisted', [], false],
  ['install --audit false --fund true', [], false],
  ['install --omit=dev --ignore-scripts', [], false],
  ['ci added', [], false],
  ['install --registry https://registry.example', [], true],
  ['install --cache added', [], true],
  ['install added', ['added'], true],
  ['i added@1 ../other.tgz', ['added@1', '../other.tgz'], true],
  ['add --save-dev added', ['added'], true],
  ['install -D added', ['added'], true],
  ['-D install added', ['added'], true],
  ['--save-dev install added', ['added'], true],
  ['-E install added', ['added'], true],
  ['install added --omit dev', ['added'], true],
  ['install --omit dev added', ['added'], true],
  ['--loglevel warn install added', ['added'], true],
  ['install --registry https://registry.example added', ['added'], true],
  ['install --omit=dev -- added', ['added'], true],
  ['install --save-exact false added', ['added'], true],
  ['install .', ['.'], true],
]) {
  for (const file of Object.keys(require.cache)) {
    if (file.startsWith(npmDir)) delete require.cache[file];
  }
  process.argv = [node, `${npmDir}/bin/npm-cli.js`, ...args.split(' ')];
  const parsed = parseNpmCommand(process.argv.slice(2));
  assert.deepEqual(packagesToAdd(parsed, npmDir), packages, args);
  assert.equal(usesConfig(), asksNpm, `${args}: npm's config is loaded`);
}
"#;

#[test]
fn the_packages_to_add_are_the_ones_npm_reads() {
    run_with_npm_dir(READ_ARGUMENTS);
}

#[test]
fn installing_a_new_package_skips_the_first_run_and_unused_npm_code() {
    if !assert_npm_available() {
        return;
    }
    const LIST_MODULES: &str = "process.on('exit', () => { const all = Object.keys(require.cache).join('\\n'); if (all.includes('pacote/lib/registry.js')) require('fs').writeFileSync(process.env.MODULES, all); });";
    const FIRST_RUN: &str = "hook timeline fast-path start=";
    let scratch = TempDir::new().unwrap();
    let project = scratch.path().join("project");
    let modules = scratch.path().join("modules.txt");
    let list_modules = scratch.path().join("list-modules.cjs");
    let hook_path = write_isolated_hook(scratch.path());
    fs::create_dir_all(&project).unwrap();
    fs::write(&list_modules, LIST_MODULES).unwrap();
    write_json_file(
        &project.join("package.json"),
        &serde_json::json!({ "name": "project", "version": "1.0.0" }),
    );
    for name in ["first", "second"] {
        let manifest = format!(r#"{{"name":"{name}","version":"1.0.0"}}"#);
        let (tarball, _) = build_tgz(&[("package.json", manifest.as_bytes(), 0o644)]);
        fs::write(scratch.path().join(format!("{name}.tgz")), tarball).unwrap();
    }
    let locked = scratch.path().join("locked");
    let cache = scratch.path().join("cache");
    let _registry = create_warm_fixture(&locked, &cache, serde_json::Value::Null);
    let install = |project: &Path, args: &[&str]| {
        let out = hooked_npm_cmd(
            project,
            scratch.path(),
            &cache,
            &scratch.path().join("store"),
            &hook_path,
            true,
        )
        .env("HOME", scratch.path())
        .env(
            "NODE_OPTIONS",
            format!(
                "{} --require \"{}\"",
                node_options_for_hook(&hook_path),
                list_modules.display()
            ),
        )
        .env("MODULES", &modules)
        .arg("install")
        .args(args)
        .output()
        .unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr_str(&out));
        stderr_str(&out)
    };

    let current = fs::read_to_string(&hook_path).unwrap();
    make_hook_of_another_binary(&hook_path);
    let stderr = install(&project, &["../first.tgz"]);
    assert!(stderr.contains(FIRST_RUN), "{stderr}");
    assert_eq!(
        fs::read_to_string(&hook_path).unwrap(),
        current,
        "the old hook stays: {stderr}"
    );

    let stderr = install(&project, &["../second.tgz"]);
    assert!(!stderr.contains(FIRST_RUN), "{stderr}");
    assert!(
        stderr.contains("fast-path status=fallback reason=\"positional package arguments"),
        "{stderr}"
    );
    assert!(project.join("node_modules/second/package.json").is_file());
    let modules = fs::read_to_string(&modules).unwrap();
    for unused in [
        "node_modules/sigstore/",
        "lib/query-selector-all.js",
        "node_modules/glob/",
        "node_modules/socks-proxy-agent/",
        "node_modules/http-proxy-agent/",
        "node_modules/https-proxy-agent/",
        "node_modules/npm-packlist/",
        "node_modules/@npmcli/git/",
    ] {
        assert!(!modules.contains(unused), "{unused}: {modules}");
    }

    let stderr = install(&locked, &["--omit", "dev"]);
    assert!(stderr.contains("fast-path status=done"), "{stderr}");
}

fn make_hook_of_another_binary(hook_path: &Path) {
    let dir = hook_path.parent().unwrap();
    let loader = fs::read_to_string(hook_path).unwrap();
    let main = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".cjs") && path != hook_path)
        .unwrap();
    let name = main.file_name().unwrap().to_string_lossy().into_owned();
    let text = fs::read_to_string(&main).unwrap();
    let old = text.replacen(
        "const RECORDED_BIN_SIZE = ",
        "const RECORDED_BIN_SIZE = 1",
        1,
    );
    assert_ne!(old, text);
    fs::write(dir.join("hook-main-old.cjs"), old).unwrap();
    fs::write(hook_path, loader.replace(&name, "hook-main-old.cjs")).unwrap();
}

#[test]
fn adding_a_package_through_the_hook_recovers_after_a_killed_install() {
    if !cfg!(debug_assertions) || !assert_npm_available() {
        return;
    }
    const KILLED: i32 = 86;
    let (node_path, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");
    let scratch = TempDir::new().unwrap();
    let cache = scratch.path().join("cache");
    let store = scratch.path().join("store");
    let hook_path = write_isolated_hook(scratch.path());
    let aside = scratch.path().join("aside");
    let placed = scratch.path().join("placed");
    let _registry = create_warm_fixtures_shared_registry(
        &[
            (&aside, serde_json::Value::Null),
            (&placed, serde_json::Value::Null),
        ],
        &cache,
    );
    for name in ["added", "second"] {
        let manifest = format!(r#"{{"name":"{name}","version":"1.0.0"}}"#);
        let (tarball, _) = build_tgz(&[("package.json", manifest.as_bytes(), 0o644)]);
        fs::write(scratch.path().join(format!("{name}.tgz")), tarball).unwrap();
    }

    for (dir, fault, install_args) in [
        (
            &aside,
            "no-exchange,swap-aside@1",
            &["install", "../added.tgz"][..],
        ),
        (
            &placed,
            "no-exchange,swap-placed@1",
            &["-D", "install", "../added.tgz"][..],
        ),
    ] {
        fs::create_dir_all(dir.join("node_modules/.cache")).unwrap();
        fs::write(dir.join("node_modules/.cache/data"), "kept").unwrap();
        let killed = fast_path_cli_cmd(
            dir,
            &store,
            &cache,
            scratch.path(),
            Some((&node_path, &npm_dir)),
            &["--command", "install"],
            true,
        )
        .env("HOME", scratch.path())
        .env("NPM_REFLINK_TEST_FAULT", fault)
        .output()
        .unwrap();
        assert_eq!(killed.status.code(), Some(KILLED), "{fault}");
        assert!(!project_leftovers(dir).is_empty(), "{fault}");
        assert!(
            !dir.join("node_modules/.cache/data").exists(),
            "{fault}: dot entry should sit in the displaced folder before recovery"
        );

        let out = hooked_npm_cmd(dir, scratch.path(), &cache, &store, &hook_path, true)
            .env("HOME", scratch.path())
            .args(install_args)
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{fault}: {stderr}");
        assert!(
            stderr.contains("hook timeline fast-path start="),
            "{fault}: {stderr}"
        );
        assert!(
            stderr.contains("recovery: removed what an interrupted install left behind"),
            "{fault}: {stderr}"
        );
        assert_eq!(project_leftovers(dir), Vec::<String>::new(), "{fault}");
        assert_eq!(
            fs::read_to_string(dir.join("node_modules/.cache/data"))
                .ok()
                .as_deref(),
            Some("kept"),
            "{fault}"
        );
        assert!(dir.join("node_modules/added/package.json").is_file());
        assert!(dir.join("node_modules/alpha-pkg/package.json").is_file());
    }
    let placed_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(placed.join("package.json")).unwrap()).unwrap();
    assert!(
        placed_pkg["devDependencies"]["added"].is_string(),
        "-D before install should save added under devDependencies: {placed_pkg}"
    );

    let clean = hooked_npm_cmd(&placed, scratch.path(), &cache, &store, &hook_path, true)
        .env("HOME", scratch.path())
        .args(["install", "../second.tgz"])
        .output()
        .unwrap();
    let clean_stderr = stderr_str(&clean);
    assert!(clean.status.success(), "{clean_stderr}");
    assert!(
        !clean_stderr.contains("hook timeline fast-path start="),
        "clean project should skip the first run: {clean_stderr}"
    );
    assert!(placed.join("node_modules/second/package.json").is_file());
}

fn project_leftovers(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".npm-reflink-") {
            out.push(name);
        }
    }
    out.sort();
    out
}
