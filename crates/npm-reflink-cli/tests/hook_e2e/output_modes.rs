use super::*;

const YARN_LOCK_WARNING: &str =
    "npm warn npm-reflink found yarn.lock. Updating it is not supported, so it was left as it is\n";
const FUNDING: &str = "\n2 packages are looking for funding\n  run `npm fund` for details\n";

fn contains_ansi_sgr(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && (0x30..=0x3f).contains(&bytes[i]) {
                i += 1;
            }
            while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'm' {
                return true;
            }
            if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    false
}

#[test]
fn ansi_sgr_detection_distinguishes_color_from_progress_redraws() {
    let cases = [
        ("plain text", "npm-reflink v1.0.0", false),
        (
            "progress redraws over 200ms",
            "\r\u{1b}[2K✓ Read lockfile · 3 packages  5ms\r\n\u{1b}[1A\u{1b}[2KLinked 3 packages",
            false,
        ),
        (
            "other cursor escapes",
            "\u{1b}[0K\u{1b}[3A\u{1b}[?25lhello\u{1b}[?25h",
            false,
        ),
        ("unterminated csi", "prefix \u{1b}[38;5;132", false),
        ("bare escape", "prefix \u{1b}", false),
        ("empty sgr reset", "plain\u{1b}[m", true),
        ("zero sgr reset", "plain\u{1b}[0m", true),
        ("bold style", "\u{1b}[1mnpm-reflink\u{1b}[22m", true),
        ("256-color mark", "\u{1b}[38;5;132m⣤\u{1b}[39m", true),
        ("colon truecolor", "\u{1b}[38:2::132:0:64mx\u{1b}[39m", true),
        (
            "sgr after redraw escapes",
            "\r\u{1b}[2K\u{1b}[38;5;78m✓\u{1b}[39m Read lockfile\r\n\u{1b}[1A",
            true,
        ),
        (
            "sgr after incomplete escape",
            "\u{1b}[2\u{1b}[31mred\u{1b}[39m",
            true,
        ),
    ];
    for (case, input, expected) in cases {
        assert_eq!(contains_ansi_sgr(input), expected, "{case}: {input:?}");
    }
}

#[test]
fn hook_output_modes_silent_quiet_json_and_tty() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let hook_cmd = |dir: &Path, debug: bool| {
        hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            debug,
        )
    };
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);
    let yarn_lock = proj.path().join("yarn.lock");
    fs::write(&yarn_lock, "# yarn lockfile v1\n").unwrap();

    for extra in [
        vec!["ci", "--no-audit", "--no-fund", "--silent"],
        vec!["ci", "--no-audit", "--no-fund", "-s"],
        vec!["ci", "--no-audit", "--no-fund", "--loglevel=silent"],
    ] {
        let out = hook_cmd(proj.path(), true).args(&extra).output().unwrap();
        assert!(out.status.success(), "{extra:?} failed");
        assert!(
            stderr_str(&out).contains("[npm-reflink] fast-path status=done"),
            "{extra:?} should still run Fast-Path"
        );
        assert!(!stderr_str(&out).contains("yarn.lock"), "{extra:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "{extra:?} must emit empty stdout"
        );
    }

    let env_silent = hook_cmd(proj.path(), true)
        .env("npm_config_loglevel", "silent")
        .args(["ci", "--no-audit", "--fund"])
        .output()
        .unwrap();
    assert!(env_silent.status.success());
    assert!(stderr_str(&env_silent).contains("[npm-reflink] fast-path status=done"));
    assert_eq!(String::from_utf8_lossy(&env_silent.stdout), "");

    let quiet_out = hook_cmd(proj.path(), true)
        .args(["ci", "--no-audit", "--fund", "--quiet"])
        .output()
        .unwrap();
    assert!(quiet_out.status.success());
    assert!(stderr_str(&quiet_out).contains("[npm-reflink] fast-path status=done"));
    assert_eq!(stderr_str(&quiet_out).matches(YARN_LOCK_WARNING).count(), 1);
    fs::remove_file(&yarn_lock).unwrap();
    let quiet_stdout = String::from_utf8_lossy(&quiet_out.stdout);
    assert!(
        quiet_stdout.starts_with("\nadded 3 packages in "),
        "unexpected --quiet stdout: {quiet_stdout:?}"
    );
    assert!(!quiet_stdout.contains("(npm-reflink)"));
    assert!(
        quiet_stdout.ends_with(FUNDING),
        "the funding summary follows npm's summary line: {quiet_stdout:?}"
    );

    for (args, env_json) in [
        (vec!["ci", "--no-audit", "--no-fund", "--json"], false),
        (vec!["ci", "--no-audit", "--no-fund"], true),
    ] {
        let mut cmd = hook_cmd(proj.path(), false);
        if env_json {
            cmd.env("npm_config_json", "true");
        }
        let out = cmd.args(&args).output().unwrap();
        assert!(
            out.status.success(),
            "json mode ({args:?}, env={env_json}) failed: {}",
            stderr_str(&out)
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "expected valid npm JSON output ({e}): {:?}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(parsed["added"], 3);
    }

    #[cfg(unix)]
    {
        let tty_cmd = |extra: &[&str], no_color: bool| {
            let mut c = hook_cmd(proj.path(), false);
            c.args(["ci", "--no-audit", "--no-fund"]).args(extra);
            c.env_remove("NO_COLOR")
                .env_remove("FORCE_COLOR")
                .env_remove("npm_config_color")
                .env_remove("NPM_CONFIG_COLOR")
                .env("TERM", "xterm-256color");
            if no_color {
                c.env("NO_COLOR", "1");
            }
            c
        };
        let strip_ansi = |text: &str| {
            let mut out = String::new();
            let mut chars = text.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch == '\u{1b}' && chars.peek() == Some(&'[') {
                    for next in chars.by_ref() {
                        if next.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else if ch != '\r' {
                    out.push(ch);
                }
            }
            out
        };
        if let Some(tty_out) = run_in_pty(&tty_cmd(&[], false)) {
            assert!(tty_out.status.success());
            let raw = String::from_utf8_lossy(&tty_out.stdout);
            let text = strip_ansi(&raw);
            for expected in [
                "⣤⣶⣿⣿⣶⣆",
                "npm-reflink v",
                " · fast path",
                "3 packages installed [",
                "· 3 from store · 0 downloaded",
            ] {
                assert!(
                    text.contains(expected),
                    "TTY UI lacks {expected:?}: {text:?}"
                );
            }
            assert!(
                text.lines().any(|l| l.starts_with("+ ") && l.contains('@')),
                "TTY UI lists direct dependencies: {text:?}"
            );
            assert!(
                !text.contains("added 3 packages"),
                "the UI replaces npm's summary line: {text:?}"
            );
            assert!(
                contains_ansi_sgr(&raw) && raw.contains("\u{1b}[38;5;132m"),
                "the mark is plum: {raw:?}"
            );

            let quiet = run_in_pty(&tty_cmd(&["--quiet", "--fund"], false)).unwrap();
            assert!(quiet.status.success());
            let quiet_text = strip_ansi(&String::from_utf8_lossy(&quiet.stdout));
            assert!(
                quiet_text.contains("npm-reflink v") && quiet_text.contains("3 packages installed"),
                "TTY --quiet keeps the full UI: {quiet_text:?}"
            );
            assert!(
                quiet_text.ends_with(FUNDING) && !text.contains("looking for funding"),
                "the funding summary follows the UI unless --no-fund hides it: {quiet_text:?}"
            );

            let no_color = run_in_pty(&tty_cmd(&[], true)).unwrap();
            assert!(no_color.status.success());
            let no_color_raw = String::from_utf8_lossy(&no_color.stdout);
            assert!(
                no_color_raw.contains("npm-reflink v") && !contains_ansi_sgr(&no_color_raw),
                "NO_COLOR turns color off: {no_color_raw:?}"
            );

            for silent_flag in ["--silent", "--loglevel=silent"] {
                let tty_silent = run_in_pty(&tty_cmd(&[silent_flag, "--fund"], false)).unwrap();
                assert!(tty_silent.status.success());
                let silent_text = strip_ansi(&String::from_utf8_lossy(&tty_silent.stdout));
                let lines: Vec<&str> = silent_text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                assert_eq!(lines.len(), 1, "TTY {silent_flag}: {silent_text:?}");
                assert!(
                    lines[0].starts_with("npm-reflink: 3 packages installed ["),
                    "TTY {silent_flag} shows the one-line form: {silent_text:?}"
                );
            }
        }
    }
}

#[test]
fn repeated_deprecations_are_cleaned_once_and_print_as_npm_formats_them() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const [hookPath, npmDir] = process.argv.slice(1);
const npmRedact = require(require.resolve('@npmcli/redact', { paths: [npmDir] }));
const { redactLog } = npmRedact;
let cleaned = [];
npmRedact.redactLog = (text) => {
  cleaned.push(text);
  return redactLog(text);
};
const formatter = path.join(npmDir, 'lib', 'utils', 'format.js');
const { formatWithOptions } = require(formatter);
const { writeDeprecations } = require(hookPath);

const multiline = 'Use new-api instead\n\n(See the guide)\r\n  npm i new-api\n';
const secrets = [
  'https://user:secret@example.com/x?a=1',
  `token=npm_${'a'.repeat(36)}`,
  '123e4567-e89b-12d3-a456-426614174000',
  '\x1b[31mred\x1b[39m \x1b[2J\x9b',
].join(' ');
const deprecations = [
  { id: 'old-api@1.0.0', message: multiline },
  { id: 'old-api@2.0.0', message: multiline },
  { id: '@scope/old@1.0.0', message: secrets },
  { id: '@scope/older@1.0.0', message: secrets },
  { id: '@scope/older@1.0.0', message: secrets },
  { id: 'percent@1.0.0', message: '100%s %d %% %o' },
  { id: 'no-reason@1.0.0', message: '' },
];
const prefix = ['npm', 'warn', 'deprecated'];
const expected = deprecations.map(({ id, message }) =>
  formatWithOptions({ prefix }, `${id}: ${message}`),
);
const npmCleans = cleaned.length > 0;
assert.equal(npmCleans, String(fs.readFileSync(formatter)).includes('redactLog'));

cleaned = [];
const written = [];
process.stderr.write = (text) => written.push(text);
writeDeprecations(npmDir, deprecations, false);
delete process.stderr.write;

assert.equal(written.join(''), expected.join(''));
for (const text of [multiline, '100%s %d %% %o', '123e4567-e89b-12d3-a456-426614174000']) {
  const times = cleaned.filter((input) => input.includes(text)).length;
  assert.equal(times, npmCleans ? 1 : 0, `cleaned ${times} times: ${JSON.stringify(text)}`);
}
"#;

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
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .arg(&npm_dir)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "deprecation output test failed: {}",
        stderr_str(&out),
    );
}

#[test]
fn a_converted_lockfile_is_saved_and_reported_as_npm_does() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api("a_converted_lockfile_is_saved_and_reported_as_npm_does")
    {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    for scripts in [
        serde_json::Value::Null,
        serde_json::json!({"postinstall": "node -e \"console.error('root script')\""}),
    ] {
        let with_yarn_lock = !scripts.is_null();
        let install = |hooked: bool| {
            let proj = TempDir::new().unwrap();
            let registry = create_warm_fixture(proj.path(), cache.path(), scripts.clone());
            let lock_path = proj.path().join("package-lock.json");
            let mut lock: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
            lock["lockfileVersion"] = 2.into();
            lock["packages"]["node_modules/alpha-pkg"]["deprecated"] = "use beta".into();
            lock["packages"]["node_modules/beta-pkg"]["engines"] =
                serde_json::json!({"node": ">=999"});
            write_json_file(&lock_path, &lock);
            let npmrc = proj.path().join(".npmrc");
            let config = fs::read_to_string(&npmrc).unwrap() + "lockfile-version=3\n";
            fs::write(&npmrc, config).unwrap();
            if with_yarn_lock {
                fs::write(proj.path().join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
            }
            let mut cmd = if hooked {
                hooked_npm_cmd(
                    proj.path(),
                    scratch.path(),
                    cache.path(),
                    store.path(),
                    &hook_path,
                    true,
                )
            } else {
                isolated_npm_cmd(proj.path(), scratch.path(), cache.path())
            };
            let out = cmd.arg("install").output().unwrap();
            assert!(out.status.success(), "{}", stderr_str(&out));
            let port = |text: String| text.replace(&registry.url(""), "<registry>");
            (
                port(stderr_str(&out)),
                port(fs::read_to_string(&lock_path).unwrap()),
            )
        };
        let (plain_stderr, plain_lock) = install(false);
        assert!(plain_stderr.contains("(package-lock.json) from v2 -> v3"));
        let (stderr, lock) = install(true);
        assert!(
            stderr.contains("[npm-reflink] fast-path status=done"),
            "{stderr}"
        );
        let shown: String = stderr
            .split_inclusive('\n')
            .filter(|line| {
                !line.starts_with("[npm-reflink]")
                    && !line.starts_with("npm-reflink: copy-on-write fallback for devices")
            })
            .collect();
        assert_eq!(
            shown.matches(YARN_LOCK_WARNING).count(),
            usize::from(with_yarn_lock),
            "{shown}"
        );
        assert_eq!(shown.replace(YARN_LOCK_WARNING, ""), plain_stderr);
        assert_eq!(lock, plain_lock);
    }
}

#[test]
fn counters_env_emits_structured_counts_without_debug_and_stays_silent_when_unset() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);

    let unset = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env_remove("NPM_REFLINK_COUNTERS")
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(unset.status.success(), "{}", stderr_str(&unset));
    assert!(
        !stderr_str(&unset).contains("[npm-reflink] counters "),
        "counters must not emit when unset: {}",
        stderr_str(&unset)
    );

    let enabled = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_COUNTERS", "1")
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(enabled.status.success(), "{}", stderr_str(&enabled));
    let stderr = stderr_str(&enabled);
    let mut by_source: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for line in stderr.lines() {
        if let Some(payload) = line.strip_prefix("[npm-reflink] counters ") {
            let parsed: serde_json::Value = serde_json::from_str(payload).unwrap();
            let source = parsed["source"].as_str().unwrap().to_owned();
            by_source.insert(source, parsed);
        }
    }
    let hook = by_source
        .get("hook")
        .unwrap_or_else(|| panic!("missing hook counters in stderr: {stderr}"));
    assert!(hook["hook_bundle_bytes"].as_u64().unwrap() > 0);
    assert_eq!(hook["hook_compiled"], 1);
    assert_eq!(hook["spawn_fast_path"], 1);

    let fp = by_source
        .get("fast-path")
        .unwrap_or_else(|| panic!("missing fast-path counters in stderr: {stderr}"));
    let materialized = fp["pkg_clonefile"].as_u64().unwrap()
        + fp["pkg_reflink"].as_u64().unwrap()
        + fp["pkg_hardlink"].as_u64().unwrap()
        + fp["pkg_copy"].as_u64().unwrap();
    assert_eq!(materialized, 3, "expected 3 packages materialized: {fp}");
    assert!(fp["store_lookup"].as_u64().unwrap() >= 3, "{fp}");
    assert!(fp["store_hit"].as_u64().unwrap() >= 3, "{fp}");
    assert!(fp["fs_lstat"].as_u64().unwrap() > 0, "{fp}");
    assert!(fp["fs_stat"].as_u64().unwrap() > 0, "{fp}");
}
