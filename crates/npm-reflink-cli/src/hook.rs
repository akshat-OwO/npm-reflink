use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use npm_reflink_core::store::DEFAULT_STORE_DIR_NAME;

const HOOK_TEMPLATE: &str = include_str!("../hook/hook.cjs");
const HOOK_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOOK_FILENAME: &str = "hook.cjs";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Renders `hook.cjs` with the current CLI version and recorded binary path.
pub fn render_hook(recorded_bin: Option<&Path>) -> Result<String, serde_json::Error> {
    let bin_str = recorded_bin.and_then(|p| p.to_str()).unwrap_or("");
    let version_json = serde_json::to_string(HOOK_VERSION)?;
    let bin_json = serde_json::to_string(bin_str)?;

    Ok(HOOK_TEMPLATE
        .replace("__NPM_REFLINK_VERSION_COMMENT__", HOOK_VERSION)
        .replace("'__NPM_REFLINK_VERSION__'", &version_json)
        .replace("'__NPM_REFLINK_BIN__'", &bin_json))
}

/// Returns where [`ensure_hook_file`] writes the hook: `<home>/.npm-reflink/hook.cjs`.
pub fn hook_file_path(home: &Path) -> PathBuf {
    home.join(DEFAULT_STORE_DIR_NAME).join(HOOK_FILENAME)
}

/// Ensures `<home>/.npm-reflink/hook.cjs` exists and matches the current version and binary path,
/// writing atomically via a sibling temp file + rename only when missing or different.
pub fn ensure_hook_file(home: &Path, recorded_bin: Option<&Path>) -> io::Result<PathBuf> {
    let hook_path = hook_file_path(home);
    let dir = home.join(DEFAULT_STORE_DIR_NAME);

    let rendered = render_hook(recorded_bin)
        .map_err(|err| io::Error::other(format!("failed to render hook.cjs: {err}")))?;

    if let Ok(existing) = fs::read_to_string(&hook_path)
        && existing == rendered
    {
        return Ok(hook_path);
    }

    fs::create_dir_all(&dir)?;
    atomic_write_file(&hook_path, rendered.as_bytes())?;
    Ok(hook_path)
}

fn atomic_write_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("hook path has no parent directory: {}", target.display()),
        )
    })?;
    let pid = std::process::id();

    let mut attempts = 0u32;
    let (tmp_path, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{HOOK_FILENAME}.tmp-{pid}-{seq}"));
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
    use std::{fs, path::Path, time::Duration};

    use tempfile::TempDir;

    use super::{HOOK_VERSION, ensure_hook_file, render_hook};

    #[test]
    fn render_hook_embeds_version_and_recorded_binary_path() {
        let rendered = render_hook(Some(Path::new("/opt/bin/npm-reflink"))).unwrap();
        assert!(rendered.contains(&format!("// npm-reflink-hook-version: {HOOK_VERSION}")));
        assert!(rendered.contains(&format!("const HOOK_VERSION = \"{HOOK_VERSION}\";")));
        assert!(rendered.contains("const RECORDED_BIN = \"/opt/bin/npm-reflink\";"));
        assert!(!rendered.contains("__NPM_REFLINK_VERSION"));
        assert!(!rendered.contains("__NPM_REFLINK_BIN"));
    }

    #[test]
    fn render_hook_escapes_backslashes_and_quotes() {
        let rendered =
            render_hook(Some(Path::new(r#"C:\Program Files\npm's\npm-reflink.exe"#))).unwrap();
        assert!(
            rendered
                .contains(r#"const RECORDED_BIN = "C:\\Program Files\\npm's\\npm-reflink.exe";"#)
        );
    }

    #[test]
    fn ensure_hook_file_writes_atomically_skips_unchanged_and_rewrites_on_version_mismatch() {
        let home = TempDir::new().unwrap();
        let bin = Path::new("/tmp/bin/npm-reflink");

        let path = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path, home.path().join(".npm-reflink/hook.cjs"));
        let content1 = fs::read_to_string(&path).unwrap();
        assert!(content1.starts_with(&format!("// npm-reflink-hook-version: {HOOK_VERSION}\n")));
        assert!(content1.contains("/tmp/bin/npm-reflink"));

        // Set a distinct mtime to verify a second identical call does not rewrite the file.
        let past = std::time::SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let mtime_before = fs::metadata(&path).unwrap().modified().unwrap();

        let path2 = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path2, path);
        let mtime_after = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "unchanged hook should not be rewritten"
        );

        // Corrupt / other version triggers atomic rewrite. The header names a version no build
        // carries, since `main` itself builds as `0.0.0`.
        fs::write(&path, "// npm-reflink-hook-version: 0.0.0-stale\n").unwrap();
        let path3 = ensure_hook_file(home.path(), Some(bin)).unwrap();
        assert_eq!(path3, path);
        assert_eq!(fs::read_to_string(&path).unwrap(), content1);

        // No leftover sibling temp files in `~/.npm-reflink`.
        let entries: Vec<_> = fs::read_dir(home.path().join(".npm-reflink"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("hook.cjs")]);
    }
}
