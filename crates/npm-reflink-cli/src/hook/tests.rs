use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Barrier},
    thread,
};

use npm_reflink_testing::TempDir;

use super::{MAIN_TEMPLATE, ensure_hook_file, hook_file_path, refresh_stale_hook};

fn hook_main_module(loader: &str) -> Option<&str> {
    loader.lines().find_map(|line| {
        line.strip_prefix("const MAIN_MODULE = \"")?
            .strip_suffix("\";")
    })
}

fn dir_names(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn concurrent_hook_writers_leave_the_loader_naming_an_existing_main_module() {
    const WRITERS: usize = 6;
    for round in 0..20 {
        let home = TempDir::new().unwrap();
        let dir = home.path().join(".npm-reflink");
        let barrier = Arc::new(Barrier::new(WRITERS));
        let writers: Vec<_> = (0..WRITERS)
            .map(|i| {
                let home = home.path().to_owned();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let bin = PathBuf::from(format!("/opt/{i}/npm-reflink"));
                    barrier.wait();
                    ensure_hook_file(&home, Some(&bin)).unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let loader = fs::read_to_string(dir.join("hook.cjs")).unwrap();
        let main = hook_main_module(&loader).unwrap();
        assert!(dir.join(main).is_file(), "round {round}: {main} is missing");
        let mains: Vec<_> = dir_names(&dir)
            .into_iter()
            .filter(|name| name.to_string_lossy().starts_with("hook-main-"))
            .collect();
        assert_eq!(mains, vec![OsString::from(main)], "round {round}");
    }
}

#[test]
fn a_hook_file_that_differs_in_any_way_is_written_again() {
    let bin = Path::new("/opt/npm-reflink");
    let home = TempDir::new().unwrap();
    let hook = hook_file_path(home.path());
    let options = format!("--require \"{}\"", hook.display()).replace('\\', "\\\\");
    let env = BTreeMap::from([("NODE_OPTIONS".to_owned(), options)]);
    let install = |bin| refresh_stale_hook(&env, home.path(), Some(bin)).unwrap();
    ensure_hook_file(home.path(), Some(bin)).unwrap();
    let loader = fs::read_to_string(&hook).unwrap();
    let main = hook.with_file_name(hook_main_module(&loader).unwrap());
    let main_text = fs::read_to_string(&main).unwrap();
    assert_eq!(install(bin), None, "a current hook stays");

    for (case, found) in [
        ("edited", loader.replace("'use strict'", "'use strict' ")),
        ("cut off", loader[..loader.len() / 2].to_owned()),
        ("empty", String::new()),
        (
            "of another version",
            loader.replacen(super::HOOK_VERSION, "9.9.9", 1),
        ),
        (
            "naming another main module",
            loader.replace("hook-main-", "hook-main-0"),
        ),
    ] {
        fs::write(&hook, found).unwrap();
        assert!(install(bin).is_some(), "{case}: an install notices it");
        assert_eq!(fs::read_to_string(&hook).unwrap(), loader, "{case}");
    }
    for (case, found) in [
        ("edited", main_text.replace("'use strict'", "'use strict' ")),
        ("cut off", main_text[..main_text.len() / 2].to_owned()),
    ] {
        fs::write(&main, found).unwrap();
        ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(fs::read_to_string(&main).unwrap(), main_text, "{case} main");
    }

    let moved = Path::new("/usr/local/npm-reflink");
    assert!(install(moved).is_some(), "the binary moved");
    let loader = fs::read_to_string(&hook).unwrap();
    let main = hook.with_file_name(hook_main_module(&loader).unwrap());
    let recorded = "const RECORDED_BIN = \"/usr/local/npm-reflink\";";
    assert!(fs::read_to_string(main).unwrap().contains(recorded));
}

#[test]
fn writing_the_hook_keeps_the_code_caches_of_both_its_parts() {
    const KINDS: [&str; 4] = ["", "partial-", "later-", "later-used-"];
    let home = TempDir::new().unwrap();
    let bin = Path::new("/opt/npm-reflink");
    let hook = ensure_hook_file(home.path(), Some(bin)).unwrap();
    let main = hook_main_module(&fs::read_to_string(&hook).unwrap())
        .unwrap()
        .to_owned();
    let caches_of = |main: &str| {
        KINDS.map(|kind| {
            hook.with_file_name(format!("{main}.{kind}v26.1.0-linux-x64-0123abcd.v8cache"))
        })
    };
    let current = caches_of(&main);
    let stale = caches_of("hook-main-0123456789abcdef.cjs");
    let unknown = hook.with_file_name(format!("{main}.other-v26.1.0-linux-x64-0123abcd.v8cache"));
    for file in current.iter().chain(&stale).chain([&unknown]) {
        fs::write(file, "").unwrap();
    }
    fs::write(&hook, "an older hook").unwrap();
    ensure_hook_file(home.path(), Some(bin)).unwrap();
    for file in &current {
        assert!(file.is_file(), "{} is gone", file.display());
    }
    for file in stale.iter().chain([&unknown]) {
        assert!(!file.exists(), "{} is left", file.display());
    }
}

#[test]
fn each_node_and_set_of_flags_keeps_its_own_code_cache() {
    let scratch = TempDir::new().unwrap();
    let hook = ensure_hook_file(scratch.path(), None).unwrap();
    let npm = scratch.path().join("npm");
    fs::create_dir_all(npm.join("bin")).unwrap();
    fs::write(npm.join("bin/npm-cli.js"), "").unwrap();
    let too_old = r#"{"name":"npm","version":"1.0.0"}"#;
    fs::write(npm.join("package.json"), too_old).unwrap();
    let entry = npm.join("bin/npm-cli.js");
    let require = format!("--require \"{}\"", hook.display()).replace('\\', "\\\\");
    let limited = format!("--stack-trace-limit=7 {require}");
    let preload = scratch.path().join("other-node.cjs");
    let other_node = "Object.defineProperty(process, 'execPath', { value: '/other/node' });\n\
        process.env.NODE_OPTIONS = process.env.ONLY_THE_HOOK;\n";
    fs::write(&preload, other_node).unwrap();
    let another_node = format!("--require={} {require}", preload.display()).replace('\\', "/");
    let caches = || -> BTreeMap<_, _> {
        dir_names(hook.parent().unwrap())
            .into_iter()
            .filter(|name| name.to_string_lossy().ends_with(".v8cache"))
            .map(|name| {
                let written = fs::metadata(hook.with_file_name(&name)).unwrap();
                (name, written.modified().unwrap())
            })
            .collect()
    };
    let starts = [
        ("only the hook", &require, None),
        ("a V8 flag in NODE_OPTIONS", &limited, None),
        ("a V8 flag on the command line", &require, Some("--no-opt")),
        ("another Node with only the hook", &another_node, None),
    ];
    let start = |(case, options, flag): (&str, &String, Option<&str>)| {
        let args: Vec<_> = flag
            .into_iter()
            .chain([entry.to_str().unwrap(), "ci"])
            .collect();
        let env = [
            ("NODE_OPTIONS", options.as_str()),
            ("ONLY_THE_HOOK", require.as_str()),
        ];
        let ran = run_node(&args, &env).is_some();
        assert!(ran || std::env::var_os("CI").is_none(), "{case}: no Node");
        ran
    };
    if !starts.into_iter().all(start) {
        return;
    }
    let written = caches();
    let of_the_later_part = written
        .keys()
        .filter(|name| name.to_string_lossy().contains(".later-"))
        .count();
    assert_eq!(
        (written.len() - of_the_later_part, of_the_later_part),
        (starts.len(), starts.len()),
        "caches overwrite each other: {written:?}"
    );
    assert!(starts.into_iter().all(start));
    assert_eq!(caches(), written, "a second start writes a cache again");
}

#[test]
fn both_parts_of_the_hook_come_from_the_text_read_at_the_start() {
    let scratch = TempDir::new().unwrap();
    let hook = ensure_hook_file(scratch.path(), None).unwrap();
    let npm = scratch.path().join("npm");
    fs::create_dir_all(npm.join("bin")).unwrap();
    let too_old = r#"{"name":"npm","version":"1.0.0"}"#;
    fs::write(npm.join("package.json"), too_old).unwrap();
    let entry = npm.join("bin/npm-cli.js");
    let script = r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const file = Object.keys(require.cache).find((name) => name.includes('hook-main-'));
const text = fs.readFileSync(file, 'utf8');
const placeOfError = ({ patchBinLinksFixBin }) => {
  try {
    return patchBinLinksFixBin();
  } catch (err) {
    return err.stack.split('\n')[1];
  }
};
const hook = require.cache[file].exports;
fs.writeFileSync(file, 'an upgrade replaced this file');
const place = placeOfError(hook);
for (const name of Object.getOwnPropertyNames(hook)) {
  assert.notEqual(hook[name], undefined, name);
  if (typeof hook[name] === 'function') {
    assert.throws(() => hook[name].caller, TypeError, `${name} runs in sloppy mode`);
  }
}
fs.writeFileSync(file, text);
delete require.cache[file];
assert.match(place, /hook-main-/);
assert.equal(place, placeOfError(require(file)), 'an error names another place');
";
    fs::write(&entry, script).unwrap();
    let require = format!("--require \"{}\"", hook.display()).replace('\\', "\\\\");
    for start in ["without a code cache", "with a code cache"] {
        let ran = run_node(
            &[entry.to_str().unwrap(), "ci"],
            &[("NODE_OPTIONS", &require)],
        );
        assert!(
            ran.is_some() || std::env::var_os("CI").is_none(),
            "{start}: Node is required in CI"
        );
    }
}

#[test]
fn loader_and_main_module_only_read_files_for_npm_entry_points() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/hook");
    let script = r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
assert.equal(process.argv.length, 3);
for (const file of process.argv.slice(1)) {
  const script = new vm.Script(fs.readFileSync(file, 'utf8'), {filename: file});
  // Stop at the first file read. The loader looks up the main module and
  // the main module looks up npm's package.json only for npm entry points.
  for (const [entry, resolved, optOut, expectedReads] of [
    [undefined, null, false, 0],
    ['npm', '/npm/bin/npm-cli.js', true, 0],
    ['npm', '/other/bin/npm-cli.js', false, 0],
    ['npm', '/npm/bin/npm-cli.js', false, 1],
    ['npm', '/npm/lib/cli.js', false, 1],
    ['npm', 'C:\\NPM\\BIN\\NPM-CLI.JS', false, 1],
  ]) {
    const reads = [];
    const requires = [];
    script.runInNewContext({
      __dirname: '/hook', module: {},
      process: {
        argv: ['node', entry, 'ci'], env: optOut ? {NPM_REFLINK: '0'} : {},
        platform: resolved?.startsWith('C:') ? 'win32' : 'linux',
      },
      require(id) {
        requires.push(id);
        if (id !== 'node:fs') return require(id);
        return {
          realpathSync: path => path === entry ? resolved : path,
          readFileSync(path) { reads.push(path); throw new Error('fixture ends here'); },
        };
      },
    });
    const label = JSON.stringify({file, entry, resolved, optOut, reads});
    assert.equal(reads.length, expectedReads, label);
    if (!entry || optOut) assert.deepEqual(requires, [], label);
  }
}
";
    let result = run_node(
        &[
            "-e",
            script,
            &format!("{root}/loader.cjs"),
            concat!(env!("OUT_DIR"), "/hook.bundle.cjs"),
        ],
        &[],
    );
    assert!(
        result.is_some() || std::env::var_os("CI").is_none(),
        "Node is required in CI"
    );
}

#[test]
fn loader_opens_the_main_module_for_every_command_it_handles() {
    let script = r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const [, loader, main] = process.argv;
const { parseNpmCommand } = require(main);
const names = ['access', 'add', 'audit', 'ci', 'clean-install', 'dedupe', 'exec', 'i', 'install',
  'install-ci-test', 'install-test', 'link', 'ls', 'rb', 'rebuild', 'run', 'test', 'udpate',
  'uninstall', 'un', 'uninst', 'unlink', 'unl', 'remove', 'rem', 'rm', 'r', 're', 'up', 'update', 'upgrade', 'version'];
const script = new vm.Script(fs.readFileSync(loader, 'utf8'));
for (const name of names) {
  for (const args of [[name], ['--silent', name], [name, '--omit', 'dev']]) {
    let opened = false;
    script.runInNewContext({
      __dirname: '/hook', module: {},
      process: {argv: ['node', '/npm/bin/npm-cli.js', ...args], env: {}, platform: 'linux'},
      require: id => id !== 'node:fs' ? require(id) : {
        realpathSync: path => path,
        readFileSync() { opened = true; throw new Error('fixture ends here'); },
      },
    });
    assert.equal(opened, parseNpmCommand(args) !== null, args.join(' '));
  }
}
";
    let result = run_node(
        &[
            "-e",
            script,
            concat!(env!("CARGO_MANIFEST_DIR"), "/hook/loader.cjs"),
            concat!(env!("OUT_DIR"), "/hook.bundle.cjs"),
        ],
        &[],
    );
    assert!(
        result.is_some() || std::env::var_os("CI").is_none(),
        "Node is required in CI"
    );
}

#[test]
fn loader_emits_hook_counters_only_when_enabled() {
    let scratch = TempDir::new().unwrap();
    let recorded_bin = scratch.path().join("caf\u{00e9}/npm-reflink");
    let hook = ensure_hook_file(scratch.path(), Some(&recorded_bin)).unwrap();
    let main_len = fs::read_dir(hook.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("hook-main-")
        })
        .unwrap()
        .metadata()
        .unwrap()
        .len();
    let npm = scratch.path().join("npm");
    fs::create_dir_all(npm.join("bin")).unwrap();
    fs::write(npm.join("bin/npm-cli.js"), "").unwrap();
    fs::write(
        npm.join("package.json"),
        r#"{"name":"npm","version":"1.0.0"}"#,
    )
    .unwrap();
    let entry = npm.join("bin/npm-cli.js");
    let require = format!("--require \"{}\"", hook.display()).replace('\\', "\\\\");

    let run = |counters_on: bool| -> Option<String> {
        let mut cmd = Command::new("node");
        cmd.args([entry.to_str().unwrap(), "ci"])
            .env_remove("NPM_REFLINK")
            .env_remove("NPM_REFLINK_DEBUG")
            .env_remove("NPM_REFLINK_COUNTERS")
            .env("NODE_OPTIONS", &require);
        if counters_on {
            cmd.env("NPM_REFLINK_COUNTERS", "1");
        }
        let out = cmd.output().ok()?;
        assert!(
            out.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(String::from_utf8_lossy(&out.stderr).into_owned())
    };

    let Some(unset_stderr) = run(false) else {
        assert!(std::env::var_os("CI").is_none(), "Node is required in CI");
        return;
    };
    assert!(
        !unset_stderr.contains("[npm-reflink] counters "),
        "unset must stay silent: {unset_stderr}"
    );

    let on_stderr = run(true).unwrap();
    let line = on_stderr
        .lines()
        .find(|l| l.starts_with("[npm-reflink] counters "))
        .unwrap_or_else(|| panic!("expected counter line, got: {on_stderr}"));
    let parsed: serde_json::Value =
        serde_json::from_str(&line["[npm-reflink] counters ".len()..]).unwrap();
    assert_eq!(parsed["source"], "hook");
    assert_eq!(parsed["hook_bundle_bytes"].as_u64().unwrap(), main_len);
    assert_eq!(parsed["hook_compiled"], 1);
    assert_eq!(parsed["hook_v8_cache_hit"], 1);
    assert_eq!(parsed["hook_v8_cache_miss"], 0);
}

#[test]
fn damaged_first_part_code_cache_is_replaced_by_partial_cache_on_fallback() {
    let scratch = TempDir::new().unwrap();
    let hook = ensure_hook_file(scratch.path(), None).unwrap();
    let npm = scratch.path().join("npm");
    fs::create_dir_all(npm.join("bin")).unwrap();
    fs::write(npm.join("bin/npm-cli.js"), "").unwrap();
    fs::write(
        npm.join("package.json"),
        r#"{"name":"npm","version":"1.0.0"}"#,
    )
    .unwrap();
    let entry = npm.join("bin/npm-cli.js");
    let require = format!("--require \"{}\"", hook.display()).replace('\\', "\\\\");
    let run = |counters: bool| -> Option<String> {
        let mut cmd = Command::new("node");
        cmd.args([entry.to_str().unwrap(), "ci"])
            .env_remove("NPM_REFLINK")
            .env_remove("NPM_REFLINK_DEBUG")
            .env_remove("NPM_REFLINK_COUNTERS")
            .env("NODE_OPTIONS", &require);
        if counters {
            cmd.env("NPM_REFLINK_COUNTERS", "1");
        }
        let out = cmd.output().ok()?;
        assert!(
            out.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(String::from_utf8_lossy(&out.stderr).into_owned())
    };
    if run(false).is_none() {
        assert!(std::env::var_os("CI").is_none(), "Node is required in CI");
        return;
    }
    let dir = hook.parent().unwrap();
    let partial = dir_names(dir)
        .into_iter()
        .find(|name| {
            let s = name.to_string_lossy();
            s.contains(".partial-") && s.ends_with(".v8cache")
        })
        .expect("fallback start must write a partial cache");
    let final_name = partial.to_string_lossy().replacen(".partial-", ".", 1);
    let partial_path = dir.join(&partial);
    let final_path = dir.join(&final_name);
    fs::remove_file(&partial_path).unwrap();
    fs::write(&final_path, "damaged").unwrap();

    run(false).unwrap();
    assert!(
        !final_path.exists(),
        "rejected final cache should be removed"
    );
    assert!(partial_path.is_file(), "partial cache should be rewritten");

    let stderr = run(true).unwrap();
    let line = stderr
        .lines()
        .find(|l| l.starts_with("[npm-reflink] counters "))
        .unwrap_or_else(|| panic!("expected counter line, got: {stderr}"));
    let parsed: serde_json::Value =
        serde_json::from_str(&line["[npm-reflink] counters ".len()..]).unwrap();
    assert_eq!(parsed["hook_v8_cache_hit"], 1);
    assert_eq!(parsed["hook_v8_cache_miss"], 0);

    fs::remove_file(&partial_path).unwrap();
    fs::write(&final_path, "damaged").unwrap();
    let repair_script = format!(
        "require('node:fs').writeFileSync({}, 'repaired');\n",
        serde_json::to_string(&final_path.to_string_lossy()).unwrap()
    );
    fs::write(&entry, repair_script).unwrap();
    run(false).unwrap();
    assert_eq!(
        fs::read_to_string(&final_path).unwrap(),
        "repaired",
        "fallback exit must not unlink a main cache repaired concurrently"
    );
}

#[test]
fn main_module_is_ascii_so_v8_keeps_it_in_one_byte_strings() {
    assert!(MAIN_TEMPLATE.is_ascii());
}

#[cfg(debug_assertions)]
#[test]
fn ensure_hook_file_refuses_real_home_under_test_sandbox_and_allows_temp_home() {
    use npm_reflink_core::store::{TEST_SANDBOX_ENV, real_user_home, test_sandbox_active};

    assert!(
        test_sandbox_active(),
        "{TEST_SANDBOX_ENV}=1 must be active in cargo test"
    );
    if let Some(real_home) = real_user_home() {
        let err = ensure_hook_file(&real_home, None).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
        assert!(
            err.to_string().contains(TEST_SANDBOX_ENV),
            "expected sandbox error message, got: {err}"
        );
    }

    let temp = TempDir::new().unwrap();
    let hook = ensure_hook_file(temp.path(), None).unwrap();
    assert!(hook.is_file());
}

fn run_node(args: &[&str], env: &[(&str, &str)]) -> Option<String> {
    let mut cmd = Command::new("node");
    cmd.args(args)
        .env_remove("NODE_OPTIONS")
        .env_remove("NPM_REFLINK");
    cmd.envs(env.iter().copied());
    let out = cmd.output().ok()?;
    assert!(
        out.status.success(),
        "node {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).unwrap())
}
