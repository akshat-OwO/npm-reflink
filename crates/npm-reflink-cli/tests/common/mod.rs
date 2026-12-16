#![allow(
    dead_code,
    reason = "shared integration test helpers used selectively across test binaries"
)]

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_core::{cacache::content_path, store::Integrity};
use sha2::{Digest as _, Sha512};
use tempfile::TempDir;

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

pub fn require_npm_parity() -> bool {
    std::env::var_os("NPM_REFLINK_REQUIRE_NPM_PATH_PARITY").is_some_and(|v| v == "1")
}

pub fn npm_version() -> Option<String> {
    // The workflow probes its pinned npm before nextest forks. Under cargo test, each
    // binary probes once. Overrides to PATH in these fixtures are child-local.
    static VERSION: OnceLock<Option<String>> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            if let Ok(version) = std::env::var("NPM_REFLINK_TEST_NPM_VERSION") {
                return Some(version);
            }
            let out = Command::new("npm").arg("--version").output().ok()?;
            if !out.status.success() {
                return None;
            }
            Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        })
        .clone()
}

/// Returns `false` (skip) when npm is not on `PATH`, unless parity is required.
pub fn assert_npm_available() -> bool {
    if npm_version().is_some() {
        return true;
    }
    assert!(
        !require_npm_parity(),
        "npm not found on PATH while NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
    );
    false
}

pub fn npm_major_version() -> Option<u32> {
    npm_version()?.split('.').next()?.parse().ok()
}

/// Resolves the active `node` executable and `npm` package directory (including when `npm` on
/// `PATH` is a shim manager like `vp`, `volta`, or `asdf`), mirroring what `hook.cjs` passes
/// to `npm-reflink fast-path --node ... --npm-dir ...`.
pub fn detect_active_npm_runtime() -> Option<(PathBuf, PathBuf)> {
    static RUNTIME: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
    RUNTIME.get_or_init(probe_npm_runtime).clone()
}

fn probe_npm_runtime() -> Option<(PathBuf, PathBuf)> {
    let node_out = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    if !node_out.status.success() {
        return None;
    }
    let node_exec = PathBuf::from(String::from_utf8_lossy(&node_out.stdout).trim());

    let is_npm_dir = |dir: &Path| {
        fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .is_some_and(|pkg| pkg["name"] == "npm")
    };

    // 1. Check `npm` on `PATH` (matches direct symlinks like `npm@10 --prefix <tmp>`).
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("npm");
            if let Ok(real) = fs::canonicalize(&candidate)
                && let Some(found) = real.ancestors().skip(1).find(|anc| is_npm_dir(anc))
            {
                return Some((node_exec, found.to_path_buf()));
            }
        }
    }

    // 2. Ask `npm root -g` (handles binary shims like `vp` / `volta`).
    if let Ok(out) = Command::new("npm").args(["root", "-g"]).output()
        && out.status.success()
    {
        let root_g = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let npm_pkg = root_g.join("npm");
        if is_npm_dir(&npm_pkg) {
            return Some((node_exec, npm_pkg));
        }
    }

    // 3. Standard Node prefix layout (`<prefix>/bin/node` -> `<prefix>/lib/node_modules/npm`).
    let bundled = node_exec.parent()?.parent()?.join("lib/node_modules/npm");
    if is_npm_dir(&bundled) {
        return Some((node_exec, bundled));
    }
    None
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ty.is_file() {
            fs::copy(entry.path(), target).unwrap();
        } else if ty.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path()).unwrap(), target).unwrap();
        }
    }
}

/// npm-internal modules `hook.cjs` loads to run root lifecycle scripts (mirrors
/// `NPM_LIFECYCLE_API_FILES`). npm 10.0.0, for example, ships `lib/utils/exit-handler.js` instead.
pub const NPM_LIFECYCLE_API_FILES: [&str; 4] = [
    "lib/cli/exit-handler.js",
    "lib/npm.js",
    "lib/utils/error-message.js",
    "lib/utils/output-error.js",
];

/// Whether the active npm exposes the private lifecycle API `hook.cjs` needs to take over
/// installs that run root lifecycle scripts.
pub fn active_npm_has_lifecycle_api() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        NPM_LIFECYCLE_API_FILES
            .iter()
            .all(|rel| npm_dir.join(rel).is_file())
    })
}

/// Whether the active npm has the Script Policy (`allowScripts`, `--strict-allow-scripts` and the
/// unreviewed-scripts report), which npm 11.16.0 introduced. npm 10 and npm 11.0 to 11.15 run
/// every dependency's install scripts and ignore the Script Policy keys.
pub fn active_npm_has_script_policy() -> bool {
    detect_active_npm_runtime()
        .is_some_and(|(_, npm_dir)| npm_dir.join("lib/utils/check-allow-scripts.js").is_file())
}

/// Whether the active npm defines the `allow-remote` setting, which npm 11.1 and earlier lack.
/// Older npm ignores `--allow-remote=none` and fetches remote tarballs.
pub fn active_npm_defines_allow_remote() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(
            npm_dir.join("node_modules/@npmcli/config/lib/definitions/definitions.js"),
        )
        .is_ok_and(|source| source.contains("'allow-remote'"))
    })
}

/// Whether the active npm marks the optional packages it can't install on this platform `inert`
/// while it builds the ideal tree, as npm 11.6.2 and later do, and never extracts them. npm 10 and
/// earlier npm 11 releases extract each one and then trash it with its optional set, which leaves
/// an empty `@scope` directory behind in `node_modules` (`reify.js` `_handleOptionalFailure`). The
/// Fast-Path never creates those directories.
pub fn active_npm_marks_inert_optionals() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(
            npm_dir.join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js"),
        )
        .is_ok_and(|source| source.contains("node.inert = true"))
    })
}

/// Whether plain npm can leave empty `@scope` directories that the Fast-Path doesn't create (see
/// [`active_npm_marks_inert_optionals`]), for [`assert_trees_match_npm`].
pub fn npm_leaves_empty_scope_dirs() -> bool {
    !active_npm_marks_inert_optionals()
}

/// The `npm error` lines of a run that npm 11.1 or earlier's `linked` reifier failed by running a
/// store package's install script a second time in its store folder, where the fixture's
/// `mkdir('out')` then fails with `EEXIST`. Panics unless that is the failure and the folder is
/// the `.store` folder in `project` of a package named in `scripted`, so a fixture error that
/// fails plain and hooked npm alike can't pass for it.
///
/// npm runs install scripts concurrently, so which scripted package fails first varies between
/// runs. The lines name its folder `<failed store package>` and `project` `<project>`; every
/// other line, the stack trace included, stays as npm printed it. The debug log line, which
/// names each run's own log file, is left out.
pub fn linked_rerun_failure(stderr: &str, project: &Path, scripted: &[&str]) -> Vec<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .collect();
    assert!(
        lines.contains(&"npm error Error: EEXIST: file already exists, mkdir 'out'"),
        "expected npm to fail a second run of a store package's script:\n{stderr}"
    );
    let failed: Vec<&str> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("npm error path "))
        .collect();
    let [failed] = failed[..] else {
        panic!("expected one failed script folder:\n{stderr}");
    };
    // npm prints the real path, which differs from `project` under a symlinked temp dir.
    let roots: Vec<String> = [project.to_path_buf(), fs::canonicalize(project).unwrap()]
        .iter()
        .map(|root| format!("{}/node_modules/.store/", root.display()))
        .collect();
    let store_dir = roots
        .iter()
        .find_map(|root| failed.strip_prefix(root.as_str()))
        .unwrap_or_else(|| panic!("{failed} is not a store folder in {project:?}:\n{stderr}"));
    assert!(
        scripted.iter().any(|name| {
            store_dir
                .strip_prefix(&format!("{name}@"))
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(_, inner)| inner == format!("node_modules/{name}"))
        }),
        "{failed} is not the store folder of a package in {scripted:?}:\n{stderr}"
    );
    // The longer path first: `/var/x` is a suffix of `/private/var/x`.
    let mut project_paths: Vec<String> = roots
        .iter()
        .map(|root| root.trim_end_matches("/node_modules/.store/").to_owned())
        .collect();
    project_paths.sort_by_key(|path| std::cmp::Reverse(path.len()));
    lines
        .iter()
        .map(|line| {
            let line = line.replace(failed, "<failed store package>");
            project_paths
                .iter()
                .fold(line, |line, path| line.replace(path.as_str(), "<project>"))
        })
        .collect()
}

fn with_npm_runtime<T>(
    f: impl FnOnce(&npm_reflink_core::eligibility::NpmRuntime) -> T,
) -> Option<T> {
    let (node_exec_path, npm_dir) = detect_active_npm_runtime()?;
    let runtime = npm_reflink_core::eligibility::NpmRuntime {
        node_exec_path,
        npm_dir,
        node_version: None,
    };
    Some(f(&runtime))
}

/// Whether the active npm supports the modern `install-strategy=linked` layout (isolated Hidden
/// Lockfile, unmaterialized undeclared workspace links, `peerDependenciesMeta` optional peer
/// linking, and `NODE_PATH` injection for `.store` lifecycle scripts).
pub fn active_npm_supports_modern_linked_layout() -> bool {
    with_npm_runtime(|r| r.supports_modern_linked_layout()).unwrap_or(false)
}

/// Whether the Fast-Path updates an existing `install-strategy=linked` tree in place with the
/// active npm, which sweeps orphaned store entries, links and bins after its own update.
pub fn active_npm_supports_linked_in_place() -> bool {
    with_npm_runtime(|r| r.supports_modern_linked_layout() && r.supports_linked_in_place())
        .unwrap_or(false)
}

/// SHA-256, with CRLF normalized to LF, of each Arborist `reify.js` whose `actualTree` uses and
/// `#linkedActualForDiff` lifecycle were audited by hand for the linked `loadActual` skip. The hook
/// must accept each of them. npm 11.19.1 and 11.21.3 ship the same file.
pub const VERIFIED_LINKED_REIFY_SHA256: [(&str, &str); 3] = [
    (
        "10.9.11",
        "0844a72ed24a983e7da2424688c805b0b3bf5e65fb375bc1cab1d87805ca8cef",
    ),
    (
        "11.19.1, 11.21.3",
        "bcd9de86dc8bdb70797bf9ee2e5a73f1eab653dd7446e0c3ca09eab5e3d29dcd",
    ),
    (
        "12.2.3",
        "d43747975102489ed4f7579e779e68c099688f16192b4f8b9599eaf647112766",
    ),
];

/// The active npm's Arborist `reify.js`.
pub fn active_npm_reify_js_path() -> Option<PathBuf> {
    let (_node, npm_dir) = detect_active_npm_runtime()?;
    let path = npm_dir.join("node_modules/@npmcli/arborist/lib/arborist/reify.js");
    path.is_file().then_some(path)
}

/// SHA-256 of `text` with CRLF line endings normalized to LF, as lowercase hex.
pub fn lf_sha256_hex(text: &str) -> String {
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(text.replace("\r\n", "\n").as_bytes());
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The audited npm versions whose `reify.js` is `text`, if any.
pub fn verified_linked_reify(text: &str) -> Option<&'static str> {
    let digest = lf_sha256_hex(text);
    VERIFIED_LINKED_REIFY_SHA256
        .iter()
        .find(|(_, sha)| *sha == digest)
        .map(|(versions, _)| *versions)
}

/// Whether `hook.cjs`'s `reifyIgnoresLinkedActualChildren` accepts the `reify.js` at `path`.
pub fn hook_accepts_linked_reify(path: &Path) -> bool {
    let hook = hook_bundle_path();
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args([
            "-e",
            "const fs = require('node:fs');\
             const { reifyIgnoresLinkedActualChildren } = require(process.argv[1]);\
             process.stdout.write(String(\
               reifyIgnoresLinkedActualChildren(fs.readFileSync(process.argv[2], 'utf8'))))",
        ])
        .arg(hook)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "probe reify.js: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    match out.stdout.as_slice() {
        b"true" => true,
        b"false" => false,
        other => panic!("probe printed {:?}", String::from_utf8_lossy(other)),
    }
}

/// Whether the active npm enforces root `devEngines` (npm 10.9.0+ / 11+ / 12+).
pub fn active_npm_supports_dev_engines() -> bool {
    with_npm_runtime(|r| r.supports_dev_engines()).unwrap_or(false)
}

/// Copies the pristine TypeScript fixture, root `overrides` included, without toolchain pins
/// (`packageManager`/`volta`).
pub fn typescript_copy() -> TempDir {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
    let pkg = tmp.path().join("package.json");
    let raw = fs::read_to_string(&pkg).unwrap();
    let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let obj = val.as_object_mut().unwrap();
    obj.remove("packageManager");
    obj.remove("volta");
    fs::write(&pkg, serde_json::to_string_pretty(&val).unwrap()).unwrap();
    tmp
}

pub fn build_tgz(files: &[(&str, &[u8], u32)]) -> (Vec<u8>, Integrity) {
    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        for &(rel_path, content, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(mode);
            header.set_mtime(1_700_000_000);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("package/{rel_path}"), content)
                .unwrap();
        }
        builder.finish().unwrap();
    }
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&tar_buf).unwrap();
    let tgz = gz.finish().unwrap();
    let digest: [u8; 64] = Sha512::digest(&tgz).into();
    (tgz, Integrity::from_sha512_bytes(digest))
}

pub fn write_cacache_blob(npm_cache_root: &Path, integrity: &Integrity, bytes: &[u8]) {
    let blob = content_path(&npm_cache_root.join("_cacache"), integrity);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(blob, bytes).unwrap();
}

/// One response from a [`LocalTarballRegistry`] responder: extra headers and the body.
pub struct RegistryReply {
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// Full HTTP response for [`LocalTarballRegistry::serve_http`] (custom status line & headers).
pub struct HttpReply {
    pub status: &'static str,
    pub content_type: Option<&'static str>,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status: "200 OK",
            content_type: Some(content_type),
            headers: Vec::new(),
            body,
        }
    }

    pub fn status(status: &'static str) -> Self {
        Self {
            status,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// Minimal local HTTP registry serving static tarball paths for offline real-npm parity tests.
pub struct LocalTarballRegistry {
    base_url: String,
    addr: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LocalTarballRegistry {
    pub fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
        Self::start_with(|_| routes)
    }

    /// Starts the registry, building its routes from the base URL (for packuments whose
    /// `dist.tarball` must point back at this server).
    pub fn start_with(build_routes: impl FnOnce(&str) -> BTreeMap<String, Vec<u8>>) -> Self {
        Self::serve(|base_url| {
            let routes = build_routes(base_url);
            move |path: &str, _head: &str| {
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        })
    }

    /// Starts the registry with a responder that sees the request path and the raw request head
    /// (request line and headers), and returns the reply or `None` for a 404.
    pub fn serve<F>(build: impl FnOnce(&str) -> F) -> Self
    where
        F: Fn(&str, &str) -> Option<RegistryReply> + Send + 'static,
    {
        Self::serve_http(|base_url| {
            let respond = build(base_url);
            move |path: &str, req: &str| {
                respond(path, req).map(|reply| HttpReply {
                    status: "200 OK",
                    content_type: Some(if path.ends_with(".tgz") {
                        "application/octet-stream"
                    } else {
                        "application/json"
                    }),
                    headers: reply.headers,
                    body: reply.body,
                })
            }
        })
    }

    /// Like [`Self::serve`], but lets the responder choose the HTTP status line and headers
    /// (for 304/403/204/Content-Encoding tests).
    pub fn serve_http<F>(build: impl FnOnce(&str) -> F) -> Self
    where
        F: Fn(&str, &str) -> Option<HttpReply> + Send + 'static,
    {
        use std::{
            io::{Read as _, Write as _},
            net::TcpListener,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let respond = build(&base_url);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("");
                if let Some(reply) = respond(path, &req) {
                    let ct = reply
                        .content_type
                        .map(|c| format!("Content-Type: {c}\r\n"))
                        .unwrap_or_default();
                    let extra: String = reply
                        .headers
                        .iter()
                        .map(|(name, value)| format!("{name}: {value}\r\n"))
                        .collect();
                    let header = format!(
                        "HTTP/1.1 {}\r\n{ct}Content-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&reply.body);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        });

        Self {
            base_url,
            addr,
            stop,
            handle: Some(handle),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

impl Drop for LocalTarballRegistry {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Builds an isolated `npm` command using dedicated user/global configs and cache directory.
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

/// Ensures `~/.npm-reflink/hook.cjs` is materialized via `npm-reflink hook path` inside an
/// isolated `HOME` directory and returns the hook path.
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

/// Formats `NODE_OPTIONS` with `--require <hook>`, quoting the path if it contains whitespace.
pub fn node_options_for_hook(hook_path: &Path) -> String {
    let s = hook_path.to_string_lossy();
    if s.chars().any(char::is_whitespace) {
        format!("--require \"{s}\"")
    } else {
        format!("--require {s}")
    }
}

/// Builds an isolated `npm` command with `NODE_OPTIONS=--require <hook>`, isolated store, and
/// isolated cache/config.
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
        .env("NPM_REFLINK_DIR", store_dir);
    if debug {
        cmd.env("NPM_REFLINK_DEBUG", "1");
    }
    cmd
}

/// Runs `npm-reflink fast-path` with isolated store, cache, and npm config.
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

/// Builds the `npm-reflink fast-path` command [`run_fast_path_cli`] runs.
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

/// Returns the umask the test process runs under, read in a `/bin/sh` child so the test process
/// never changes its own (shared by every test thread).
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

/// Parses stdout and asserts it contains exactly one JSON object (no stray text).
pub fn parse_single_json_stdout(out: &std::process::Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "expected JSON object on stdout, got empty output; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut stream = serde_json::Deserializer::from_str(trimmed).into_iter::<serde_json::Value>();
    let first = stream
        .next()
        .unwrap_or_else(|| panic!("no JSON on stdout: {stdout:?}"))
        .unwrap_or_else(|e| panic!("invalid JSON on stdout ({e}): {stdout:?}"));
    assert!(
        stream.next().is_none(),
        "expected exactly one JSON object on stdout, got trailing data: {stdout:?}"
    );
    assert!(
        first.is_object(),
        "expected JSON object on stdout, got: {first}"
    );
    first
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeEntry {
    Dir {
        mode: u32,
    },
    File {
        contents: Vec<u8>,
        mode: u32,
        /// The file shares its inode with a file outside the snapshot root: in these tests, a
        /// Package Store file it is hardlinked to. A hardlink between two files inside the root,
        /// such as the one node-gyp makes from `build/Release/obj.target/<addon>.node` to
        /// `build/Release/<addon>.node` on Linux, doesn't count.
        linked_outside: bool,
    },
    Symlink {
        target: String,
    },
}

pub fn snapshot_tree(root: &Path) -> BTreeMap<String, TreeEntry> {
    let mut out = BTreeMap::new();
    if !root.exists() {
        return out;
    }
    let mut links = BTreeMap::new();
    walk_snapshot(root, Path::new(""), &mut out, &mut links);
    // A file is linked outside the root when it has more links than paths in the snapshot.
    let mut seen: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    for (inode, _) in links.values() {
        *seen.entry(*inode).or_default() += 1;
    }
    for (rel, (inode, nlink)) in links {
        if let Some(TreeEntry::File { linked_outside, .. }) = out.get_mut(&rel) {
            *linked_outside = nlink > seen[&inode];
        }
    }
    out
}

/// `links` maps each file's relative path to its `(device, inode)` and link count.
fn walk_snapshot(
    root: &Path,
    rel: &Path,
    out: &mut BTreeMap<String, TreeEntry>,
    links: &mut BTreeMap<String, ((u64, u64), u64)>,
) {
    let cur = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut entries: Vec<_> = fs::read_dir(&cur).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let child_rel = rel.join(entry.file_name());
        let rel_str = child_rel.to_string_lossy().replace('\\', "/");
        let meta = fs::symlink_metadata(&path).unwrap();
        let ft = meta.file_type();

        #[cfg(unix)]
        let (mode, inode, nlink) = {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            (
                meta.permissions().mode() & 0o777,
                (meta.dev(), meta.ino()),
                meta.nlink(),
            )
        };
        #[cfg(not(unix))]
        let (mode, inode, nlink) = (0u32, (0u64, 0u64), 1u64);

        if ft.is_symlink() {
            let target = fs::read_link(&path)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel_str, TreeEntry::Symlink { target });
        } else if ft.is_dir() {
            out.insert(rel_str, TreeEntry::Dir { mode });
            walk_snapshot(root, &child_rel, out, links);
        } else if ft.is_file() {
            let contents = fs::read(&path).unwrap();
            links.insert(rel_str.clone(), (inode, nlink));
            out.insert(
                rel_str,
                TreeEntry::File {
                    contents,
                    mode,
                    linked_outside: false,
                },
            );
        }
    }
}

/// Compares a vanilla `npm ci` `node_modules` snapshot against a `fast-path` snapshot.
pub fn assert_trees_match_npm(
    npm_tree: &BTreeMap<String, TreeEntry>,
    fp_tree: &BTreeMap<String, TreeEntry>,
    ignore_empty_npm_scope_dirs: bool,
) {
    let filtered_npm: BTreeMap<&String, &TreeEntry> = npm_tree
        .iter()
        .filter(|(rel, entry)| {
            if !ignore_empty_npm_scope_dirs {
                return true;
            }
            let is_empty_scope_dir = matches!(entry, TreeEntry::Dir { .. })
                && rel
                    .rsplit('/')
                    .next()
                    .is_some_and(|seg| seg.starts_with('@'))
                && !npm_tree.keys().any(|k| {
                    k.len() > rel.len()
                        && k.starts_with(rel.as_str())
                        && k.as_bytes()[rel.len()] == b'/'
                });
            !is_empty_scope_dir
        })
        .collect();

    let npm_keys: Vec<&String> = filtered_npm.keys().copied().collect();
    let fp_keys: Vec<&String> = fp_tree.keys().collect();
    if npm_keys != fp_keys {
        let only_npm: Vec<&&String> = npm_keys
            .iter()
            .filter(|k| !fp_tree.contains_key(**k))
            .collect();
        let only_fp: Vec<&&String> = fp_keys
            .iter()
            .filter(|k| !filtered_npm.contains_key(*k))
            .collect();
        panic!(
            "node_modules path set mismatch!\nonly in npm ci ({}): {:?}\nonly in fast-path ({}): {:?}",
            only_npm.len(),
            &only_npm[..only_npm.len().min(20)],
            only_fp.len(),
            &only_fp[..only_fp.len().min(20)],
        );
    }

    for (rel, npm_entry) in filtered_npm {
        let fp_entry = &fp_tree[rel];
        if rel == ".package-lock.json" {
            let (
                TreeEntry::File {
                    contents: npm_bytes,
                    ..
                },
                TreeEntry::File {
                    contents: fp_bytes, ..
                },
            ) = (npm_entry, fp_entry)
            else {
                panic!(".package-lock.json must be a regular file in both trees");
            };
            assert!(
                fp_bytes.ends_with(b"\n"),
                "fast-path .package-lock.json must end with a trailing newline"
            );
            let npm_val: serde_json::Value = serde_json::from_slice(npm_bytes).unwrap();
            let fp_val: serde_json::Value = serde_json::from_slice(fp_bytes).unwrap();
            assert_eq!(fp_val["lockfileVersion"], 3);
            assert_eq!(fp_val["requires"], true);
            assert_eq!(
                fp_val["packages"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect::<Vec<_>>(),
                npm_val["packages"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect::<Vec<_>>(),
                "Hidden Lockfile packages keys mismatch"
            );
            continue;
        }

        match (npm_entry, fp_entry) {
            (TreeEntry::Dir { mode: npm_mode }, TreeEntry::Dir { mode: fp_mode }) => {
                assert_eq!(
                    fp_mode, npm_mode,
                    "directory mode mismatch at `{rel}`: npm={npm_mode:#o}, fast-path={fp_mode:#o}"
                );
            }
            (TreeEntry::Symlink { target: nt }, TreeEntry::Symlink { target: ft }) => {
                assert_eq!(
                    ft, nt,
                    "symlink target mismatch at `{rel}`: npm=`{nt}`, fast-path=`{ft}`"
                );
            }
            (
                TreeEntry::File {
                    contents: nc,
                    mode: nm,
                    linked_outside: npm_linked,
                },
                TreeEntry::File {
                    contents: fc,
                    mode: fm,
                    linked_outside: fp_linked,
                },
            ) => {
                assert_eq!(fc, nc, "file content mismatch at `{rel}`");
                if *fp_linked || *npm_linked {
                    if *fp_linked {
                        assert_eq!(
                            fm & 0o222,
                            0,
                            "file `{rel}` hardlinked to the Package Store should stay read-only, \
                             got {fm:#o}"
                        );
                    }
                    if *fp_linked && *npm_linked {
                        assert_eq!(
                            fm, nm,
                            "hardlinked file mode changed at `{rel}`: before={nm:#o}, after={fm:#o}"
                        );
                    } else {
                        // A hardlink keeps the Store Entry's read-only mode, whatever the umask:
                        // `0o444` plus the tarball's execute bits, which include every execute
                        // bit npm's umask left.
                        assert!(
                            fm & !0o111 == 0o444 && fm & nm & 0o111 == nm & 0o111,
                            "hardlinked file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                        );
                    }
                } else {
                    assert_eq!(
                        fm, nm,
                        "file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                    );
                }
            }
            (a, b) => panic!("entry kind mismatch at `{rel}`: npm={a:?}, fast-path={b:?}"),
        }
    }
}

/// Runs `git` with no user or system config, so the test never reads or writes the user's.
#[cfg(unix)]
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Commits `files` to a new bare repository at `<root>/<name>.git` and returns the
/// `git+file://…#<sha>` spec npm records for it.
#[cfg(unix)]
pub fn bare_git_dependency(root: &Path, name: &str, files: &[(&str, &str)]) -> String {
    let work = root.join(format!("{name}-src"));
    fs::create_dir_all(&work).unwrap();
    for (rel, content) in files {
        let path = work.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    git(&work, &["init", "-q"]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "init"]);
    let bare = root.join(format!("{name}.git"));
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    format!(
        "git+file://{}#{}",
        bare.display(),
        git(&work, &["rev-parse", "HEAD"])
    )
}

/// Every Git memo record file under `<store>/v2/git/<hh>/`.
pub fn git_records(store: &Path) -> Vec<PathBuf> {
    let Ok(shards) = fs::read_dir(store.join("v2/git")) else {
        return Vec::new();
    };
    shards
        .map(|shard| shard.unwrap().path())
        .filter(|shard| shard.is_dir())
        .flat_map(|shard| fs::read_dir(shard).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| !path.file_name().unwrap().to_string_lossy().starts_with('.'))
        .collect()
}

pub fn git_record_count(store: &Path) -> usize {
    git_records(store).len()
}

/// Git Ingestion runs after npm moved on and may finish after npm exits.
pub fn wait_for_git_records(store: &Path, expected: usize) {
    for _ in 0..100 {
        if git_record_count(store) >= expected {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A directory holding a `git` that fails every call, and `PATH` with it first: an install that
/// still runs `git` cannot succeed.
#[cfg(unix)]
pub fn path_without_git(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt as _;

    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("git"),
        "#!/bin/sh\necho \"git disabled: $*\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(dir.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// Whether `git` runs here.
pub fn git_available() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// A preload that answers pacote's requests for `https://codeload.github.com/…` tarballs without
/// the network: with the archive at `FAKE_CODELOAD_TARBALL`, or, when `FAKE_CODELOAD_STATUS` is
/// set, with the HTTP error `make-fetch-happen` raises. Each request is logged to
/// `FAKE_CODELOAD_LOG`. A preload that cannot install itself exits, so nothing reaches GitHub.
pub const CODELOAD_STUB: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
let entry = '';
try {
  entry = fs.realpathSync(process.argv[1] || '');
} catch {}
if (entry.endsWith('/npm/bin/npm-cli.js') || entry.endsWith('/npm/lib/cli.js')) {
  try {
    const npmDir = path.dirname(path.dirname(entry));
    const pacoteMain = require.resolve('pacote', { paths: [npmDir] });
    const pacoteDir = path.dirname(pacoteMain);
    const { RemoteFetcher } = require(pacoteMain);
    const minipass = require(require.resolve('minipass', { paths: [pacoteDir] }));
    const Minipass = minipass.Minipass || minipass;
    const key = Symbol.for('pacote.Fetcher._tarballFromResolved');
    const original = RemoteFetcher.prototype[key];
    if (typeof original !== 'function') {
      throw new Error('RemoteFetcher has no tarballFromResolved');
    }
    RemoteFetcher.prototype[key] = function codeloadStub() {
      const url = String(this.resolved);
      if (!url.startsWith('https://codeload.github.com/')) {
        return original.call(this);
      }
      fs.appendFileSync(process.env.FAKE_CODELOAD_LOG, `${url}\n`);
      const stream = new Minipass();
      setImmediate(() => {
        const status = Number(process.env.FAKE_CODELOAD_STATUS || 0);
        if (status) {
          class HttpErrorGeneral extends Error {}
          const er = new HttpErrorGeneral(`${status} Not Found - GET ${url}`);
          er.statusCode = status;
          er.code = `E${status}`;
          stream.emit('error', er);
          return;
        }
        fs.createReadStream(process.env.FAKE_CODELOAD_TARBALL)
          .on('error', (er) => stream.emit('error', er))
          .pipe(stream);
      });
      return stream;
    };
  } catch (err) {
    process.stderr.write(`codeload stub failed: ${err && err.message}\n`);
    process.exit(97);
  }
}
"#;

/// Asserts every Store Entry under `store` has the modes it was published with, and returns how
/// many entries were writable.
///
/// Every entry in `v2/packages` (root included) must have no write bit anywhere. Every entry in
/// `v2/writable-packages` (only on stores where Materialization clones whole directories, such as
/// APFS) must have npm's modes under umask `0o022`: directories `0o755`, files `0o644` plus their
/// execute bits, and no file hardlinked to a path outside its own entry. Shard directories stay
/// writable so Ingestion can stage into them.
#[cfg(unix)]
pub fn assert_store_entries_published(store: &Path) -> usize {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    // `inode -> (nlink, paths seen in this entry)`, so a writable entry may hold hardlinks
    // between its own files (as a tarball can) but none to a path outside it.
    fn walk(dir: &Path, writable: bool, links: &mut BTreeMap<u64, (u64, u64)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_symlink() {
                continue;
            }
            let mode = meta.permissions().mode() & 0o7777;
            if !writable {
                assert_eq!(
                    mode & 0o222,
                    0,
                    "store path `{}` is writable",
                    path.display()
                );
            } else if meta.is_dir() {
                assert_eq!(mode, 0o755, "writable entry dir `{}`", path.display());
            } else {
                assert_eq!(
                    mode & !0o111,
                    0o644,
                    "writable entry file `{}`",
                    path.display()
                );
                links.entry(meta.ino()).or_insert((meta.nlink(), 0)).1 += 1;
            }
            if meta.is_dir() {
                walk(&path, writable, links);
            }
        }
    }

    let mut writable_entries = 0;
    for (dir_rel, writable) in [("v2/packages", false), ("v2/writable-packages", true)] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards {
            let shard_path = shard.unwrap().path();
            if shard_path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            for entry in fs::read_dir(&shard_path).unwrap() {
                let entry = entry.unwrap().path();
                if entry
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                {
                    continue;
                }
                let root_mode = fs::symlink_metadata(&entry).unwrap().permissions().mode() & 0o7777;
                if writable {
                    writable_entries += 1;
                    assert_eq!(
                        root_mode,
                        0o755,
                        "writable Store Entry `{}`",
                        entry.display()
                    );
                } else {
                    assert_eq!(
                        root_mode & 0o222,
                        0,
                        "Store Entry `{}` is writable",
                        entry.display()
                    );
                }
                let mut links = BTreeMap::new();
                walk(&entry, writable, &mut links);
                for (inode, (nlink, seen)) in links {
                    assert_eq!(
                        nlink,
                        seen,
                        "writable Store Entry `{}` shares inode {inode} with a path outside it",
                        entry.display()
                    );
                }
            }
        }
    }
    writable_entries
}

pub fn stderr_str(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

pub fn assert_ok(out: &std::process::Output, label: &str) {
    assert!(
        out.status.success(),
        "{label} failed (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// Strips the trailing ` in <duration>` from npm's install summary line so vanilla and hooked
/// summaries can be compared verbatim.
pub fn strip_npm_summary_duration(line: &str) -> &str {
    line.rsplit_once(" in ")
        .filter(|(_, tail)| {
            let t = tail.trim();
            t.ends_with("ms") || t.ends_with('s') || t.ends_with('m')
        })
        .map_or(line, |(head, _)| head)
}

pub fn npm_summary(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|line| {
            line.starts_with("added ")
                || line.starts_with("removed ")
                || line.starts_with("changed ")
                || line.starts_with("up to date")
        })
        .map(|line| strip_npm_summary_duration(line).to_owned())
        .unwrap_or_default()
}

pub fn npm_error_lines(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .map(str::to_owned)
        .collect()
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

/// Returns any `.npm-reflink*` staging/backup entries left directly inside `dir`.
pub fn find_reflink_leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".npm-reflink"))
        })
        .collect()
}

/// Lists published Store Entry directories across `v2/packages` and `v2/writable-packages`.
pub fn store_entry_dirs(store: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(rel)) else {
            continue;
        };
        for shard in shards.filter_map(Result::ok) {
            let sp = shard.path();
            if sp
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                || !sp.is_dir()
            {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&sp) {
                for entry in entries.filter_map(Result::ok) {
                    let ep = entry.path();
                    if !ep
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    {
                        out.push(ep);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// Lists integrity memo files under `<store>/v2/integrity/<hh>/`.
pub fn integrity_memo_files(store: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(shards) = fs::read_dir(store.join("v2/integrity")) else {
        return out;
    };
    for shard in shards.filter_map(Result::ok) {
        let sp = shard.path();
        if !sp.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&sp) {
            for entry in entries.filter_map(Result::ok) {
                let ep = entry.path();
                if !ep
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                {
                    out.push(ep);
                }
            }
        }
    }
    out.sort();
    out
}

/// Compares `node_modules` (plus any extra workspace subtrees) and `package-lock.json` between a
/// vanilla project directory and a hooked project directory.
pub fn assert_project_parity(vanilla: &Path, hooked: &Path, extra_subtrees: &[&str], label: &str) {
    let ignore_empty = npm_leaves_empty_scope_dirs();
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
        ignore_empty,
    );
    for sub in extra_subtrees {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(sub)),
            &snapshot_tree(&hooked.join(sub)),
            ignore_empty,
        );
    }
    let v_lock = vanilla.join("package-lock.json");
    let h_lock = hooked.join("package-lock.json");
    if v_lock.is_file() || h_lock.is_file() {
        assert_eq!(
            fs::read_to_string(&h_lock).ok(),
            fs::read_to_string(&v_lock).ok(),
            "{label}: package-lock.json differs from vanilla npm"
        );
    }
}
