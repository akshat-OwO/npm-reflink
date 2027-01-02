#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

#[cfg(test)]
#[cfg(unix)]
mod parity;

#[cfg(test)]
mod verify;

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, SystemTime},
};

use common::{bin_path, fixtures_dir};
use npm_reflink_testing::TempDir;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
}

#[cfg(test)]
impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        Self { _tmp: tmp, home }
    }

    fn run(&self, args: &[&str], vars: &[(&str, &Path)]) -> Output {
        let mut cmd = Command::new(bin_path());
        cmd.args(args)
            .current_dir(&self.home)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh");
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        for (key, value) in vars {
            cmd.env(key, value);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str], vars: &[(&str, &Path)]) -> String {
        let out = self.run(args, vars);
        assert!(
            out.status.success(),
            "{args:?} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

#[cfg(test)]
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn cli_without_arguments_is_silent_and_help_lists_public_commands() {
    let sb = Sandbox::new();
    let startup = sb.run(&[], &[]);
    assert!(startup.status.success(), "{startup:?}");
    assert!(
        startup.stdout.is_empty() && startup.stderr.is_empty(),
        "{startup:?}"
    );
    let help = sb.ok(&["--help"], &[]);
    let commands: Vec<_> = help
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for public in [
        "enable", "disable", "status", "verify", "gc", "doctor", "hook",
    ] {
        assert!(commands.contains(&public), "missing {public}: {help}");
    }
    for internal in [
        "plan",
        "fast-path",
        "worker",
        "reap-trash",
        "rollback-publication",
        "relink-bins",
        "ingest-stream",
    ] {
        assert!(!help.contains(internal), "exposed {internal}: {help}");
    }
}

#[cfg(unix)]
#[test]
fn enable_twice_then_disable_restores_original_bytes() {
    use std::os::unix::fs::PermissionsExt as _;

    let sb = Sandbox::new();
    let home = &sb.home;
    let zdot = home.join("zdot");
    fs::create_dir(&zdot).unwrap();
    let zshrc = b"export NODE_OPTIONS=\"--max-old-space-size=4096\"\nalias ll='ls -l'".to_vec();
    fs::write(zdot.join(".zshrc"), &zshrc).unwrap();
    fs::set_permissions(zdot.join(".zshrc"), fs::Permissions::from_mode(0o600)).unwrap();
    let dotfiles = home.join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let bashrc = b"# bash\nexport NODE_OPTIONS=--trace-warnings\n".to_vec();
    fs::write(dotfiles.join("bashrc"), &bashrc).unwrap();
    std::os::unix::fs::symlink("dotfiles/bashrc", home.join(".bashrc")).unwrap();
    fs::create_dir_all(home.join(".config/fish")).unwrap();
    fs::write(home.join(".zshrc"), "# shadowed\n").unwrap();

    let vars = [("ZDOTDIR", zdot.as_path())];
    let first = sb.ok(&["enable"], &vars);
    let hook = home.join(".npm-reflink/hook.cjs");
    assert!(hook.is_file());
    assert!(
        first.contains("created   ~/.config/fish/conf.d/npm-reflink.fish"),
        "{first}"
    );
    assert!(first.contains("updated   ~/zdot/.zshrc"), "{first}");
    assert!(
        first.contains("updated   ~/.bashrc -> ~/dotfiles/bashrc"),
        "{first}"
    );

    let after_first = fs::read(zdot.join(".zshrc")).unwrap();
    let text = String::from_utf8(after_first.clone()).unwrap();
    assert!(text.starts_with(std::str::from_utf8(&zshrc).unwrap()));
    assert!(text.contains("# >>> npm-reflink >>>\n"));
    assert!(text.contains(&format!("--require {}", hook.display())));
    assert!(text.ends_with("# <<< npm-reflink <<<\n"));
    assert_eq!(mode(&zdot.join(".zshrc")), 0o600);
    assert!(
        fs::symlink_metadata(home.join(".bashrc"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::read(home.join(".zshrc")).unwrap(), b"# shadowed\n");

    let second = sb.ok(&["enable"], &vars);
    assert!(
        !second.contains("updated") && !second.contains("created"),
        "{second}"
    );
    assert_eq!(fs::read(zdot.join(".zshrc")).unwrap(), after_first);

    let node_options = format!("--max-old-space-size=4096 --require {}", hook.display());
    let status = sb.ok(&["status"], &[("NODE_OPTIONS", Path::new(&node_options))]);
    assert!(status.contains("Hook:     active"), "{status}");

    let off = sb.ok(&["disable"], &vars);
    assert!(
        off.contains("deleted ~/.config/fish/conf.d/npm-reflink.fish"),
        "{off}"
    );
    assert_eq!(fs::read(zdot.join(".zshrc")).unwrap(), zshrc);
    assert_eq!(fs::read(dotfiles.join("bashrc")).unwrap(), bashrc);
    assert_eq!(fs::read(home.join(".zshrc")).unwrap(), b"# shadowed\n");
    assert!(
        fs::symlink_metadata(home.join(".bashrc"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(mode(&zdot.join(".zshrc")), 0o600);
    assert!(!home.join(".config/fish/conf.d/npm-reflink.fish").exists());
    assert!(hook.is_file());
    for dir in [&zdot, &dotfiles, &home.join(".config/fish/conf.d")] {
        for entry in fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().contains(".npm-reflink-"),
                "{name:?}"
            );
        }
    }

    let again = sb.ok(&["disable"], &vars);
    assert!(
        again.contains("not enabled in any shell profile"),
        "{again}"
    );
}

const UNGUARDED_SH: &str = r#"case " ${NODE_OPTIONS-} " in
  *' --require /old/hook.cjs '*) ;;
  *) export NODE_OPTIONS="${NODE_OPTIONS:+$NODE_OPTIONS }"'--require /old/hook.cjs' ;;
esac"#;

const UNGUARDED_FISH: &str = r#"if not string replace -q -- ' --require /old/hook.cjs ' '' " $NODE_OPTIONS "
    if test -n "$NODE_OPTIONS"
        set -gx NODE_OPTIONS "$NODE_OPTIONS"' --require /old/hook.cjs'
    else
        set -gx NODE_OPTIONS '--require /old/hook.cjs'
    end
end"#;

#[cfg(test)]
fn node_options_after_startup(
    program: &Path,
    flags: &[&str],
    profile: &Path,
    inherited: Option<&str>,
) -> String {
    let home = profile.parent().unwrap();
    let mut cmd = Command::new(program);
    cmd.args(flags)
        .args(["-c", r#"source "$PROFILE"; printf %s "$NODE_OPTIONS""#])
        .env_clear()
        .env("HOME", home)
        .env("PATH", home.join("no-programs"))
        .env("PROFILE", profile);
    if let Some(value) = inherited {
        cmd.env("NODE_OPTIONS", value);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{program:?} with {inherited:?}: {out:?}"
    );
    String::from_utf8(out.stdout).unwrap()
}

#[cfg(unix)]
#[test]
fn upgraded_profile_loads_the_hook_only_while_its_file_exists() {
    let mut sb = Sandbox::new();
    sb.home = sb.home.join("it's a home");
    let hook = sb.home.join(".npm-reflink/hook.cjs");
    let fragment = format!("--require \"{}\"", hook.display());
    let appended = format!("--trace-warnings {fragment}");
    let search_path = std::env::var_os("PATH").unwrap();

    for (shell, flags, profile, unguarded) in [
        ("zsh", &["-f"][..], ".zshrc", UNGUARDED_SH),
        ("bash", &["--noprofile", "--norc"], ".bashrc", UNGUARDED_SH),
        (
            "fish",
            &["--no-config"],
            ".config/fish/conf.d/npm-reflink.fish",
            UNGUARDED_FISH,
        ),
    ] {
        let profile = sb.home.join(profile);
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        let old = format!(
            "# mine\n\n# >>> npm-reflink >>>\n# Added by `npm-reflink enable`; remove with \
             `npm-reflink disable`.\n{unguarded}\n# <<< npm-reflink <<<\n"
        );

        fs::write(&profile, &old).unwrap();
        sb.ok(&["disable"], &[]);
        assert_eq!(fs::read_to_string(&profile).unwrap(), "# mine\n", "{shell}");

        fs::write(&profile, &old).unwrap();
        let first = sb.ok(&["enable", "--shell", shell], &[]);
        assert!(first.contains("  updated "), "{shell}: {first}");
        let upgraded = fs::read_to_string(&profile).unwrap();
        assert!(!upgraded.contains("/old/hook.cjs"), "{shell}: {upgraded}");
        let second = sb.ok(&["enable", "--shell", shell], &[]);
        assert!(second.contains("  unchanged "), "{shell}: {second}");
        assert_eq!(fs::read_to_string(&profile).unwrap(), upgraded, "{shell}");
        let printed = sb.ok(&["enable", "--print", "--shell", shell], &[]);
        assert_eq!(upgraded, format!("# mine\n\n{printed}"), "{shell}");

        let program = std::env::split_paths(&search_path)
            .map(|dir| dir.join(shell))
            .find(|path| path.is_file());
        if let Some(program) = program {
            for (inherited, expected) in [
                (None, fragment.as_str()),
                (Some("--trace-warnings"), &appended),
                (Some(&appended), &appended),
            ] {
                let loaded = node_options_after_startup(&program, flags, &profile, inherited);
                assert_eq!(loaded, expected, "{shell} with {inherited:?}");
            }
            fs::remove_file(&hook).unwrap();
            for inherited in [None, Some("--trace-warnings")] {
                let loaded = node_options_after_startup(&program, flags, &profile, inherited);
                assert_eq!(
                    loaded,
                    inherited.unwrap_or_default(),
                    "{shell} without the hook file, with {inherited:?}"
                );
            }
        } else {
            eprintln!("{shell} is not on PATH; its snippet did not run");
        }

        sb.ok(&["disable"], &[]);
        assert_eq!(fs::read_to_string(&profile).unwrap(), "# mine\n", "{shell}");
    }
}

#[test]
fn status_and_gc_use_npm_reflink_dir() {
    let sb = Sandbox::new();
    let store = sb.home.join("store");
    let shard = store.join("v2/packages/ab");
    let entry = shard.join("c".repeat(126));
    fs::create_dir_all(&entry).unwrap();
    fs::write(
        entry.join("package.json"),
        r#"{"name":"old-pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::File::open(&entry)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60 * 86_400))
        .unwrap();
    let vars = [("NPM_REFLINK_DIR", store.as_path())];

    fs::write(
        store.join("v2/repairs"),
        "{\"at\":1700000000,\"package\":\"old-pkg@1.0.0\",\"integrity\":\"sha512-x\",\
         \"damage\":\"`index.js` is missing\"}\nnot a repair\n",
    )
    .unwrap();
    let status = sb.ok(&["status"], &vars);
    assert!(
        status.contains("Repairs:  1 (last: old-pkg@1.0.0 on 2023-11-14"),
        "{status}"
    );
    assert!(status.contains("`index.js` is missing)"), "{status}");
    assert!(
        status.starts_with("Store:    ~/store\nEntries:  1\n"),
        "{status}"
    );
    assert!(status.contains("Oldest:   old-pkg@1.0.0"), "{status}");
    assert!(status.contains("Hook:     inactive"), "{status}");

    let dry = sb.ok(&["gc", "--dry-run"], &vars);
    assert!(dry.contains("Would remove 1 entry unused for 30d"), "{dry}");
    assert!(entry.is_dir());
    let kept = sb.ok(&["gc", "--older-than", "90d"], &vars);
    assert!(kept.starts_with("Removed 0 entries"), "{kept}");
    let gone = sb.ok(&["gc"], &vars);
    assert!(gone.starts_with("Removed 1 entry"), "{gone}");
    assert!(!entry.exists());
    assert_eq!(fs::read_dir(&shard).unwrap().count(), 0);

    let bad = sb.run(&["gc", "--older-than", "soon"], &vars);
    assert!(!bad.status.success());
}

#[test]
fn doctor_runs_against_the_sandbox() {
    let sb = Sandbox::new();
    sb.ok(&["enable", "--shell", "zsh"], &[]);
    let out = sb.ok(&["doctor"], &[]);
    let v = env!("CARGO_PKG_VERSION");
    assert!(out.starts_with("npm-reflink doctor\n"), "{out}");
    assert!(out.contains(&format!(", hook {v}\n")), "{out}");
    assert!(
        out.contains("warn  NODE_OPTIONS  does not load ~/.npm-reflink/hook.cjs"),
        "{out}"
    );
    assert!(
        out.contains("ok    store         ~/.npm-reflink is writable"),
        "{out}"
    );
    assert!(out.contains("  filesystem    store <-> ~: "), "{out}");
}

#[cfg(test)]
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Stdio::from(writer)
}

#[cfg(test)]
fn sandboxed(home: &Path, args: &[&str], runtime: bool) -> Command {
    let mut cmd = Command::new(bin_path());
    cmd.args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/zsh")
        .env("NPM_REFLINK_DIR", home.join("store"))
        .env("npm_config_userconfig", home.join("none.npmrc"))
        .env("npm_config_globalconfig", home.join("none-global.npmrc"))
        .stdin(Stdio::null());
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    if runtime {
        cmd.arg("--cwd")
            .arg(fixtures_dir().join("multi-blocker"))
            .args(["--os", "darwin", "--cpu", "arm64", "--node"])
            .arg(home.join("fake/bin/node"))
            .arg("--npm-dir")
            .arg(home.join("fake/lib/node_modules/npm"))
            .args(["--", "ci"]);
    }
    cmd
}

#[test]
fn commands_handle_closed_stdout_and_stderr_cleanly() {
    let sb = Sandbox::new();
    let home = &sb.home;
    let assert_no_panic = |what: &str, out: &Output| {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(101), "{what} panicked:\n{stderr}");
        assert!(!stderr.contains("panicked"), "{what} panicked:\n{stderr}");
    };

    let out = sandboxed(home, &["plan", "--all-reasons"], true)
        .stdout(closed_pipe())
        .output()
        .unwrap();
    assert_no_panic("plan --all-reasons", &out);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "{out:?}");

    let out = sandboxed(home, &["fast-path"], true)
        .stdout(closed_pipe())
        .output()
        .unwrap();
    assert_no_panic("fast-path", &out);
    assert_eq!(out.status.code(), Some(0));

    let out = sandboxed(home, &["fast-path"], true)
        .env("NPM_REFLINK_DEBUG", "1")
        .stderr(closed_pipe())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["status"], "fallback", "{answer}");

    let mut child = sandboxed(
        home,
        &["rollback-publication", "--cwd", ".", "--command", "bogus"],
        false,
    )
    .stdin(Stdio::piped())
    .stderr(closed_pipe())
    .spawn()
    .unwrap();
    let _ = child.stdin.take().unwrap().write_all(b"[]");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn test_sandbox_refuses_cli_writes_to_real_home_and_allows_temp_home() {
    use npm_reflink_core::store::{TEST_SANDBOX_ENV, real_user_home};

    let Some(real_home) = real_user_home() else {
        return;
    };
    let sb = Sandbox::new();
    let cases: &[(&str, &[&str])] = &[
        ("hook path", &["hook", "path"]),
        ("enable", &["enable", "--shell", "zsh"]),
        ("disable", &["disable"]),
        ("gc", &["gc", "--dry-run"]),
        ("verify", &["verify"]),
    ];
    for (case, args) in cases {
        let out = sb.run(
            args,
            &[("HOME", &real_home), (TEST_SANDBOX_ENV, Path::new("1"))],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{case}: expected sandbox refusal against real home `{}`",
            real_home.display()
        );
        assert!(
            stderr.contains(TEST_SANDBOX_ENV),
            "{case}: stderr missing `{TEST_SANDBOX_ENV}`:\n{stderr}"
        );
    }

    let ok_out = sb.ok(&["hook", "path"], &[(TEST_SANDBOX_ENV, Path::new("1"))]);
    assert_eq!(
        PathBuf::from(ok_out.trim()),
        sb.home.join(".npm-reflink/hook.cjs")
    );
}
