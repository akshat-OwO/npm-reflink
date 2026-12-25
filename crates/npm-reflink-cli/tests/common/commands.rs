use std::time::{Duration, Instant};

use super::*;

pub fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_npm-reflink"))
}

pub fn hook_bundle_path() -> &'static str {
    concat!(env!("OUT_DIR"), "/hook.bundle.cjs")
}

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("npm-reflink-core")
        .join("tests")
        .join("fixtures")
}

pub const WAIT_FOR_ENTRY_CHECK_ENV: &str = "NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK";
pub const ENTRY_CHECK_IDLE_ENV: &str = "NPM_REFLINK_TEST_ENTRY_CHECK_IDLE_MS";

pub fn isolated_npm_cmd(cwd: &Path, scratch: &Path, cache_dir: &Path) -> Command {
    let mut cmd = Command::new("npm");
    cmd.current_dir(cwd)
        .env("npm_config_userconfig", scratch.join("empty.npmrc"))
        .env(
            "npm_config_globalconfig",
            scratch.join("empty-global.npmrc"),
        )
        .env("npm_config_cache", cache_dir)
        .env("npm_config_update_notifier", "false")
        .env("npm_config_audit", "false")
        .env("npm_config_fund", "false")
        .env_remove("NODE_ENV")
        .env_remove("NODE_OPTIONS")
        .env_remove("NPM_REFLINK")
        .env_remove("NPM_REFLINK_BIN")
        .env_remove("NPM_REFLINK_DIR")
        .env_remove("NPM_REFLINK_DEBUG")
        .env_remove("NPM_REFLINK_ACTIVE_DIRS")
        .env_remove("NPM_REFLINK_TIMEOUT_MS")
        .env_remove("NPM_REFLINK_WORKER_TIMEOUT_MS")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .env_remove("npm_config_production")
        .env_remove("npm_config_install_strategy")
        .env_remove("npm_config_loglevel")
        .env_remove("npm_config_silent")
        .env_remove("npm_config_quiet")
        .env_remove("npm_config_json");
    cmd
}

pub fn write_isolated_hook(home: &Path) -> PathBuf {
    let out = Command::new(bin_path())
        .args(["hook", "path"])
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "npm-reflink hook path failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let path = PathBuf::from(&printed);
    assert_eq!(path, home.join(".npm-reflink/hook.cjs"));
    assert!(path.is_file(), "hook file should exist at {printed}");
    path
}

pub fn node_options_for_hook(hook_path: &Path) -> String {
    let s = hook_path.to_string_lossy();
    if s.chars().any(char::is_whitespace) {
        format!("--require \"{s}\"")
    } else {
        format!("--require {s}")
    }
}

pub fn hooked_npm_cmd(
    cwd: &Path,
    scratch: &Path,
    cache_dir: &Path,
    store_dir: &Path,
    hook_path: &Path,
    debug: bool,
) -> Command {
    let mut cmd = isolated_npm_cmd(cwd, scratch, cache_dir);
    cmd.env("NODE_OPTIONS", node_options_for_hook(hook_path))
        .env("NPM_REFLINK_DIR", store_dir)
        .env(WAIT_FOR_ENTRY_CHECK_ENV, "1");
    if debug {
        cmd.env("NPM_REFLINK_DEBUG", "1");
    }
    cmd
}

pub fn run_fast_path_cli(
    cwd: &Path,
    store_dir: &Path,
    cache_dir: &Path,
    scratch: &Path,
    runtime: Option<(&Path, &Path)>,
    extra_args: &[&str],
    debug: bool,
) -> std::process::Output {
    fast_path_cli_cmd(
        cwd, store_dir, cache_dir, scratch, runtime, extra_args, debug,
    )
    .output()
    .unwrap()
}

pub fn fast_path_cli_cmd(
    cwd: &Path,
    store_dir: &Path,
    cache_dir: &Path,
    scratch: &Path,
    runtime: Option<(&Path, &Path)>,
    extra_args: &[&str],
    debug: bool,
) -> Command {
    let mut cmd = Command::new(bin_path());
    cmd.arg("fast-path").arg("--cwd").arg(cwd);
    if let Some((node_path, npm_dir)) = runtime {
        cmd.arg("--node")
            .arg(node_path)
            .arg("--npm-dir")
            .arg(npm_dir);
    }
    cmd.args(extra_args)
        .env("NPM_REFLINK_DIR", store_dir)
        .env(WAIT_FOR_ENTRY_CHECK_ENV, "1")
        .env("npm_config_cache", cache_dir)
        .env("npm_config_userconfig", scratch.join("empty.npmrc"))
        .env(
            "npm_config_globalconfig",
            scratch.join("empty-global.npmrc"),
        )
        .env_remove("NODE_ENV")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .env_remove("npm_config_production")
        .env_remove("npm_config_install_strategy");
    if debug {
        cmd.env("NPM_REFLINK_DEBUG", "1");
    } else {
        cmd.env_remove("NPM_REFLINK_DEBUG");
    }
    cmd
}

#[cfg(unix)]
pub fn inherited_umask() -> npm_reflink_core::umask::Umask {
    let out = Command::new("/bin/sh")
        .args(["-c", "umask"])
        .output()
        .unwrap();
    assert!(out.status.success(), "`umask` failed in /bin/sh");
    let text = String::from_utf8_lossy(&out.stdout);
    npm_reflink_core::umask::Umask::new(u32::from_str_radix(text.trim(), 8).unwrap())
}

pub fn write_json_file(path: &Path, value: &serde_json::Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(value).unwrap()),
    )
    .unwrap();
}

pub fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn running(command: &str, dir: &Path) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .unwrap();
    let command = format!(" {command} ");
    let spellings = [dir.to_path_buf(), dir.canonicalize().unwrap()];
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(&command))
        .filter(|line| {
            spellings
                .iter()
                .any(|dir| line.contains(dir.to_str().unwrap()))
        })
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}
