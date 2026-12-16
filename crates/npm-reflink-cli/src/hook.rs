use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use npm_reflink_core::store::DEFAULT_STORE_DIR_NAME;

const LOADER_TEMPLATE: &str = include_str!("../hook/loader.cjs");
const MAIN_TEMPLATE: &str = include_str!(concat!(env!("OUT_DIR"), "/hook.bundle.cjs"));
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
        sync::{Arc, Barrier},
        thread,
    };

    use tempfile::TempDir;

    use super::ensure_hook_file;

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
                concat!(env!("OUT_DIR"), "/hook.bundle.cjs"),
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
}
