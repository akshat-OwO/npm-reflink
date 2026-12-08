use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use npm_reflink_core::store::DEFAULT_STORE_DIR_NAME;

const LOADER_TEMPLATE: &str = include_str!("../hook/loader.cjs");
const MAIN_TEMPLATE: &str = include_str!("../hook/hook.cjs");
const HOOK_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOOK_FILENAME: &str = "hook.cjs";
/// Prefix of the hook's main module file name, `hook-main-<digest>.cjs`, and of the code caches
/// `loader.cjs` keeps for it (`hook-main-<digest>.cjs.<node version>-<arch>.v8cache`).
const MAIN_PREFIX: &str = "hook-main-";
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

/// Ensures `<home>/.npm-reflink/hook.cjs` and the main module it loads exist and match the current
/// version and binary path, writing each atomically via a sibling temp file + rename only when
/// missing or different: the main module first, so the loader never names a file that isn't
/// there. After a write, removes the main modules and code caches of other versions.
pub fn ensure_hook_file(home: &Path, recorded_bin: Option<&Path>) -> io::Result<PathBuf> {
    let hook_path = hook_file_path(home);
    let dir = home.join(DEFAULT_STORE_DIR_NAME);

    let rendered = render_hook(recorded_bin)
        .map_err(|err| io::Error::other(format!("failed to render hook.cjs: {err}")))?;
    let main_path = dir.join(&rendered.main_file_name);
    let is_current =
        |path: &Path, text: &str| fs::read(path).is_ok_and(|bytes| bytes == text.as_bytes());
    let main_current = is_current(&main_path, &rendered.main);
    let loader_current = is_current(&hook_path, &rendered.loader);
    if main_current && loader_current {
        return Ok(hook_path);
    }

    fs::create_dir_all(&dir)?;
    if !main_current {
        atomic_write_file(&main_path, rendered.main.as_bytes())?;
    }
    if !loader_current {
        atomic_write_file(&hook_path, rendered.loader.as_bytes())?;
    }
    remove_stale_main_modules(&dir, &rendered.main_file_name);
    Ok(hook_path)
}

/// Removes every main module in `dir` other than `current`, and the code caches written for them.
/// A file that can't be removed stays: it is never read again.
fn remove_stale_main_modules(dir: &Path, current: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let own_cache = format!("{current}.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(MAIN_PREFIX) && name != current && !name.starts_with(&own_cache) {
            let _ = fs::remove_file(entry.path());
        }
    }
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
    use std::{ffi::OsString, fs, path::Path, time::Duration};

    use tempfile::TempDir;

    use super::{HOOK_VERSION, ensure_hook_file, render_hook};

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
                OsString::from("hook.cjs")
            ]
        );
    }

    #[test]
    fn ensure_hook_file_removes_other_main_modules_and_their_code_caches() {
        let home = TempDir::new().unwrap();
        let dir = home.path().join(".npm-reflink");
        let old = render_hook(Some(Path::new("/old/npm-reflink"))).unwrap();
        ensure_hook_file(home.path(), Some(Path::new("/old/npm-reflink"))).unwrap();
        let old_cache = format!("{}.v24.0.0-arm64.v8cache", old.main_file_name);
        fs::write(dir.join(&old_cache), b"cache").unwrap();
        // Store data and unrelated files share the directory and stay.
        fs::create_dir_all(dir.join("v2")).unwrap();

        let new = render_hook(Some(Path::new("/new/npm-reflink"))).unwrap();
        ensure_hook_file(home.path(), Some(Path::new("/new/npm-reflink"))).unwrap();
        let new_cache = format!("{}.v24.0.0-arm64.v8cache", new.main_file_name);
        fs::write(dir.join(&new_cache), b"cache").unwrap();
        // Unchanged: nothing is removed, the current code cache included.
        ensure_hook_file(home.path(), Some(Path::new("/new/npm-reflink"))).unwrap();

        let mut expected = vec![
            OsString::from(&new.main_file_name),
            OsString::from(&new_cache),
            OsString::from("hook.cjs"),
            OsString::from("v2"),
        ];
        expected.sort();
        assert_eq!(dir_names(&dir), expected);
    }
}
