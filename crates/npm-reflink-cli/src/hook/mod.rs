use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use npm_reflink_core::{
    npm_support::{MINIMUM_NPM_VERSION, SUPPORTED_NPM_MAJORS},
    store::{DEFAULT_STORE_DIR_NAME, ensure_sandbox_home_io, ensure_sandbox_store_io},
};

const LOADER_TEMPLATE: &str = include_str!("../../hook/loader.cjs");
const MAIN_TEMPLATE: &str = include_str!(concat!(env!("OUT_DIR"), "/hook.bundle.cjs"));
pub const HOOK_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAIN_TEMPLATE_DIGEST: &str = env!("HOOK_BUNDLE_DIGEST");
const HOOK_FILENAME: &str = "hook.cjs";
const MAIN_PREFIX: &str = "hook-main-";
const CACHE_SUFFIX: &str = ".v8cache";
const CACHE_PREFIXES: [&str; 3] = ["later-used-", "later-", "partial-"];
const CACHE_TAG_LEN: usize = 8;
const LOCK_FILENAME: &str = "hook.lock";
const MAIN_DIGEST_LEN: usize = 16;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct Hook {
    placeholders: [(&'static str, String); 6],
    main_file_name: String,
    loader: String,
}

impl Hook {
    fn new(recorded_bin: Option<&Path>) -> io::Result<Self> {
        let bin = recorded_bin.and_then(|p| p.to_str()).unwrap_or("");
        let bin_size = recorded_bin
            .and_then(|bin| fs::metadata(bin).ok())
            .map_or(0, |bin| bin.len());
        let placeholders = [
            ("__NPM_REFLINK_VERSION_COMMENT__", HOOK_VERSION.to_owned()),
            (
                "'__NPM_REFLINK_VERSION__'",
                serde_json::to_string(HOOK_VERSION)?,
            ),
            ("'__NPM_REFLINK_BIN__'", serde_json::to_string(bin)?),
            ("'__NPM_REFLINK_BIN_SIZE__'", bin_size.to_string()),
            (
                "'__NPM_REFLINK_SUPPORTED_NPM_MAJORS__'",
                serde_json::to_string(&SUPPORTED_NPM_MAJORS)?,
            ),
            (
                "'__NPM_REFLINK_MINIMUM_NPM_VERSION__'",
                serde_json::to_string(&MINIMUM_NPM_VERSION)?,
            ),
        ];
        let mut hasher = blake3::Hasher::new();
        hasher.update(MAIN_TEMPLATE_DIGEST.as_bytes());
        for (_, value) in &placeholders {
            hasher.update(b"\n").update(value.as_bytes());
        }
        let mut main_file_name = String::from(MAIN_PREFIX);
        for byte in hasher
            .finalize()
            .as_bytes()
            .iter()
            .take(MAIN_DIGEST_LEN / 2)
        {
            let _ = write!(main_file_name, "{byte:02x}");
        }
        main_file_name.push_str(".cjs");
        let loader = LOADER_TEMPLATE
            .replace("__NPM_REFLINK_VERSION_COMMENT__", HOOK_VERSION)
            .replace(
                "'__NPM_REFLINK_MAIN__'",
                &serde_json::to_string(&main_file_name)?,
            );
        Ok(Self {
            placeholders,
            main_file_name,
            loader,
        })
    }

    fn main(&self) -> String {
        self.placeholders
            .iter()
            .fold(MAIN_TEMPLATE.to_owned(), |main, (placeholder, value)| {
                main.replace(placeholder, value)
            })
    }
}

pub fn hook_file_path(home: &Path) -> PathBuf {
    home.join(DEFAULT_STORE_DIR_NAME).join(HOOK_FILENAME)
}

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
    let current = Hook::new(recorded_bin)?;
    let Ok(loader) = fs::read(&hook_path) else {
        return Ok(None);
    };
    if loader == current.loader.as_bytes() {
        return Ok(None);
    }
    let version = crate::admin::node_options::hook_version(&String::from_utf8_lossy(&loader))
        .unwrap_or("unknown")
        .to_owned();
    ensure_hook_file(home, recorded_bin)?;
    Ok(Some(version))
}

pub fn ensure_hook_file(home: &Path, recorded_bin: Option<&Path>) -> io::Result<PathBuf> {
    let hook_path = hook_file_path(home);
    let dir = home.join(DEFAULT_STORE_DIR_NAME);
    ensure_sandbox_home_io(home)?;
    ensure_sandbox_store_io(&dir)?;

    let hook = Hook::new(recorded_bin)?;
    let main = hook.main();
    let main_path = dir.join(&hook.main_file_name);
    let is_current =
        |path: &Path, text: &str| fs::read(path).is_ok_and(|bytes| bytes == text.as_bytes());
    if is_current(&main_path, &main) && is_current(&hook_path, &hook.loader) {
        return Ok(hook_path);
    }

    fs::create_dir_all(&dir)?;
    let lock = lock_hook_dir(&dir);
    if !is_current(&main_path, &main) {
        atomic_write_file(&main_path, main.as_bytes())?;
    }
    if !is_current(&hook_path, &hook.loader) {
        atomic_write_file(&hook_path, hook.loader.as_bytes())?;
    }
    if lock.is_some() {
        remove_stale_main_modules(&dir, &hook.main_file_name);
    }
    drop(lock);
    Ok(hook_path)
}

struct HookDirLock(File);

impl Drop for HookDirLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock_hook_dir(dir: &Path) -> Option<HookDirLock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILENAME))
        .ok()?;
    file.lock().ok()?;
    Some(HookDirLock(file))
}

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

fn is_code_cache_of(name: &str, current: &str) -> bool {
    let Some(key) = name
        .strip_prefix(current)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(CACHE_SUFFIX))
    else {
        return false;
    };
    let key = CACHE_PREFIXES
        .iter()
        .find_map(|prefix| key.strip_prefix(prefix))
        .unwrap_or(key);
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
mod tests;
