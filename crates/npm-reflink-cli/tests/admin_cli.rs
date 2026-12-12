//! End-to-end tests of `enable`, `disable`, `status`, `gc`, and `doctor` against a temporary
//! `HOME`. The child environment is cleared so the real profiles and store are never touched.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, SystemTime},
};

use tempfile::TempDir;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_npm-reflink"))
}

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

    /// Runs the binary in a sandbox with explicit settings and optional LLVM profiling.
    fn run(&self, args: &[&str], vars: &[(&str, &Path)]) -> Output {
        let mut cmd = Command::new(bin_path());
        cmd.args(args)
            .current_dir(&self.home)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh");
        // Without LLVM's output path the instrumented CLI writes default.profraw
        // into the sandbox, and the coverage report misses the child process.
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
    for public in ["enable", "disable", "status", "gc", "doctor", "hook"] {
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
    // No trailing newline, an existing NODE_OPTIONS export, and private permissions.
    let zshrc = b"export NODE_OPTIONS=\"--max-old-space-size=4096\"\nalias ll='ls -l'".to_vec();
    fs::write(zdot.join(".zshrc"), &zshrc).unwrap();
    fs::set_permissions(zdot.join(".zshrc"), fs::Permissions::from_mode(0o600)).unwrap();
    // `.bashrc` lives in a dotfiles repo behind a symlink.
    let dotfiles = home.join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let bashrc = b"# bash\nexport NODE_OPTIONS=--trace-warnings\n".to_vec();
    fs::write(dotfiles.join("bashrc"), &bashrc).unwrap();
    std::os::unix::fs::symlink("dotfiles/bashrc", home.join(".bashrc")).unwrap();
    fs::create_dir_all(home.join(".config/fish")).unwrap();
    // A home `.zshrc` that ZDOTDIR shadows must not be edited by `enable`.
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
    // `disable` leaves the hook itself in place and never leaves temp files behind.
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

#[test]
fn enabled_profile_exports_node_options_once_when_sourced_twice() {
    let sb = Sandbox::new();
    fs::write(
        sb.home.join(".zshrc"),
        "export NODE_OPTIONS=--max-old-space-size=4096\n",
    )
    .unwrap();
    sb.ok(&["enable", "--shell", "zsh"], &[]);
    let Ok(out) = Command::new("zsh")
        .arg("-fc")
        .arg(r#". "$HOME/.zshrc"; . "$HOME/.zshrc"; printf '%s' "$NODE_OPTIONS""#)
        .env_clear()
        .env("HOME", &sb.home)
        .output()
    else {
        return;
    };
    assert!(out.status.success());
    let hook = sb.home.join(".npm-reflink/hook.cjs");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("--max-old-space-size=4096 --require {}", hook.display())
    );

    // With that value in the environment, `status` and `doctor` see the hook as active.
    let node_options = format!("--max-old-space-size=4096 --require {}", hook.display());
    let status = sb.ok(&["status"], &[("NODE_OPTIONS", Path::new(&node_options))]);
    assert!(status.contains("Hook:     active"), "{status}");
}

#[test]
fn print_writes_nothing() {
    let sb = Sandbox::new();
    let out = sb.ok(&["enable", "--print", "--shell", "fish"], &[]);
    assert!(out.starts_with("# >>> npm-reflink >>>\n"), "{out}");
    assert!(out.contains("set -gx NODE_OPTIONS"), "{out}");
    assert_eq!(fs::read_dir(&sb.home).unwrap().count(), 0);
}

#[test]
fn enable_without_any_shell_explains_how_to_pick_one() {
    let sb = Sandbox::new();
    let out = sb.run(&["enable"], &[("SHELL", Path::new("/bin/tcsh"))]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no shell profile found to edit") && stderr.contains("--shell zsh"),
        "{stderr}"
    );
}

#[test]
fn unterminated_block_is_reported_and_left_alone() {
    let sb = Sandbox::new();
    let broken = "# >>> npm-reflink >>>\nexport X=1\n";
    fs::write(sb.home.join(".zshrc"), broken).unwrap();
    let out = sb.run(&["disable"], &[]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("without a matching `# <<< npm-reflink <<<`"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(sb.home.join(".zshrc")).unwrap(), broken);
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

    let status = sb.ok(&["status"], &vars);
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

/// Creates an entry under `<store>/v2/packages` last used 60 days ago.
#[cfg(test)]
fn old_entry(store: &Path, shard: &str) -> PathBuf {
    let entry = store.join("v2/packages").join(shard).join("c".repeat(126));
    fs::create_dir_all(&entry).unwrap();
    fs::File::open(&entry)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60 * 86_400))
        .unwrap();
    entry
}

#[cfg(unix)]
#[test]
fn gc_uses_a_non_utf8_npm_reflink_dir() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let sb = Sandbox::new();
    let custom = sb.home.join(OsStr::from_bytes(b"store-\xff"));
    if fs::create_dir(&custom).is_err() {
        // APFS and some other filesystems reject non-UTF-8 names.
        return;
    }
    let entry = old_entry(&custom, "ab");
    let default = old_entry(&sb.home.join(".npm-reflink"), "cd");

    let out = sb.ok(&["gc"], &[("NPM_REFLINK_DIR", custom.as_path())]);
    assert!(out.starts_with("Removed 1 entry"), "{out}");
    assert!(!entry.exists(), "{out}");
    assert!(default.is_dir(), "{out}");

    // A configured root that cannot be used fails before anything is deleted.
    let file = sb.home.join(OsStr::from_bytes(b"file-\xfe"));
    fs::write(&file, "").unwrap();
    let bad = sb.run(&["gc"], &[("NPM_REFLINK_DIR", file.as_path())]);
    assert!(!bad.status.success());
    assert!(default.is_dir());
}

#[test]
fn status_and_gc_resolve_a_relative_npm_reflink_dir_like_installs() {
    let sb = Sandbox::new();
    let entry = old_entry(&sb.home.join("local-store"), "ab");
    let vars = [("NPM_REFLINK_DIR", Path::new("local-store"))];
    let status = sb.ok(&["status"], &vars);
    assert!(
        status.starts_with("Store:    ~/local-store\nEntries:  1\n"),
        "{status}"
    );
    let doctor = sb.ok(&["doctor"], &vars);
    assert!(
        doctor.contains("ok    store         ~/local-store is writable"),
        "{doctor}"
    );
    let gone = sb.ok(&["gc"], &vars);
    assert!(gone.starts_with("Removed 1 entry"), "{gone}");
    assert!(!entry.exists());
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

#[cfg(unix)]
#[test]
fn gc_removes_expired_read_only_and_writable_entries() {
    use std::os::unix::fs::PermissionsExt as _;

    use npm_reflink_core::store::{Integrity, PlainCopier, Store, TreeCopier};

    struct WritableCopier;
    impl TreeCopier for WritableCopier {
        fn copy_tree(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
            PlainCopier.copy_tree(src, dst)
        }
        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    let sb = Sandbox::new();
    let store_dir = sb.home.join("mixed-store");
    let ro_store = Store::new(&store_dir);
    let rw_store = Store::with_copier(&store_dir, WritableCopier);
    let ingest = |store: &Store, seed: u8, name: &str| {
        let id = Integrity::from_sha512_bytes([seed; 64]);
        store
            .ingest_with(&id, |dst| {
                fs::create_dir(dst)?;
                fs::write(
                    dst.join("package.json"),
                    format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
                )?;
                fs::write(dst.join("index.js"), "module.exports = 1;\n")
            })
            .unwrap()
    };

    let ro_old = ingest(&ro_store, 0x11, "ro-old");
    let ro_fresh = ingest(&ro_store, 0x12, "ro-fresh");
    let rw_old = ingest(&rw_store, 0x13, "rw-old");
    let rw_fresh = ingest(&rw_store, 0x14, "rw-fresh");
    let sixty_days_ago = SystemTime::now() - Duration::from_secs(60 * 86_400);
    for entry in [&ro_old, &rw_old] {
        fs::File::open(entry.path())
            .unwrap()
            .set_modified(sixty_days_ago)
            .unwrap();
    }

    let vars = [("NPM_REFLINK_DIR", store_dir.as_path())];
    let out = sb.ok(&["gc", "--older-than", "30d"], &vars);
    assert!(out.starts_with("Removed 2 entries"), "{out}");
    assert!(!ro_old.path().exists());
    assert!(!rw_old.path().exists());
    assert!(ro_fresh.path().is_dir());
    assert!(rw_fresh.path().is_dir());
    assert_eq!(
        fs::symlink_metadata(ro_fresh.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o555
    );
    assert_eq!(
        fs::symlink_metadata(rw_fresh.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}
