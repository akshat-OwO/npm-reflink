use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use npm_reflink_core::store::DEFAULT_STORE_DIR_NAME;

const LOADER_TEMPLATE: &str = include_str!("../hook/loader.cjs");
const MAIN_TEMPLATE: &str = include_str!("../hook/hook.cjs");
/// The version the hook files carry: this binary's.
pub const HOOK_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOOK_FILENAME: &str = "hook.cjs";
/// Prefix of the hook's main module file name, `hook-main-<digest>.cjs`, and of the code caches
/// `loader.cjs` keeps for it
/// (`hook-main-<digest>.cjs.<node version>-<platform>-<arch>-<V8 cached data tag>.v8cache`).
const MAIN_PREFIX: &str = "hook-main-";
/// Suffix of the code caches `loader.cjs` keeps for a main module.
const CACHE_SUFFIX: &str = ".v8cache";
/// Hex digits of the V8 cached data version tag in a code cache's name.
const CACHE_TAG_LEN: usize = 8;
/// Lock file that serializes the writers of the hook directory, so that one writer's cleanup never
/// removes a main module another writer has just published.
const LOCK_FILENAME: &str = "hook.lock";
/// Hex digits of the main module's BLAKE3 hash in its file name.
const MAIN_DIGEST_LEN: usize = 16;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The two files `npm-reflink hook path` writes: `hook.cjs`, the loader `NODE_OPTIONS` preloads,
/// and the main module it runs from a V8 code cache.
#[derive(Debug)]
pub struct RenderedHook {
    /// `hook.cjs`: the version header and the main module's file name.
    pub loader: String,
    /// The hook itself, with the current CLI version and recorded binary path.
    pub main: String,
    /// `hook-main-<digest>.cjs`, named after a digest of [`Self::main`] so that a code cache
    /// written for one main module is never read for another.
    pub main_file_name: String,
}

/// Renders the loader and the main module with the current CLI version and recorded binary path.
pub fn render_hook(recorded_bin: Option<&Path>) -> Result<RenderedHook, serde_json::Error> {
    let bin_str = recorded_bin.and_then(|p| p.to_str()).unwrap_or("");
    let version_json = serde_json::to_string(HOOK_VERSION)?;
    let bin_json = serde_json::to_string(bin_str)?;

    let main = MAIN_TEMPLATE
        .replace("__NPM_REFLINK_VERSION_COMMENT__", HOOK_VERSION)
        .replace("'__NPM_REFLINK_VERSION__'", &version_json)
        .replace("'__NPM_REFLINK_BIN__'", &bin_json);
    let digest = blake3::hash(main.as_bytes());
    let mut main_file_name = String::from(MAIN_PREFIX);
    for byte in digest.as_bytes().iter().take(MAIN_DIGEST_LEN / 2) {
        let _ = write!(main_file_name, "{byte:02x}");
    }
    main_file_name.push_str(".cjs");
    let loader = LOADER_TEMPLATE
        .replace("__NPM_REFLINK_VERSION_COMMENT__", HOOK_VERSION)
        .replace(
            "'__NPM_REFLINK_MAIN__'",
            &serde_json::to_string(&main_file_name)?,
        );
    Ok(RenderedHook {
        loader,
        main,
        main_file_name,
    })
}

/// Returns where [`ensure_hook_file`] writes the hook: `<home>/.npm-reflink/hook.cjs`.
pub fn hook_file_path(home: &Path) -> PathBuf {
    home.join(DEFAULT_STORE_DIR_NAME).join(HOOK_FILENAME)
}

/// Rewrites `<home>/.npm-reflink/hook.cjs` when it is the hook `NODE_OPTIONS` in `env` loads and
/// this binary would write another one. Upgrading the binary leaves the hook the old binary
/// wrote, which then runs the old hook code (and prints its version) until `npm-reflink enable`
/// runs again; the next install runs this binary's. The loader names its main module after a
/// digest of it, so the comparison also catches two source builds that share a version. Under
/// `NPM_REFLINK_BIN`, the hook runs a binary it wasn't written for, so it is left alone. Returns
/// the version of the hook it replaced, if it rewrote the hook. Costs rendering the hook and one
/// read of the small loader when the hook is current.
pub fn refresh_stale_hook(
    env: &std::collections::BTreeMap<String, String>,
    home: &Path,
    recorded_bin: Option<&Path>,
) -> io::Result<Option<String>> {
    if env.contains_key("NPM_REFLINK_BIN") {
        return Ok(None);
    }
    let hook_path = hook_file_path(home);
    let loaded = env
        .get("NODE_OPTIONS")
        .is_some_and(|value| crate::admin::node_options::requires(value, &hook_path));
    if !loaded {
        return Ok(None);
    }
    let rendered = render_hook(recorded_bin)
        .map_err(|err| io::Error::other(format!("failed to render hook.cjs: {err}")))?;
    let Ok(loader) = fs::read(&hook_path) else {
        return Ok(None);
    };
    if loader == rendered.loader.as_bytes() {
        return Ok(None);
    }
    let version = crate::admin::node_options::hook_version(&String::from_utf8_lossy(&loader))
        .unwrap_or("unknown")
        .to_owned();
    ensure_hook_file(home, recorded_bin)?;
    Ok(Some(version))
}

/// Ensures `<home>/.npm-reflink/hook.cjs` and the main module it loads exist and match the current
/// version and binary path, writing each atomically via a sibling temp file + rename only when
/// missing or different: the main module first, so the loader never names a file that isn't
/// there. After a write, removes the main modules and code caches of other versions.
///
/// Writers hold an exclusive lock on `hook.lock` from the first write through the cleanup, so a
/// concurrent writer can't publish a loader whose main module this one then removes. Where the
/// filesystem has no advisory locks, the files are still written but nothing is removed.
pub fn ensure_hook_file(home: &Path, recorded_bin: Option<&Path>) -> io::Result<PathBuf> {
    let hook_path = hook_file_path(home);
    let dir = home.join(DEFAULT_STORE_DIR_NAME);

    let rendered = render_hook(recorded_bin)
        .map_err(|err| io::Error::other(format!("failed to render hook.cjs: {err}")))?;
    let main_path = dir.join(&rendered.main_file_name);
    let is_current =
        |path: &Path, text: &str| fs::read(path).is_ok_and(|bytes| bytes == text.as_bytes());
    if is_current(&main_path, &rendered.main) && is_current(&hook_path, &rendered.loader) {
        return Ok(hook_path);
    }

    fs::create_dir_all(&dir)?;
    let lock = lock_hook_dir(&dir);
    // Checked again under the lock: another writer may have published these files meanwhile.
    if !is_current(&main_path, &rendered.main) {
        atomic_write_file(&main_path, rendered.main.as_bytes())?;
    }
    if !is_current(&hook_path, &rendered.loader) {
        atomic_write_file(&hook_path, rendered.loader.as_bytes())?;
    }
    if lock.is_some() {
        remove_stale_main_modules(&dir, &rendered.main_file_name);
    }
    drop(lock);
    Ok(hook_path)
}

/// Takes the exclusive lock on `<dir>/hook.lock`, waiting for another writer to release it, or
/// returns `None` when the lock file can't be opened or the filesystem has no advisory locks. The
/// OS releases the lock when the returned file is dropped or the process exits.
fn lock_hook_dir(dir: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILENAME))
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

/// Removes every main module in `dir` other than `current`, and every code cache other than the
/// ones `loader.cjs` reads for `current`, such as caches written under an older name format. A
/// file that can't be removed stays: it is never read again.
fn remove_stale_main_modules(dir: &Path, current: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(MAIN_PREFIX) && name != current && !is_code_cache_of(name, current) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `name` is a code cache `loader.cjs` reads for the main module `current`:
/// `<current>.v<node version>-<platform>-<arch>-<8 lowercase hex digits>.v8cache`.
fn is_code_cache_of(name: &str, current: &str) -> bool {
    let Some(key) = name
        .strip_prefix(current)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(CACHE_SUFFIX))
    else {
        return false;
    };
    let mut parts = key.rsplitn(4, '-');
    let (Some(tag), Some(arch), Some(platform), Some(version)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    tag.len() == CACHE_TAG_LEN
        && tag
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !arch.is_empty()
        && !platform.is_empty()
        && version.len() > 1
        && version.starts_with('v')
}

fn atomic_write_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("hook path has no parent directory: {}", target.display()),
        )
    })?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(HOOK_FILENAME);
    let pid = std::process::id();

    let mut attempts = 0u32;
    let (tmp_path, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp-{pid}-{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempts < 64 => {
                attempts += 1;
            }
            Err(err) => return Err(err),
        }
    };

    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        process::Command,
        sync::{Arc, Barrier, mpsc},
        thread,
        time::Duration,
    };

    use tempfile::TempDir;

    use super::{
        HOOK_VERSION, LOADER_TEMPLATE, LOCK_FILENAME, ensure_hook_file, is_code_cache_of,
        refresh_stale_hook, render_hook,
    };

    /// The version in the first line of the loader at `path`.
    fn read_hook_version(path: &Path) -> Option<String> {
        crate::admin::node_options::hook_version(&fs::read_to_string(path).ok()?).map(str::to_owned)
    }

    /// `ensure_hook_file`'s hook with its version header set to `version`, as an older release
    /// would have left it.
    fn write_hook_of_version(home: &Path, version: &str) -> PathBuf {
        let hook = ensure_hook_file(home, None).unwrap();
        let text = fs::read_to_string(&hook).unwrap();
        let rest = text.split_once('\n').unwrap().1;
        fs::write(
            &hook,
            format!("// npm-reflink-hook-version: {version}\n{rest}"),
        )
        .unwrap();
        hook
    }

    #[test]
    fn a_hook_of_another_release_is_rewritten_when_it_is_loaded() {
        let home = TempDir::new().unwrap();
        let hook = write_hook_of_version(home.path(), "0.3.0");
        let mut env = std::collections::BTreeMap::new();

        // Not loaded: left alone.
        assert_eq!(refresh_stale_hook(&env, home.path(), None).unwrap(), None);
        assert_eq!(read_hook_version(&hook).as_deref(), Some("0.3.0"));

        // Loaded, but the hook runs another binary: left alone.
        env.insert(
            "NODE_OPTIONS".to_owned(),
            format!("--require {}", hook.display()),
        );
        env.insert("NPM_REFLINK_BIN".to_owned(), "/elsewhere".to_owned());
        assert_eq!(refresh_stale_hook(&env, home.path(), None).unwrap(), None);
        assert_eq!(read_hook_version(&hook).as_deref(), Some("0.3.0"));

        env.remove("NPM_REFLINK_BIN");
        assert_eq!(
            refresh_stale_hook(&env, home.path(), None)
                .unwrap()
                .as_deref(),
            Some("0.3.0")
        );
        assert_eq!(read_hook_version(&hook).as_deref(), Some(HOOK_VERSION));
        // Current now: nothing to do.
        assert_eq!(refresh_stale_hook(&env, home.path(), None).unwrap(), None);
    }

    #[test]
    fn a_hook_of_another_build_with_the_same_version_is_rewritten() {
        // Two source builds both carry version 0.0.0; their main modules differ.
        let home = TempDir::new().unwrap();
        let hook = ensure_hook_file(home.path(), Some(Path::new("/old/npm-reflink"))).unwrap();
        let old_loader = fs::read_to_string(&hook).unwrap();
        let env = std::collections::BTreeMap::from([(
            "NODE_OPTIONS".to_owned(),
            format!("--require {}", hook.display()),
        )]);
        let new_bin = Path::new("/new/npm-reflink");
        assert_eq!(
            refresh_stale_hook(&env, home.path(), Some(new_bin))
                .unwrap()
                .as_deref(),
            Some(HOOK_VERSION)
        );
        let new_loader = fs::read_to_string(&hook).unwrap();
        assert_ne!(new_loader, old_loader);
        assert_eq!(new_loader, render_hook(Some(new_bin)).unwrap().loader);
        assert_eq!(
            refresh_stale_hook(&env, home.path(), Some(new_bin)).unwrap(),
            None
        );
    }

    #[test]
    fn a_hook_loaded_from_elsewhere_is_left_alone() {
        let home = TempDir::new().unwrap();
        let hook = write_hook_of_version(home.path(), "0.3.0");
        let env = std::collections::BTreeMap::from([(
            "NODE_OPTIONS".to_owned(),
            "--require /some/checkout/hook/hook.cjs".to_owned(),
        )]);
        assert_eq!(refresh_stale_hook(&env, home.path(), None).unwrap(), None);
        assert_eq!(read_hook_version(&hook).as_deref(), Some("0.3.0"));
    }

    /// The main module a loader names (`const MAIN_MODULE = "<name>";`).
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
    fn render_hook_embeds_version_and_recorded_binary_path() {
        let rendered = render_hook(Some(Path::new("/opt/bin/npm-reflink"))).unwrap();
        let main = &rendered.main;
        assert!(main.contains(&format!("// npm-reflink-hook-version: {HOOK_VERSION}")));
        assert!(main.contains(&format!("const HOOK_VERSION = \"{HOOK_VERSION}\";")));
        assert!(main.contains("const RECORDED_BIN = \"/opt/bin/npm-reflink\";"));
        assert!(!main.contains("__NPM_REFLINK_VERSION"));
        assert!(!main.contains("__NPM_REFLINK_BIN"));

        let loader = &rendered.loader;
        assert!(loader.starts_with(&format!("// npm-reflink-hook-version: {HOOK_VERSION}\n")));
        assert!(loader.contains(&format!(
            "const MAIN_MODULE = \"{}\";",
            rendered.main_file_name
        )));
        assert!(!loader.contains("__NPM_REFLINK_"));
    }

    #[test]
    fn render_hook_names_the_main_module_after_its_contents() {
        let a = render_hook(Some(Path::new("/opt/a/npm-reflink"))).unwrap();
        let a2 = render_hook(Some(Path::new("/opt/a/npm-reflink"))).unwrap();
        let b = render_hook(Some(Path::new("/opt/b/npm-reflink"))).unwrap();
        assert_eq!(a.main_file_name, a2.main_file_name);
        assert_ne!(a.main_file_name, b.main_file_name);
        let digest = a
            .main_file_name
            .strip_prefix("hook-main-")
            .and_then(|rest| rest.strip_suffix(".cjs"))
            .unwrap();
        assert_eq!(digest.len(), 16);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn render_hook_escapes_backslashes_and_quotes() {
        let rendered =
            render_hook(Some(Path::new(r#"C:\Program Files\npm's\npm-reflink.exe"#))).unwrap();
        assert!(
            rendered
                .main
                .contains(r#"const RECORDED_BIN = "C:\\Program Files\\npm's\\npm-reflink.exe";"#)
        );
    }

    #[test]
    fn ensure_hook_file_writes_atomically_skips_unchanged_and_rewrites_on_version_mismatch() {
        let home = TempDir::new().unwrap();
        let bin = Path::new("/tmp/bin/npm-reflink");
        let dir = home.path().join(".npm-reflink");
        let rendered = render_hook(Some(bin)).unwrap();
        let main_path = dir.join(&rendered.main_file_name);

        let path = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path, dir.join("hook.cjs"));
        let content1 = fs::read_to_string(&path).unwrap();
        assert_eq!(content1, rendered.loader);
        assert_eq!(fs::read_to_string(&main_path).unwrap(), rendered.main);

        // Set a distinct mtime to verify a second identical call does not rewrite either file.
        let past = std::time::SystemTime::now() - Duration::from_secs(120);
        for file in [&path, &main_path] {
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(past)
                .unwrap();
        }
        let path2 = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path2, path);
        for file in [&path, &main_path] {
            assert_eq!(
                fs::metadata(file).unwrap().modified().unwrap(),
                past,
                "unchanged {} should not be rewritten",
                file.display()
            );
        }

        // Corrupt / other version triggers atomic rewrite. The header names a version no build
        // carries, since `main` itself builds as `0.0.0`.
        fs::write(&path, "// npm-reflink-hook-version: 0.0.0-stale\n").unwrap();
        fs::write(&main_path, "corrupt").unwrap();
        let path3 = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path3, path);
        assert_eq!(fs::read_to_string(&path).unwrap(), content1);
        assert_eq!(fs::read_to_string(&main_path).unwrap(), rendered.main);

        // No leftover sibling temp files in `~/.npm-reflink`.
        assert_eq!(
            dir_names(&dir),
            vec![
                OsString::from(&rendered.main_file_name),
                OsString::from("hook.cjs"),
                OsString::from(LOCK_FILENAME),
            ]
        );
    }

    #[test]
    fn ensure_hook_file_removes_other_main_modules_and_their_code_caches() {
        let home = TempDir::new().unwrap();
        let dir = home.path().join(".npm-reflink");
        let cache = |main: &str, key: &str| format!("{main}.{key}.v8cache");
        let old = render_hook(Some(Path::new("/old/npm-reflink"))).unwrap();
        ensure_hook_file(home.path(), Some(Path::new("/old/npm-reflink"))).unwrap();
        let old_cache = cache(&old.main_file_name, "v24.0.0-darwin-arm64-0123abcd");
        fs::write(dir.join(&old_cache), b"cache").unwrap();
        // Store data and unrelated files share the directory and stay.
        fs::create_dir_all(dir.join("v2")).unwrap();

        let new = render_hook(Some(Path::new("/new/npm-reflink"))).unwrap();
        ensure_hook_file(home.path(), Some(Path::new("/new/npm-reflink"))).unwrap();
        // The caches of the current main module for two V8 configurations (`--jitless` and not).
        let new_caches = [
            cache(&new.main_file_name, "v24.22.1-darwin-arm64-310b0f63"),
            cache(&new.main_file_name, "v24.22.1-darwin-arm64-6bad8c3f"),
        ];
        for name in &new_caches {
            fs::write(dir.join(name), b"cache").unwrap();
        }
        // Unchanged: nothing is removed, the current code caches included.
        ensure_hook_file(home.path(), Some(Path::new("/new/npm-reflink"))).unwrap();

        let mut expected = vec![
            OsString::from(&new.main_file_name),
            OsString::from("hook.cjs"),
            OsString::from(LOCK_FILENAME),
            OsString::from("v2"),
        ];
        expected.extend(new_caches.iter().map(OsString::from));
        expected.sort();
        assert_eq!(dir_names(&dir), expected);

        // A new loader for the same main module sweeps the current main module's caches in an
        // older name format, and code cache temp files a crashed npm left, but keeps its caches.
        let stale = [
            cache(&new.main_file_name, "v24.22.1-arm64"),
            format!("{}.tmp-123-abc", new_caches[0]),
        ];
        for name in &stale {
            fs::write(dir.join(name), b"cache").unwrap();
        }
        fs::write(dir.join("hook.cjs"), "// an older loader\n").unwrap();
        ensure_hook_file(home.path(), Some(Path::new("/new/npm-reflink"))).unwrap();
        assert_eq!(dir_names(&dir), expected);
    }

    #[test]
    fn code_cache_names_carry_node_version_platform_arch_and_v8_tag() {
        let main = "hook-main-0123456789abcdef.cjs";
        for key in [
            "v24.22.1-darwin-arm64-310b0f63",
            "v24.22.1-linux-x64-00000000",
            "v25.0.0-rc.1-win32-x64-ffffffff",
        ] {
            assert!(
                is_code_cache_of(&format!("{main}.{key}.v8cache"), main),
                "{key}"
            );
        }
        for name in [
            // The format before the V8 tag.
            format!("{main}.v24.22.1-arm64.v8cache"),
            format!("{main}.v25.0.0-rc.1-arm64.v8cache"),
            // A tag that isn't 8 lowercase hex digits.
            format!("{main}.v24.22.1-darwin-arm64-310B0F63.v8cache"),
            format!("{main}.v24.22.1-darwin-arm64-310b0f6.v8cache"),
            format!("{main}.v24.22.1-darwin-arm64-.v8cache"),
            // Missing parts.
            format!("{main}.darwin-arm64-310b0f63.v8cache"),
            format!("{main}.-darwin-arm64-310b0f63.v8cache"),
            format!("{main}.v24.22.1--arm64-310b0f63.v8cache"),
            // Another main module's cache, a temp file, the main module itself.
            "hook-main-fedcba9876543210.cjs.v24.22.1-darwin-arm64-310b0f63.v8cache".to_owned(),
            format!("{main}.v24.22.1-darwin-arm64-310b0f63.v8cache.tmp-1-a"),
            main.to_owned(),
        ] {
            assert!(!is_code_cache_of(&name, main), "{name}");
        }
    }

    /// A writer waits for the lock another writer holds before it writes anything.
    #[test]
    fn ensure_hook_file_waits_for_the_hook_lock() {
        let home = TempDir::new().unwrap();
        let dir = home.path().join(".npm-reflink");
        fs::create_dir_all(&dir).unwrap();
        let held = fs::File::create(dir.join(LOCK_FILENAME)).unwrap();
        held.lock().unwrap();

        let (done_tx, done_rx) = mpsc::channel();
        let home_path = home.path().to_owned();
        let writer = thread::spawn(move || {
            let result = ensure_hook_file(&home_path, Some(Path::new("/opt/npm-reflink")));
            let _ = done_tx.send(());
            result
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the writer finished while another writer held the lock"
        );
        assert!(!dir.join("hook.cjs").exists());

        drop(held);
        let path = writer.join().unwrap().unwrap();
        let main = hook_main_module(&fs::read_to_string(&path).unwrap())
            .unwrap()
            .to_owned();
        assert!(dir.join(main).is_file());
    }

    /// Concurrent writers of different hooks always leave a loader whose main module exists, and
    /// no other main module.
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
                &format!("{root}/hook.cjs"),
            ],
            &[],
        );
        assert!(
            result.is_some() || std::env::var_os("CI").is_none(),
            "Node is required in CI"
        );
    }

    /// Runs `node` with `args` and `env`, and returns its stdout, or `None` when `node` is not
    /// installed.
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

    /// The loader runs the main module only for the processes the main module itself would look
    /// at, and keeps one code cache per V8 configuration, named as `npm-reflink hook path` keeps
    /// it.
    #[test]
    fn loader_skips_non_npm_processes_and_keys_code_caches_by_v8_configuration() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let hook_dir = root.join("hook");
        fs::create_dir_all(&hook_dir).unwrap();
        let main = "hook-main-0123456789abcdef.cjs";
        fs::write(
            hook_dir.join(main),
            "module.npmReflinkServed = true;\nprocess.stdout.write('main ran\\n');\n",
        )
        .unwrap();
        let loader = hook_dir.join("hook.cjs");
        fs::write(
            &loader,
            LOADER_TEMPLATE.replace("'__NPM_REFLINK_MAIN__'", &format!("\"{main}\"")),
        )
        .unwrap();
        let npm_cli = root.join("lib/node_modules/npm/bin/npm-cli.js");
        let npm_lib_cli = root.join("lib/node_modules/npm/lib/cli.js");
        let other = root.join("other.js");
        for script in [&npm_cli, &npm_lib_cli, &other] {
            fs::create_dir_all(script.parent().unwrap()).unwrap();
            fs::write(script, "").unwrap();
        }
        let launcher = root.join("bin/npm");
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&npm_cli, &launcher).unwrap();
        #[cfg(not(unix))]
        fs::copy(&npm_cli, &launcher).unwrap();

        let loader = loader.to_str().unwrap();
        let npm_cli = npm_cli.to_str().unwrap();
        let caches = || -> Vec<String> {
            dir_names(&hook_dir)
                .into_iter()
                .map(|name| name.into_string().unwrap())
                .filter(|name| name.ends_with(".v8cache"))
                .collect()
        };

        // Opted out, no script, or a script that isn't npm: the main module doesn't run.
        let Some(out) = run_node(&["-r", loader, npm_cli], &[("NPM_REFLINK", "0")]) else {
            return;
        };
        assert_eq!(out, "");
        assert_eq!(run_node(&["-r", loader, "-e", ""], &[]).unwrap(), "");
        assert_eq!(
            run_node(&["-r", loader, other.to_str().unwrap()], &[]).unwrap(),
            ""
        );
        assert!(caches().is_empty());

        // npm's entry points, directly or through a symlinked launcher, run it.
        for entry in [npm_lib_cli.to_str().unwrap(), launcher.to_str().unwrap()] {
            assert_eq!(
                run_node(&["-r", loader, entry], &[]).unwrap(),
                "main ran\n",
                "{entry}"
            );
        }
        let default_caches = caches();
        assert_eq!(default_caches.len(), 1, "{default_caches:?}");
        let default_cache = hook_dir.join(&default_caches[0]);
        let default_bytes = fs::read(&default_cache).unwrap();

        // `--jitless` rejects a default-mode cache: it writes its own, and leaves the other alone.
        assert_eq!(
            run_node(&["--jitless", "-r", loader, npm_cli], &[]).unwrap(),
            "main ran\n"
        );
        let all = caches();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(fs::read(&default_cache).unwrap(), default_bytes);
        for name in &all {
            assert!(is_code_cache_of(name, main), "{name}");
        }
        assert_eq!(
            run_node(&["-r", loader, npm_cli], &[]).unwrap(),
            "main ran\n"
        );
        assert_eq!(caches(), all);
        assert_eq!(fs::read(&default_cache).unwrap(), default_bytes);
    }
}
