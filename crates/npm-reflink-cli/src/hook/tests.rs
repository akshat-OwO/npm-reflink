use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Barrier},
    thread,
};

use npm_reflink_testing::TempDir;

use super::{MAIN_TEMPLATE, ensure_hook_file};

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
  'uninstall', 'up', 'update', 'upgrade', 'version'];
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
fn main_module_is_ascii_so_v8_keeps_it_in_one_byte_strings() {
    assert!(MAIN_TEMPLATE.is_ascii());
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
