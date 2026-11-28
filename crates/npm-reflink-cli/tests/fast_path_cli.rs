use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime},
};

use npm_reflink_core::{
    eligibility::{NpmRuntime, Platform},
    fast_path::{FastPathOptions, FastPathStatus, run_fast_path},
    store::Store,
};
use npm_reflink_fs::Materializer;
use tempfile::TempDir;

#[cfg(test)]
mod helpers {
    use std::{
        collections::BTreeMap,
        fs,
        io::Write as _,
        path::{Path, PathBuf},
        process::Command,
    };

    use flate2::{Compression, write::GzEncoder};
    use npm_reflink_core::{cacache::content_path, store::Integrity};
    use sha2::{Digest as _, Sha512};
    use tempfile::TempDir;

    pub(super) fn bin_path() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_npm-reflink"))
    }

    pub(super) fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("npm-reflink-core")
            .join("tests")
            .join("fixtures")
    }

    pub(super) fn require_npm_parity() -> bool {
        std::env::var_os("NPM_REFLINK_REQUIRE_NPM_PATH_PARITY").is_some_and(|v| v == "1")
    }

    pub(super) fn npm_version() -> Option<String> {
        let out = Command::new("npm").arg("--version").output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    pub(super) fn npm_major_version() -> Option<u32> {
        npm_version()?.split('.').next()?.parse().ok()
    }

    /// Resolves the active `node` executable and `npm` package directory (including when `npm` on
    /// `PATH` is a shim manager like `vp`, `volta`, or `asdf`), mirroring what `hook.cjs` passes
    /// to `npm-reflink fast-path --node ... --npm-dir ...`.
    pub(super) fn detect_active_npm_runtime() -> Option<(PathBuf, PathBuf)> {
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

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let ty = entry.file_type().unwrap();
            let target = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if ty.is_file() {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// Copies the TypeScript fixture without root `overrides` (which send the pristine fixture to
    /// vanilla npm; issue #20) and without toolchain pins (`packageManager`/`volta`). npm installs
    /// the exact same 337-package tree either way.
    pub(super) fn typescript_copy_without_overrides() -> TempDir {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
        let pkg = tmp.path().join("package.json");
        let raw = fs::read_to_string(&pkg).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.remove("overrides");
        obj.remove("packageManager");
        obj.remove("volta");
        fs::write(&pkg, serde_json::to_string_pretty(&val).unwrap()).unwrap();
        tmp
    }

    pub(super) fn build_tgz(files: &[(&str, &[u8], u32)]) -> (Vec<u8>, Integrity) {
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

    pub(super) fn write_cacache_blob(npm_cache_root: &Path, integrity: &Integrity, bytes: &[u8]) {
        let blob = content_path(&npm_cache_root.join("_cacache"), integrity);
        fs::create_dir_all(blob.parent().unwrap()).unwrap();
        fs::write(blob, bytes).unwrap();
    }

    /// Minimal local HTTP registry serving static tarball paths for offline real-npm parity tests.
    pub(super) struct LocalTarballRegistry {
        base_url: String,
        addr: std::net::SocketAddr,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LocalTarballRegistry {
        pub(super) fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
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
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf) else {
                        continue;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("");
                    if let Some(body) = routes.get(path) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            });

            Self {
                base_url: format!("http://{addr}"),
                addr,
                stop,
                handle: Some(handle),
            }
        }

        pub(super) fn url(&self, path: &str) -> String {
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
    pub(super) fn isolated_npm_cmd(cwd: &Path, scratch: &Path, cache_dir: &Path) -> Command {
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

    /// Runs `npm-reflink fast-path` with isolated store, cache, and npm config.
    pub(super) fn run_fast_path_cli(
        cwd: &Path,
        store_dir: &Path,
        cache_dir: &Path,
        scratch: &Path,
        runtime: Option<(&Path, &Path)>,
        extra_args: &[&str],
        debug: bool,
    ) -> std::process::Output {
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
        cmd.output().unwrap()
    }

    /// Parses stdout and asserts it contains exactly one JSON object (no stray text).
    pub(super) fn parse_single_json_stdout(out: &std::process::Output) -> serde_json::Value {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim();
        assert!(
            !trimmed.is_empty(),
            "expected JSON object on stdout, got empty output; stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut stream =
            serde_json::Deserializer::from_str(trimmed).into_iter::<serde_json::Value>();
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
    pub(super) enum TreeEntry {
        Dir {
            mode: u32,
        },
        File {
            contents: Vec<u8>,
            mode: u32,
            nlink: u64,
        },
        Symlink {
            target: String,
        },
    }

    pub(super) fn snapshot_tree(root: &Path) -> BTreeMap<String, TreeEntry> {
        let mut out = BTreeMap::new();
        if !root.exists() {
            return out;
        }
        walk_snapshot(root, Path::new(""), &mut out);
        out
    }

    fn walk_snapshot(root: &Path, rel: &Path, out: &mut BTreeMap<String, TreeEntry>) {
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
            let (mode, nlink) = {
                use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
                (meta.permissions().mode() & 0o777, meta.nlink())
            };
            #[cfg(not(unix))]
            let (mode, nlink) = (0u32, 1u64);

            if ft.is_symlink() {
                let target = fs::read_link(&path)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel_str, TreeEntry::Symlink { target });
            } else if ft.is_dir() {
                out.insert(rel_str, TreeEntry::Dir { mode });
                walk_snapshot(root, &child_rel, out);
            } else if ft.is_file() {
                let contents = fs::read(&path).unwrap();
                out.insert(
                    rel_str,
                    TreeEntry::File {
                        contents,
                        mode,
                        nlink,
                    },
                );
            }
        }
    }

    /// Compares a vanilla `npm ci` `node_modules` snapshot against a `fast-path` snapshot.
    ///
    /// Checks exact path set, file contents, symlink targets, `.bin` links, Hidden Lockfile
    /// semantic equivalence, and file/dir modes (accounting for read-only hardlinked
    /// `Mode::Shared` files on non-CoW filesystems like ext4 where `nlink > 1` keeps the Store
    /// Entry's `0o444`/`0o555` mode, and for host `umask` variations like `0o002` vs `0o022`).
    ///
    /// When `ignore_empty_npm_scope_dirs` is `true` (npm 10 only), ignores empty `@scope`
    /// directories left behind by npm 10's sparse-tree pruning of skipped optional scoped
    /// dependencies (fixed in npm 11); every real package, file, mode, symlink, and `.bin` link
    /// is still compared strictly.
    pub(super) fn assert_trees_match_npm(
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
                        fp_mode & !0o020,
                        npm_mode & !0o020,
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
                        nlink: npm_nlink,
                    },
                    TreeEntry::File {
                        contents: fc,
                        mode: fm,
                        nlink,
                    },
                ) => {
                    assert_eq!(fc, nc, "file content mismatch at `{rel}`");
                    if *nlink > 1 || *npm_nlink > 1 {
                        if *nlink > 1 {
                            assert_eq!(
                                fm & 0o222,
                                0,
                                "hardlinked file `{rel}` should stay read-only, got {fm:#o}"
                            );
                        }
                        if *nlink > 1 && *npm_nlink > 1 {
                            assert_eq!(
                                fm, nm,
                                "hardlinked file mode changed at `{rel}`: before={nm:#o}, after={fm:#o}"
                            );
                        } else {
                            assert_eq!(
                                (fm | 0o200) & 0o755,
                                (nm | 0o200) & 0o755,
                                "hardlinked file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                            );
                        }
                    } else {
                        assert_eq!(
                            fm & !0o020,
                            nm & !0o020,
                            "file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                        );
                    }
                }
                (a, b) => panic!("entry kind mismatch at `{rel}`: npm={a:?}, fast-path={b:?}"),
            }
        }
    }
}

use helpers::*;

#[test]
fn help_hides_fast_path_subcommand() {
    let out = Command::new(bin_path()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("fast-path"),
        "help output should hide `fast-path`: {stdout}"
    );
}

#[test]
fn fast_path_falls_back_on_unknown_runtime_overrides_and_cache_miss() {
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    // 1. Unknown runtime (empty PATH, no --node/--npm-dir) -> fallback with exit 0.
    let out = Command::new(bin_path())
        .args(["fast-path", "--cwd"])
        .arg(fixtures_dir().join("workspace-monorepo"))
        .args(["--command", "ci"])
        .env("PATH", "")
        .env("HOME", scratch.path())
        .env("NPM_REFLINK_DIR", store.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert!(json["reason"].as_str().unwrap().contains("unknown"));
    assert_eq!(json["added"], 0);
    assert_eq!(json["scripts"], serde_json::json!([]));

    // 2. Pristine TypeScript fixture with root `overrides` -> fallback with exit 0.
    let out = run_fast_path_cli(
        &fixtures_dir().join("typescript"),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert!(json["reason"].as_str().unwrap().contains("overrides"));

    // 3. Eligible project with empty `_cacache` -> fallback with exact reason `cache-miss`.
    let out = run_fast_path_cli(
        &fixtures_dir().join("workspace-monorepo"),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--os", "darwin", "--cpu", "arm64"],
        true,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert_eq!(json["reason"], "cache-miss");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=fallback"),
        "expected debug phase timings on stderr, got: {stderr}"
    );
}

#[test]
fn workspace_monorepo_fast_path_links_bins_noop_extra_entries_and_npm_parity() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    // Build real registry tarballs for the workspace monorepo.
    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0","license":"MIT","bin":{"lp":"bin/lp.js"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '2.0.0';\n", 0o644),
        (
            "bin/lp.js",
            b"#!/usr/bin/env node\r\nconsole.log('lp2');\n",
            0o644,
        ),
    ]);
    let (native_tgz, native_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"native-addon","version":"1.0.0","license":"MIT","scripts":{"install":"echo build"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = {};\n", 0o644),
    ]);
    let (tool_tgz, tool_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"shared-tool","version":"1.0.0","license":"MIT","bin":{"shared-tool":"bin/shared-tool.js"}}"#,
            0o644,
        ),
        (
            "bin/shared-tool.js",
            b"#!/usr/bin/env node\nconsole.log('tool');\n",
            0o755,
        ),
    ]);

    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);
    write_cacache_blob(cache_dir.path(), &native_int, &native_tgz);
    write_cacache_blob(cache_dir.path(), &tool_int, &tool_tgz);

    // Create workspace monorepo layout.
    fs::create_dir_all(project.path().join("packages/pkg-a/bin")).unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{
  "name": "monorepo-root",
  "version": "1.0.0",
  "private": true,
  "workspaces": ["packages/*"],
  "devDependencies": {
    "shared-tool": "^1.0.0"
  }
}
"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{
  "name": "@demo/pkg-a",
  "version": "1.0.0",
  "bin": {
    "demo-a": "./bin/cli.js"
  },
  "dependencies": {
    "@demo/pkg-b": "^1.0.0",
    "left-pad": "^1.3.0"
  }
}
"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/bin/cli.js"),
        "#!/usr/bin/env node\nconsole.log('demo-a');\n",
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{
  "name": "@demo/pkg-b",
  "version": "1.0.0",
  "dependencies": {
    "left-pad": "^2.0.0",
    "native-addon": "^1.0.0"
  }
}
"#,
    )
    .unwrap();

    let lockfile_json = serde_json::json!({
        "name": "monorepo-root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "monorepo-root",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "devDependencies": { "shared-tool": "^1.0.0" }
            },
            "node_modules/@demo/pkg-a": {
                "resolved": "packages/pkg-a",
                "link": true
            },
            "node_modules/@demo/pkg-b": {
                "resolved": "packages/pkg-b",
                "link": true
            },
            "node_modules/left-pad": {
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": lp1_int.to_sri(),
                "license": "MIT"
            },
            "node_modules/native-addon": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/native-addon/-/native-addon-1.0.0.tgz",
                "integrity": native_int.to_sri(),
                "hasInstallScript": true,
                "license": "MIT"
            },
            "node_modules/shared-tool": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/shared-tool/-/shared-tool-1.0.0.tgz",
                "integrity": tool_int.to_sri(),
                "dev": true,
                "license": "MIT",
                "bin": { "shared-tool": "bin/shared-tool.js" }
            },
            "packages/pkg-a": {
                "name": "@demo/pkg-a",
                "version": "1.0.0",
                "bin": { "demo-a": "bin/cli.js" },
                "dependencies": {
                    "@demo/pkg-b": "^1.0.0",
                    "left-pad": "^1.3.0"
                }
            },
            "packages/pkg-b": {
                "name": "@demo/pkg-b",
                "version": "1.0.0",
                "dependencies": {
                    "left-pad": "^2.0.0",
                    "native-addon": "^1.0.0"
                }
            },
            "packages/pkg-b/node_modules/left-pad": {
                "version": "2.0.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                "integrity": lp2_int.to_sri(),
                "license": "MIT",
                "bin": { "lp": "bin/lp.js" }
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lockfile_json).unwrap(),
    )
    .unwrap();

    // Plant a simulated crashed temp dir beside `node_modules` to verify crash recovery.
    let stale_tmp = project.path().join("node_modules.npm-reflink-tmp-99999999");
    fs::create_dir_all(&stale_tmp).unwrap();
    fs::write(stale_tmp.join("junk"), "leftover").unwrap();

    // Run Fast-Path `ci` (without `--ignore-scripts` so `scripts` lists `native-addon`).
    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--npm-major", "11", "--command", "ci", "--", "--no-audit"],
        true,
    );
    assert!(
        out.status.success(),
        "fast-path failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let res = parse_single_json_stdout(&out);
    assert_eq!(res["status"], "done");
    assert!(res["reason"].is_null());
    assert_eq!(res["added"], 6);
    assert_eq!(
        res["scripts"],
        serde_json::json!(["node_modules/native-addon"])
    );
    assert!(
        !stale_tmp.exists(),
        "crashed leftover temp dir should be swept"
    );

    // Verify workspace symlinks, nested `node_modules`, `.bin` links, CRLF fix, and modes.
    assert_eq!(
        fs::read_link(project.path().join("node_modules/@demo/pkg-a")).unwrap(),
        PathBuf::from("../../packages/pkg-a")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/@demo/pkg-b")).unwrap(),
        PathBuf::from("../../packages/pkg-b")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/demo-a")).unwrap(),
        PathBuf::from("../@demo/pkg-a/bin/cli.js")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/shared-tool")).unwrap(),
        PathBuf::from("../shared-tool/bin/shared-tool.js")
    );
    assert_eq!(
        fs::read_link(project.path().join("packages/pkg-b/node_modules/.bin/lp")).unwrap(),
        PathBuf::from("../left-pad/bin/lp.js")
    );
    assert_eq!(
        fs::read(
            project
                .path()
                .join("packages/pkg-b/node_modules/left-pad/bin/lp.js")
        )
        .unwrap(),
        b"#!/usr/bin/env node\nconsole.log('lp2');\n",
        "CRLF hashbang should be converted to LF"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ws_bin_mode = fs::metadata(project.path().join("packages/pkg-a/bin/cli.js"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(ws_bin_mode, 0o755, "workspace bin must be chmod +x");
    }

    // Verify Store Entry LRU touch updates mtime on subsequent install.
    let store = Store::new(store_dir.path());
    let entry_path = store.entry_path(&lp1_int);
    let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(&entry_path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    // `install` on the fresh tree should return `noop`.
    let noop_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--no-audit"],
        false,
    );
    assert!(noop_out.status.success());
    let noop_res = parse_single_json_stdout(&noop_out);
    assert_eq!(noop_res["status"], "noop");
    assert_eq!(noop_res["added"], 0);

    // Extra non-dot entry + user `.cache` dir + stale workspace `node_modules` entry on an
    // existing tree: `install` must NOT noop and must return `fallback` (`existing-tree`) before
    // mutating anything so unchanged packages never lose build output.
    fs::create_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::write(
        project.path().join("node_modules/extra-pkg/package.json"),
        r#"{"name":"extra-pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::create_dir_all(project.path().join("node_modules/.cache")).unwrap();
    fs::write(project.path().join("node_modules/.cache/keep"), "yes").unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-a/node_modules/stale")).unwrap();

    let inst_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(inst_out.status.success());
    let inst_res = parse_single_json_stdout(&inst_out);
    assert_eq!(inst_res["status"], "fallback");
    assert_eq!(inst_res["reason"], "existing-tree");
    assert_eq!(inst_res["added"], 0);
    assert_eq!(inst_res["scripts"], serde_json::json!([]));
    assert!(project.path().join("node_modules/extra-pkg").exists());
    assert!(project.path().join("node_modules/.cache/keep").exists());

    // Deleting a `.bin` symlink on an existing tree must also invalidate `noop` and fall back.
    fs::remove_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::remove_dir_all(project.path().join("packages/pkg-a/node_modules")).unwrap();
    fs::remove_file(project.path().join("node_modules/.bin/shared-tool")).unwrap();
    let repair_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(repair_out.status.success());
    let repair_res = parse_single_json_stdout(&repair_out);
    assert_eq!(repair_res["status"], "fallback");
    assert_eq!(repair_res["reason"], "existing-tree");

    // `install` on a fresh tree that has ONLY user dot-dirs (like `.cache`) takes the Fast-Path,
    // preserves `.cache`, and updates Store Entry LRU mtime.
    fs::remove_dir_all(project.path().join("node_modules")).unwrap();
    fs::remove_dir_all(project.path().join("packages/pkg-b/node_modules")).unwrap();
    fs::create_dir_all(project.path().join("node_modules/.cache")).unwrap();
    fs::write(project.path().join("node_modules/.cache/keep"), "yes").unwrap();

    let fresh_inst_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(fresh_inst_out.status.success());
    let fresh_inst_res = parse_single_json_stdout(&fresh_inst_out);
    assert_eq!(fresh_inst_res["status"], "done");
    assert_eq!(fresh_inst_res["scripts"], serde_json::json!([]));
    assert_eq!(
        fs::read_to_string(project.path().join("node_modules/.cache/keep")).unwrap(),
        "yes",
        "`npm install` on a fresh tree must preserve user dot-dirs like `.cache`"
    );

    // Confirm `touch` updated the Store Entry's mtime during the full install above.
    let touched_mtime = fs::metadata(&entry_path).unwrap().modified().unwrap();
    assert!(
        touched_mtime > old_time,
        "Store Entry mtime should be touched for LRU GC"
    );

    // `ci` must wipe `.cache` as well (matching vanilla `npm ci`).
    let ci_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--", "ci", "--ignore-scripts"],
        false,
    );
    assert!(ci_out.status.success());
    assert_eq!(parse_single_json_stdout(&ci_out)["status"], "done");
    assert!(!project.path().join("node_modules/.cache").exists());

    // Verify with real `npm ls --all` and `npm install` when `npm` is available.
    if npm_version().is_some() {
        let ls_out = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["ls", "--all"])
            .output()
            .unwrap();
        assert!(
            ls_out.status.success(),
            "npm ls --all failed on workspace monorepo:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&ls_out.stdout),
            String::from_utf8_lossy(&ls_out.stderr)
        );

        let before_root = snapshot_tree(&project.path().join("node_modules"));
        let before_ws = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));

        let up_to_date = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["install", "--offline", "--ignore-scripts"])
            .output()
            .unwrap();
        assert!(
            up_to_date.status.success(),
            "npm install failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&up_to_date.stdout),
            String::from_utf8_lossy(&up_to_date.stderr)
        );
        let stdout = String::from_utf8_lossy(&up_to_date.stdout);
        assert!(
            stdout.contains("up to date"),
            "expected `up to date` from npm install on workspace monorepo, got: {stdout}"
        );

        let after_root = snapshot_tree(&project.path().join("node_modules"));
        let after_ws = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));
        assert_trees_match_npm(&before_root, &after_root, false);
        assert_trees_match_npm(&before_ws, &after_ws, false);
    } else if require_npm_parity() {
        panic!("`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1");
    }
}

/// Real npm `ci` vs `npm-reflink fast-path` parity test on the TypeScript fixture (with root
/// `overrides` removed because issue #20 keeps root overrides on vanilla npm; npm installs the
/// exact same 337-package tree either way).
///
/// Compares every path, file content, mode, symlink target, `.bin` link, and Hidden Lockfile,
/// then verifies `npm ls --all` exits 0 and `npm install` reports `up to date` without changing
/// the tree.
#[test]
fn real_npm_ci_vs_fast_path_typescript_parity() {
    let Some(npm_ver) = npm_version() else {
        assert!(
            !require_npm_parity(),
            "`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
        );
        eprintln!("real_npm_ci_vs_fast_path_typescript_parity: skipping (`npm` not found)");
        return;
    };
    let npm_major = npm_major_version().unwrap_or(11);

    let dir_a = typescript_copy_without_overrides();
    let dir_b = typescript_copy_without_overrides();
    let scratch = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    // 1. Warm isolated `_cacache` and produce vanilla `npm ci` reference tree in dir A.
    let npm_ci = isolated_npm_cmd(dir_a.path(), scratch.path(), cache_dir.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    if !npm_ci.status.success() {
        let stderr = String::from_utf8_lossy(&npm_ci.stderr);
        if !require_npm_parity()
            && (stderr.contains("ENOTFOUND")
                || stderr.contains("EAI_AGAIN")
                || stderr.contains("ETIMEDOUT")
                || stderr.contains("ECONNREFUSED")
                || stderr.contains("network"))
        {
            eprintln!(
                "real_npm_ci_vs_fast_path_typescript_parity: skipping (offline/network error on npm {npm_ver}): {stderr}"
            );
            return;
        }
        panic!(
            "vanilla `npm ci` failed on TypeScript (npm {npm_ver}):\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&npm_ci.stdout),
            stderr
        );
    }

    let active_rt = detect_active_npm_runtime();
    let rt_refs = active_rt.as_ref().map(|(n, d)| (n.as_path(), d.as_path()));

    // 2. Run `npm-reflink fast-path` into dir B using the warmed isolated `_cacache`.
    let major_str = npm_major.to_string();
    let fp_out = run_fast_path_cli(
        dir_b.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        rt_refs,
        &[
            "--npm-major",
            &major_str,
            "--command",
            "ci",
            "--",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
        true,
    );
    assert!(
        fp_out.status.success(),
        "fast-path failed on TypeScript:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fp_out.stdout),
        String::from_utf8_lossy(&fp_out.stderr)
    );
    let fp_json = parse_single_json_stdout(&fp_out);
    assert_eq!(fp_json["status"], "done", "got: {fp_json}");
    assert!(fp_json["reason"].is_null());
    assert!(fp_json["added"].as_u64().unwrap() > 300);
    assert_eq!(fp_json["scripts"], serde_json::json!([]));

    // 3. Full recursive tree comparison: paths, contents, modes, symlinks, `.bin`, Hidden Lockfile.
    let tree_a = snapshot_tree(&dir_a.path().join("node_modules"));
    let tree_b = snapshot_tree(&dir_b.path().join("node_modules"));
    assert_trees_match_npm(&tree_a, &tree_b, npm_major < 11);

    // 4. Fast-Path `install` immediately after `fast-path ci` must return `noop`.
    let noop_out = run_fast_path_cli(
        dir_b.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        rt_refs,
        &[
            "--npm-major",
            &major_str,
            "--command",
            "install",
            "--",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
        false,
    );
    assert!(noop_out.status.success());
    let noop_json = parse_single_json_stdout(&noop_out);
    assert_eq!(noop_json["status"], "noop", "got: {noop_json}");
    assert_eq!(noop_json["added"], 0);

    // 5. `npm ls --all` must exit 0 in dir B.
    let ls_out = isolated_npm_cmd(dir_b.path(), scratch.path(), cache_dir.path())
        .args(["ls", "--all"])
        .output()
        .unwrap();
    assert!(
        ls_out.status.success(),
        "`npm ls --all` failed in fast-path dir B (npm {npm_ver}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ls_out.stdout),
        String::from_utf8_lossy(&ls_out.stderr)
    );

    // 6. Vanilla `npm install` in dir B must report `up to date` and change nothing.
    let npm_inst = isolated_npm_cmd(dir_b.path(), scratch.path(), cache_dir.path())
        .args([
            "install",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    assert!(
        npm_inst.status.success(),
        "`npm install` failed in fast-path dir B (npm {npm_ver}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&npm_inst.stdout),
        String::from_utf8_lossy(&npm_inst.stderr)
    );
    let inst_stdout = String::from_utf8_lossy(&npm_inst.stdout);
    assert!(
        inst_stdout.contains("up to date"),
        "expected `up to date` from `npm install` in fast-path dir B (npm {npm_ver}), got: {inst_stdout}"
    );

    // On npm 11+, `tree_b_after` must match `tree_b` with zero differences. On npm 10, Arborist
    // 7's older `optionalSet` pruning leaves 3 empty `@scope` dirs (`@emnapi`, `@napi-rs`,
    // `@tybys`) after pruning skipped transitive optional deps while still reporting `up to date`.
    let tree_b_after = snapshot_tree(&dir_b.path().join("node_modules"));
    assert_trees_match_npm(&tree_b_after, &tree_b, npm_major < 11);

    // On npm 11+, even after vanilla `npm install` re-saves `.package-lock.json`, Fast-Path
    // `install` must still return `noop`.
    if npm_major >= 11 {
        let noop_after = run_fast_path_cli(
            dir_b.path(),
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            rt_refs,
            &[
                "--npm-major",
                &major_str,
                "--command",
                "install",
                "--",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ],
            false,
        );
        assert!(noop_after.status.success());
        let noop_after_json = parse_single_json_stdout(&noop_after);
        assert_eq!(noop_after_json["status"], "noop", "got: {noop_after_json}");
        assert_eq!(noop_after_json["added"], 0);
    }

    // 7. Fast-Path `ci` without `--ignore-scripts` reports ordered `hasInstallScript` paths.
    let scripts_out = run_fast_path_cli(
        dir_b.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        rt_refs,
        &[
            "--npm-major",
            &major_str,
            "--command",
            "ci",
            "--",
            "--no-audit",
            "--no-fund",
        ],
        false,
    );
    assert!(scripts_out.status.success());
    let scripts_json = parse_single_json_stdout(&scripts_out);
    assert_eq!(scripts_json["status"], "done");
    let scripts: Vec<&str> = scripts_json["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(scripts.contains(&"node_modules/dprint"), "{scripts:?}");
    assert!(scripts.contains(&"node_modules/esbuild"), "{scripts:?}");
    if cfg!(target_os = "macos") {
        assert_eq!(
            scripts,
            vec![
                "node_modules/dprint",
                "node_modules/esbuild",
                "node_modules/fsevents"
            ]
        );
    }
}

/// Real npm `ci` vs `npm-reflink fast-path` parity test for English locale collation on `.bin`
/// conflicts: `foo_bar` must win over `foo-bar` when both export `tool`
/// (`workspaces/arborist/lib/arborist/rebuild.js#L6,L18,L389`).
#[test]
fn real_npm_ci_vs_fast_path_bin_conflict_en_collation_parity() {
    let Some(npm_ver) = npm_version() else {
        assert!(
            !require_npm_parity(),
            "`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
        );
        eprintln!(
            "real_npm_ci_vs_fast_path_bin_conflict_en_collation_parity: skipping (`npm` not found)"
        );
        return;
    };
    let npm_major = npm_major_version().unwrap_or(11);

    let (dash_tgz, dash_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"foo-bar","version":"1.0.0","bin":{"tool":"cli.js"}}"#,
            0o644,
        ),
        (
            "cli.js",
            b"#!/usr/bin/env node\nconsole.log('foo-bar');\n",
            0o755,
        ),
    ]);
    let (under_tgz, under_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"foo_bar","version":"1.0.0","bin":{"tool":"cli.js"}}"#,
            0o644,
        ),
        (
            "cli.js",
            b"#!/usr/bin/env node\nconsole.log('foo_bar');\n",
            0o755,
        ),
    ]);

    let mut routes = BTreeMap::new();
    routes.insert("/foo-bar/-/foo-bar-1.0.0.tgz".to_owned(), dash_tgz);
    routes.insert("/foo_bar/-/foo_bar-1.0.0.tgz".to_owned(), under_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let write_project = |dir: &std::path::Path| {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}\n", registry.url("")),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{
  "name": "bin-conflict-parity",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "foo-bar": "1.0.0",
    "foo_bar": "1.0.0"
  }
}
"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "bin-conflict-parity",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "bin-conflict-parity",
                    "version": "1.0.0",
                    "dependencies": {
                        "foo-bar": "1.0.0",
                        "foo_bar": "1.0.0"
                    }
                },
                "node_modules/foo_bar": {
                    "version": "1.0.0",
                    "resolved": registry.url("/foo_bar/-/foo_bar-1.0.0.tgz"),
                    "integrity": under_int.to_sri(),
                    "bin": { "tool": "cli.js" }
                },
                "node_modules/foo-bar": {
                    "version": "1.0.0",
                    "resolved": registry.url("/foo-bar/-/foo-bar-1.0.0.tgz"),
                    "integrity": dash_int.to_sri(),
                    "bin": { "tool": "cli.js" }
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    write_project(dir_a.path());
    write_project(dir_b.path());

    let npm_ci = isolated_npm_cmd(dir_a.path(), scratch.path(), cache_dir.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        npm_ci.status.success(),
        "vanilla `npm ci` failed (npm {npm_ver}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&npm_ci.stdout),
        String::from_utf8_lossy(&npm_ci.stderr)
    );

    let active_rt = detect_active_npm_runtime();
    let rt_refs = active_rt.as_ref().map(|(n, d)| (n.as_path(), d.as_path()));
    let major_str = npm_major.to_string();
    let fp_out = run_fast_path_cli(
        dir_b.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        rt_refs,
        &[
            "--npm-major",
            &major_str,
            "--command",
            "ci",
            "--",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
        false,
    );
    assert!(
        fp_out.status.success(),
        "fast-path failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fp_out.stdout),
        String::from_utf8_lossy(&fp_out.stderr)
    );
    let fp_json = parse_single_json_stdout(&fp_out);
    assert_eq!(fp_json["status"], "done", "got: {fp_json}");

    assert_eq!(
        fs::read_link(dir_a.path().join("node_modules/.bin/tool")).unwrap(),
        PathBuf::from("../foo_bar/cli.js"),
        "npm {npm_ver} should link foo_bar before foo-bar"
    );
    assert_eq!(
        fs::read_link(dir_b.path().join("node_modules/.bin/tool")).unwrap(),
        PathBuf::from("../foo_bar/cli.js"),
        "Fast-Path should link foo_bar before foo-bar"
    );

    let tree_a = snapshot_tree(&dir_a.path().join("node_modules"));
    let tree_b = snapshot_tree(&dir_b.path().join("node_modules"));
    assert_trees_match_npm(&tree_a, &tree_b, npm_major < 11);
}

#[test]
fn workspace_named_node_modules_prefix_stages_nested_dependency() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0","license":"MIT","bin":{"lp":"bin/lp.js"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '2.0.0';\n", 0o644),
        (
            "bin/lp.js",
            b"#!/usr/bin/env node\nconsole.log('lp2');\n",
            0o755,
        ),
    ]);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);

    fs::create_dir_all(project.path().join("node_modules-tools/pkg-b")).unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{
  "name": "nm-prefix-root",
  "version": "1.0.0",
  "private": true,
  "workspaces": ["node_modules-tools/*"],
  "dependencies": {
    "left-pad": "^1.3.0"
  }
}
"#,
    )
    .unwrap();
    fs::write(
        project.path().join("node_modules-tools/pkg-b/package.json"),
        r#"{
  "name": "@demo/pkg-b",
  "version": "1.0.0",
  "dependencies": {
    "left-pad": "^2.0.0"
  }
}
"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "nm-prefix-root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "nm-prefix-root",
                "version": "1.0.0",
                "workspaces": ["node_modules-tools/*"],
                "dependencies": { "left-pad": "^1.3.0" }
            },
            "node_modules/@demo/pkg-b": {
                "resolved": "node_modules-tools/pkg-b",
                "link": true
            },
            "node_modules/left-pad": {
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": lp1_int.to_sri(),
                "license": "MIT"
            },
            "node_modules-tools/pkg-b": {
                "name": "@demo/pkg-b",
                "version": "1.0.0",
                "dependencies": { "left-pad": "^2.0.0" }
            },
            "node_modules-tools/pkg-b/node_modules/left-pad": {
                "version": "2.0.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                "integrity": lp2_int.to_sri(),
                "license": "MIT",
                "bin": { "lp": "bin/lp.js" }
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert!(
        out.status.success(),
        "fast-path ci failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done", "got: {json}");
    assert_eq!(json["added"], 3);

    // The nested dependency under `node_modules-tools/pkg-b/node_modules/left-pad` must be intact!
    assert_eq!(
        fs::read_to_string(
            project
                .path()
                .join("node_modules-tools/pkg-b/node_modules/left-pad/index.js")
        )
        .unwrap(),
        "module.exports = () => '2.0.0';\n"
    );
    assert_eq!(
        fs::read_link(
            project
                .path()
                .join("node_modules-tools/pkg-b/node_modules/.bin/lp")
        )
        .unwrap(),
        PathBuf::from("../left-pad/bin/lp.js")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/@demo/pkg-b")).unwrap(),
        PathBuf::from("../../node_modules-tools/pkg-b")
    );

    // Follow-up `install` must detect the tree as up-to-date (`noop`).
    let noop_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--no-audit"],
        false,
    );
    assert!(noop_out.status.success());
    assert_eq!(parse_single_json_stdout(&noop_out)["status"], "noop");

    if npm_version().is_some() {
        let ls_out = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["ls", "--all"])
            .output()
            .unwrap();
        assert!(
            ls_out.status.success(),
            "npm ls --all failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&ls_out.stdout),
            String::from_utf8_lossy(&ls_out.stderr)
        );
    } else if require_npm_parity() {
        panic!("`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1");
    }
}

/// Injects a failure after all workspace swaps have completed (when swapping root `node_modules`)
/// and verifies every workspace tree and root `node_modules` rolls back to its exact prior state.
#[test]
fn publication_failure_after_workspace_swaps_rolls_back_all_trees() {
    use std::{
        io,
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
    };

    use npm_reflink_core::fast_path::{PackageMaterializer, SwapHandle};

    struct FailOnRootSwap {
        inner: Materializer,
        root_nm: PathBuf,
        workspace_swapped: AtomicBool,
    }

    impl PackageMaterializer for FailOnRootSwap {
        fn materialize_package(&self, src: &Path, dst: &Path, mutable: bool) -> io::Result<()> {
            self.inner.materialize_package(src, dst, mutable)
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            self.inner.create_staging(target)
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            self.inner.acquire_project_lock(root_target)
        }

        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            preserve_dot_entries: bool,
            touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            if target == self.root_nm {
                assert!(
                    self.workspace_swapped.load(Ordering::SeqCst),
                    "workspace swap must have completed before root swap failure is injected"
                );
                return Err(io::Error::other("injected failure after workspace swaps"));
            }
            let handle = self.inner.stage_swap(
                staging,
                target,
                preserve_dot_entries,
                touch_after_preserve,
            )?;
            self.workspace_swapped.store(true, Ordering::SeqCst);
            Ok(handle)
        }

        fn stage_remove(
            &self,
            target: &Path,
            preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            self.inner.stage_remove(target, preserve_dot_entries)
        }

        fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.commit_swap(handle)
        }

        fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.rollback_swap(handle)
        }

        fn abort_staging(&self, staging: &Path) -> io::Result<()> {
            self.inner.abort_staging(staging)
        }

        fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
            self.inner.sweep_stale_siblings(target)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v1';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v2';\n", 0o644),
    ]);
    let (lp3_tgz, lp3_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"3.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'v3';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);
    write_cacache_blob(cache_dir.path(), &lp3_int, &lp3_tgz);

    fs::create_dir_all(project.path().join("packages/pkg-a")).unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"atomic-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"left-pad":"^1.3.0"}}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{"name":"@demo/pkg-a","version":"1.0.0","dependencies":{"left-pad":"^2.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"^2.0.0"}}"#,
    )
    .unwrap();

    let write_lock = |pkg_a_has_nested: bool,
                      pkg_b_ver: &str,
                      pkg_b_int: &npm_reflink_core::store::Integrity| {
        let mut pkgs = serde_json::Map::new();
        pkgs.insert(
            "".to_owned(),
            serde_json::json!({
                "name": "atomic-root",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "left-pad": "^1.3.0" }
            }),
        );
        pkgs.insert(
            "node_modules/@demo/pkg-a".to_owned(),
            serde_json::json!({ "resolved": "packages/pkg-a", "link": true }),
        );
        pkgs.insert(
            "node_modules/@demo/pkg-b".to_owned(),
            serde_json::json!({ "resolved": "packages/pkg-b", "link": true }),
        );
        pkgs.insert(
            "node_modules/left-pad".to_owned(),
            serde_json::json!({
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": lp1_int.to_sri()
            }),
        );
        pkgs.insert(
            "packages/pkg-a".to_owned(),
            serde_json::json!({
                "name": "@demo/pkg-a",
                "version": "1.0.0",
                "dependencies": if pkg_a_has_nested {
                    serde_json::json!({ "left-pad": "^2.0.0" })
                } else {
                    serde_json::json!({})
                }
            }),
        );
        if pkg_a_has_nested {
            pkgs.insert(
                "packages/pkg-a/node_modules/left-pad".to_owned(),
                serde_json::json!({
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }),
            );
        }
        pkgs.insert(
            "packages/pkg-b".to_owned(),
            serde_json::json!({
                "name": "@demo/pkg-b",
                "version": "1.0.0",
                "dependencies": { "left-pad": format!("^{pkg_b_ver}") }
            }),
        );
        pkgs.insert(
            "packages/pkg-b/node_modules/left-pad".to_owned(),
            serde_json::json!({
                "version": pkg_b_ver,
                "resolved": format!("https://registry.npmjs.org/left-pad/-/left-pad-{pkg_b_ver}.tgz"),
                "integrity": pkg_b_int.to_sri()
            }),
        );
        let lock = serde_json::json!({
            "name": "atomic-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": pkgs
        });
        fs::write(
            project.path().join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let make_opts = || FastPathOptions {
        cwd: project.path().to_path_buf(),
        npm_major: Some(11),
        command: Some("ci".to_owned()),
        npm_argv: vec!["--ignore-scripts".to_owned()],
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(scratch.path().to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: fake_install.path().join("bin/node"),
            npm_dir: fake_install.path().join("lib/node_modules/npm"),
        }),
        store_dir: Some(store_dir.path().to_path_buf()),
        cacache_dir: Some(cache_dir.path().join("_cacache")),
        fallback_on_dep_scripts: false,
        debug: false,
    };

    // 1. Install initial consistent state (Plan 1: pkg-a has v2, pkg-b has v2).
    write_lock(true, "2.0.0", &lp2_int);
    let real_mat = Materializer::new();
    let res1 = run_fast_path(&make_opts(), &real_mat).unwrap();
    assert_eq!(res1.status, FastPathStatus::Done);

    let before_root = snapshot_tree(&project.path().join("node_modules"));
    let before_ws_a = snapshot_tree(&project.path().join("packages/pkg-a/node_modules"));
    let before_ws_b = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));

    // 2. Switch lockfile to Plan 2 (pkg-a loses its nested dep, pkg-b upgrades to v3) and inject a
    //    failure right after workspace swaps (on the root swap).
    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{"name":"@demo/pkg-a","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"^3.0.0"}}"#,
    )
    .unwrap();
    write_lock(false, "3.0.0", &lp3_int);

    let failing_mat = FailOnRootSwap {
        inner: Materializer::new(),
        root_nm: project.path().join("node_modules"),
        workspace_swapped: AtomicBool::new(false),
    };
    let err = run_fast_path(&make_opts(), &failing_mat)
        .expect_err("injected failure on root swap must return Err");
    assert!(
        err.to_string().contains("injected failure"),
        "unexpected error: {err}"
    );
    assert!(failing_mat.workspace_swapped.load(Ordering::SeqCst));

    // Every single tree (root, pkg-a which was displaced for removal, and pkg-b which was swapped)
    // must be 100% back to its exact previous state!
    assert_eq!(
        snapshot_tree(&project.path().join("node_modules")),
        before_root
    );
    assert_eq!(
        snapshot_tree(&project.path().join("packages/pkg-a/node_modules")),
        before_ws_a
    );
    assert_eq!(
        snapshot_tree(&project.path().join("packages/pkg-b/node_modules")),
        before_ws_b
    );

    // No leftover staging, aside, or lock files should remain anywhere in project or workspaces.
    for dir in [
        project.path().to_path_buf(),
        project.path().join("packages/pkg-a"),
        project.path().join("packages/pkg-b"),
    ] {
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| {
                let n = e.ok()?.file_name().to_string_lossy().into_owned();
                if n.contains(".npm-reflink-") {
                    Some(n)
                } else {
                    None
                }
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover files in {}: {leftovers:?}",
            dir.display()
        );
    }
}

/// Two overlapping Fast-Path runs with different plans (different root package AND different
/// workspace nested dependency) must serialize publication and always end in one consistent plan.
#[test]
fn overlapping_runs_with_different_plans_end_in_one_consistent_plan() {
    use std::{
        io,
        path::Path,
        sync::{Arc, Barrier, mpsc},
        thread,
    };

    use npm_reflink_core::fast_path::{PackageMaterializer, SwapHandle};

    struct SynchronizedMaterializer {
        inner: Materializer,
        root_nm: PathBuf,
        /// Fires once when `create_staging` is called for root `node_modules` (after plan parsing).
        on_staged: Option<mpsc::Sender<()>>,
        /// Both runs meet here right before acquiring the project lock so they overlap maximally.
        before_lock: Arc<Barrier>,
        /// Sleep briefly after workspace swap to maximize interleaving pressure if locking broke.
        pause_after_ws_swap: Duration,
    }

    impl PackageMaterializer for SynchronizedMaterializer {
        fn materialize_package(&self, src: &Path, dst: &Path, mutable: bool) -> io::Result<()> {
            self.inner.materialize_package(src, dst, mutable)
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            let staged = self.inner.create_staging(target)?;
            if target == self.root_nm
                && let Some(tx) = &self.on_staged
            {
                let _ = tx.send(());
            }
            Ok(staged)
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            self.before_lock.wait();
            self.inner.acquire_project_lock(root_target)
        }

        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            preserve_dot_entries: bool,
            touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            let handle = self.inner.stage_swap(
                staging,
                target,
                preserve_dot_entries,
                touch_after_preserve,
            )?;
            if target != self.root_nm && !self.pause_after_ws_swap.is_zero() {
                thread::sleep(self.pause_after_ws_swap);
            }
            Ok(handle)
        }

        fn stage_remove(
            &self,
            target: &Path,
            preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            let handle = self.inner.stage_remove(target, preserve_dot_entries)?;
            if target != self.root_nm && !self.pause_after_ws_swap.is_zero() {
                thread::sleep(self.pause_after_ws_swap);
            }
            Ok(handle)
        }

        fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.commit_swap(handle)
        }

        fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.rollback_swap(handle)
        }

        fn abort_staging(&self, staging: &Path) -> io::Result<()> {
            self.inner.abort_staging(staging)
        }

        fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
            self.inner.sweep_stale_siblings(target)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'alpha';\n", 0o644),
    ]);
    let (beta_tgz, beta_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"beta","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'beta';\n", 0o644),
    ]);
    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '2.0.0';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &alpha_int, &alpha_tgz);
    write_cacache_blob(cache_dir.path(), &beta_int, &beta_tgz);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);

    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();

    let write_plan_a = || {
        fs::write(
            project.path().join("package.json"),
            r#"{"name":"race-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"alpha":"1.0.0"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("packages/pkg-b/package.json"),
            r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"1.3.0"}}"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "race-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "race-root",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "alpha": "1.0.0" }
                },
                "node_modules/@demo/pkg-b": { "resolved": "packages/pkg-b", "link": true },
                "node_modules/alpha": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/alpha/-/alpha-1.0.0.tgz",
                    "integrity": alpha_int.to_sri()
                },
                "packages/pkg-b": {
                    "name": "@demo/pkg-b",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "1.3.0" }
                },
                "packages/pkg-b/node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": lp1_int.to_sri()
                }
            }
        });
        fs::write(
            project.path().join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let write_plan_b = || {
        fs::write(
            project.path().join("package.json"),
            r#"{"name":"race-root","version":"1.0.0","private":true,"workspaces":["packages/*"],"dependencies":{"beta":"1.0.0"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("packages/pkg-b/package.json"),
            r#"{"name":"@demo/pkg-b","version":"1.0.0","dependencies":{"left-pad":"2.0.0"}}"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "race-root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "race-root",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "beta": "1.0.0" }
                },
                "node_modules/@demo/pkg-b": { "resolved": "packages/pkg-b", "link": true },
                "node_modules/beta": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/beta/-/beta-1.0.0.tgz",
                    "integrity": beta_int.to_sri()
                },
                "packages/pkg-b": {
                    "name": "@demo/pkg-b",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "2.0.0" }
                },
                "packages/pkg-b/node_modules/left-pad": {
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }
            }
        });
        fs::write(
            project.path().join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let make_opts = || FastPathOptions {
        cwd: project.path().to_path_buf(),
        npm_major: Some(11),
        command: Some("ci".to_owned()),
        npm_argv: vec!["--ignore-scripts".to_owned()],
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(scratch.path().to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: fake_install.path().join("bin/node"),
            npm_dir: fake_install.path().join("lib/node_modules/npm"),
        }),
        store_dir: Some(store_dir.path().to_path_buf()),
        cacache_dir: Some(cache_dir.path().join("_cacache")),
        fallback_on_dep_scripts: false,
        debug: false,
    };

    for _round in 0..4 {
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        write_plan_a();
        let opts_a = make_opts();
        let mat_a = SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: Some(tx),
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        };
        let handle_a = thread::spawn(move || run_fast_path(&opts_a, &mat_a).unwrap());

        // Wait until Run A has parsed Plan A and begun staging before mutating project files to Plan B.
        rx.recv().unwrap();

        write_plan_b();
        let opts_b = make_opts();
        let mat_b = SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: None,
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        };
        let handle_b = thread::spawn(move || run_fast_path(&opts_b, &mat_b).unwrap());

        assert_eq!(handle_a.join().unwrap().status, FastPathStatus::Done);
        assert_eq!(handle_b.join().unwrap().status, FastPathStatus::Done);

        // Final state must match EITHER Plan A completely OR Plan B completely (never mixed!).
        let has_alpha = project.path().join("node_modules/alpha").is_dir();
        let has_beta = project.path().join("node_modules/beta").is_dir();
        assert_ne!(
            has_alpha, has_beta,
            "root node_modules must contain exactly one of alpha or beta"
        );
        let ws_lp = fs::read_to_string(
            project
                .path()
                .join("packages/pkg-b/node_modules/left-pad/index.js"),
        )
        .unwrap();
        let hidden: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(project.path().join("node_modules/.package-lock.json")).unwrap(),
        )
        .unwrap();
        let hidden_pkgs = hidden["packages"].as_object().unwrap();

        if has_alpha {
            assert_eq!(
                ws_lp, "module.exports = '1.3.0';\n",
                "mixed Plan A root with Plan B workspace!"
            );
            assert!(hidden_pkgs.contains_key("node_modules/alpha"));
            assert!(!hidden_pkgs.contains_key("node_modules/beta"));
            assert_eq!(
                hidden_pkgs["packages/pkg-b/node_modules/left-pad"]["version"],
                "1.3.0"
            );
        } else {
            assert_eq!(
                ws_lp, "module.exports = '2.0.0';\n",
                "mixed Plan B root with Plan A workspace!"
            );
            assert!(hidden_pkgs.contains_key("node_modules/beta"));
            assert!(!hidden_pkgs.contains_key("node_modules/alpha"));
            assert_eq!(
                hidden_pkgs["packages/pkg-b/node_modules/left-pad"]["version"],
                "2.0.0"
            );
        }
    }
}

/// Regression test for Pullfrog review finding 1: when an existing install has an unchanged
/// dependency with script-generated build output (`generated.js`) and an extraneous package to
/// prune, `npm install --ignore-scripts` prunes the extra package while keeping `generated.js`.
/// Fast-Path `install` must return `fallback` (`existing-tree`) before touching anything.
#[test]
fn install_on_existing_tree_with_extraneous_package_falls_back_preserving_build_output() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder-dep","version":"1.0.0","scripts":{"install":"node -e \"require('fs').writeFileSync('generated.js','built')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = require('./generated.js');\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &builder_int, &builder_tgz);

    fs::write(
        project.path().join("package.json"),
        r#"{
  "name": "preserve-build-output",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "builder-dep": "1.0.0"
  }
}
"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "preserve-build-output",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "preserve-build-output",
                "version": "1.0.0",
                "dependencies": { "builder-dep": "1.0.0" }
            },
            "node_modules/builder-dep": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/builder-dep/-/builder-dep-1.0.0.tgz",
                "integrity": builder_int.to_sri(),
                "hasInstallScript": true
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    // 1. Fresh `install` succeeds on the empty project.
    let init_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--no-audit"],
        false,
    );
    assert!(init_out.status.success());
    let init_json = parse_single_json_stdout(&init_out);
    assert_eq!(init_json["status"], "done");
    assert_eq!(
        init_json["scripts"],
        serde_json::json!(["node_modules/builder-dep"])
    );

    // 2. Simulate the dependency's install script creating `generated.js`, then plant an
    //    extraneous package `node_modules/extra-pkg` that causes the no-op check to fail.
    let generated = project.path().join("node_modules/builder-dep/generated.js");
    fs::write(&generated, "module.exports = 'compiled-artifact';\n").unwrap();
    fs::create_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::write(
        project.path().join("node_modules/extra-pkg/package.json"),
        r#"{"name":"extra-pkg","version":"1.0.0"}"#,
    )
    .unwrap();

    // 3. Fast-Path `install --ignore-scripts` must return `fallback` (`existing-tree`) without
    //    touching `generated.js` or mutating the tree.
    let fp_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(fp_out.status.success());
    let fp_json = parse_single_json_stdout(&fp_out);
    assert_eq!(fp_json["status"], "fallback", "got: {fp_json}");
    assert_eq!(fp_json["reason"], "existing-tree");
    assert_eq!(fp_json["added"], 0);
    assert_eq!(fp_json["scripts"], serde_json::json!([]));
    assert_eq!(
        fs::read_to_string(&generated).unwrap(),
        "module.exports = 'compiled-artifact';\n",
        "Fast-Path fallback must leave unchanged dependency build output intact"
    );
    assert!(
        project.path().join("node_modules/extra-pkg").exists(),
        "Fast-Path fallback must not mutate node_modules"
    );

    // 4. Confirm vanilla `npm install --offline --ignore-scripts` prunes `extra-pkg` while keeping
    //    `generated.js` intact.
    if npm_version().is_some() {
        let npm_out = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["install", "--offline", "--ignore-scripts"])
            .output()
            .unwrap();
        assert!(
            npm_out.status.success(),
            "vanilla `npm install` failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&npm_out.stdout),
            String::from_utf8_lossy(&npm_out.stderr)
        );
        assert!(
            !project.path().join("node_modules/extra-pkg").exists(),
            "npm install should prune extraneous package"
        );
        assert_eq!(
            fs::read_to_string(&generated).unwrap(),
            "module.exports = 'compiled-artifact';\n",
            "npm install --ignore-scripts keeps build output of unchanged dependency"
        );
    } else if require_npm_parity() {
        panic!("`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1");
    }
}

/// Regression test: an `install` that sees an empty tree before staging must revalidate under the
/// project lock. Here a second `install` publishes the tree and the dependency's install script
/// writes `generated.js` while the first run is between staging and taking the lock. The first run
/// must then leave the live tree alone (no-op or `existing-tree` fallback) and clean up its staging.
#[test]
fn install_revalidates_tree_published_while_staging() {
    use std::{io, path::Path, sync::Mutex};

    use npm_reflink_core::fast_path::{PackageMaterializer, SwapHandle};

    type Hook = Box<dyn FnOnce() + Send>;

    /// Runs `before_lock` once, right before delegating `acquire_project_lock`.
    struct BeforeLockMaterializer {
        inner: Materializer,
        before_lock: Mutex<Option<Hook>>,
    }

    impl PackageMaterializer for BeforeLockMaterializer {
        fn materialize_package(&self, src: &Path, dst: &Path, mutable: bool) -> io::Result<()> {
            self.inner.materialize_package(src, dst, mutable)
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            self.inner.create_staging(target)
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            let hook = self.before_lock.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            self.inner.acquire_project_lock(root_target)
        }

        fn stage_swap(
            &self,
            staging: &Path,
            target: &Path,
            preserve_dot_entries: bool,
            touch_after_preserve: Option<&str>,
        ) -> io::Result<SwapHandle> {
            self.inner
                .stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
        }

        fn stage_remove(
            &self,
            target: &Path,
            preserve_dot_entries: bool,
        ) -> io::Result<Option<SwapHandle>> {
            self.inner.stage_remove(target, preserve_dot_entries)
        }

        fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.commit_swap(handle)
        }

        fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
            self.inner.rollback_swap(handle)
        }

        fn abort_staging(&self, staging: &Path) -> io::Result<()> {
            self.inner.abort_staging(staging)
        }

        fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
            self.inner.sweep_stale_siblings(target)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder-dep","version":"1.0.0","scripts":{"install":"node build.js"}}"#,
            0o644,
        ),
        (
            "index.js",
            b"module.exports = require('./generated.js');\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache_dir.path(), &builder_int, &builder_tgz);

    fs::write(
        project.path().join("package.json"),
        r#"{"name":"revalidate-under-lock","version":"1.0.0","private":true,"dependencies":{"builder-dep":"1.0.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "revalidate-under-lock",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "revalidate-under-lock",
                "version": "1.0.0",
                "dependencies": { "builder-dep": "1.0.0" }
            },
            "node_modules/builder-dep": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/builder-dep/-/builder-dep-1.0.0.tgz",
                "integrity": builder_int.to_sri(),
                "hasInstallScript": true
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let make_opts = || FastPathOptions {
        cwd: project.path().to_path_buf(),
        npm_major: Some(11),
        command: Some("install".to_owned()),
        npm_argv: vec!["--no-audit".to_owned()],
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(scratch.path().to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: fake_install.path().join("bin/node"),
            npm_dir: fake_install.path().join("lib/node_modules/npm"),
        }),
        store_dir: Some(store_dir.path().to_path_buf()),
        cacache_dir: Some(cache_dir.path().join("_cacache")),
        fallback_on_dep_scripts: false,
        debug: false,
    };

    let generated = project.path().join("node_modules/builder-dep/generated.js");
    let other_opts = make_opts();
    let other_generated = generated.clone();
    let first = BeforeLockMaterializer {
        inner: Materializer::new(),
        before_lock: Mutex::new(Some(Box::new(move || {
            // The overlapping install sees the same empty tree, publishes it, and then its
            // dependency install script writes build output.
            let other = run_fast_path(&other_opts, &Materializer::new()).unwrap();
            assert_eq!(other.status, FastPathStatus::Done);
            fs::write(&other_generated, "module.exports = 'compiled-artifact';\n").unwrap();
        }))),
    };

    let result = run_fast_path(&make_opts(), &first).unwrap();
    assert!(
        first.before_lock.lock().unwrap().is_none(),
        "the overlapping install must have run before the first run took the lock"
    );
    assert_ne!(
        result.status,
        FastPathStatus::Done,
        "the first run must not replace a tree published after its pre-staging checks"
    );
    if result.status == FastPathStatus::Fallback {
        assert_eq!(result.reason.as_deref(), Some("existing-tree"));
    } else {
        assert_eq!(result.status, FastPathStatus::Noop);
    }
    assert_eq!(
        fs::read_to_string(&generated).unwrap(),
        "module.exports = 'compiled-artifact';\n",
        "the first run must keep build output written by the overlapping install"
    );

    let leftovers: Vec<String> = fs::read_dir(project.path())
        .unwrap()
        .filter_map(|e| {
            let n = e.ok()?.file_name().to_string_lossy().into_owned();
            n.contains(".npm-reflink-").then_some(n)
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "leftover staging or lock files: {leftovers:?}"
    );
}

/// Release-mode benchmark for Fast-Path fresh-worktree install and no-op `install` on TypeScript.
///
/// Run with:
/// `cargo test --release -p npm-reflink-cli --test fast_path_cli bench_typescript_fast_path -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_typescript_fast_path() {
    let warm_dir = typescript_copy_without_overrides();
    let scratch = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    // Warm isolated `_cacache` via vanilla `npm ci`.
    let npm_ci = isolated_npm_cmd(warm_dir.path(), scratch.path(), cache_dir.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        npm_ci.status.success(),
        "warmup npm ci failed: {}",
        String::from_utf8_lossy(&npm_ci.stderr)
    );

    let active_rt = detect_active_npm_runtime();
    let rt_refs = active_rt.as_ref().map(|(n, d)| (n.as_path(), d.as_path()));

    // Warm the Package Store once via a first Fast-Path run.
    let warmup_worktree = typescript_copy_without_overrides();
    let out = run_fast_path_cli(
        warmup_worktree.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        rt_refs,
        &["--command", "ci", "--", "--ignore-scripts", "--no-audit"],
        true,
    );
    assert!(out.status.success());
    assert_eq!(parse_single_json_stdout(&out)["status"], "done");
    eprintln!("warmup stderr: {}", String::from_utf8_lossy(&out.stderr));

    // Measure fresh-worktree Fast-Path installs (warm Package Store, fresh directory, full CLI).
    let mut fresh_ms = Vec::new();
    for _ in 0..5 {
        let wt = typescript_copy_without_overrides();
        let t0 = Instant::now();
        let out = run_fast_path_cli(
            wt.path(),
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            rt_refs,
            &["--command", "ci", "--", "--ignore-scripts", "--no-audit"],
            false,
        );
        let dt = t0.elapsed();
        assert!(out.status.success());
        let json = parse_single_json_stdout(&out);
        assert_eq!(json["status"], "done");
        fresh_ms.push(dt.as_secs_f64() * 1000.0);
    }
    fresh_ms.sort_by(f64::total_cmp);

    // Measure no-op `install` (full CLI subprocess AND in-process library call).
    let mut noop_cli_ms = Vec::new();
    for _ in 0..10 {
        let t0 = Instant::now();
        let out = run_fast_path_cli(
            warmup_worktree.path(),
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            rt_refs,
            &[
                "--command",
                "install",
                "--",
                "--ignore-scripts",
                "--no-audit",
            ],
            false,
        );
        let dt = t0.elapsed();
        assert!(out.status.success());
        let json = parse_single_json_stdout(&out);
        assert_eq!(json["status"], "noop");
        noop_cli_ms.push(dt.as_secs_f64() * 1000.0);
    }
    noop_cli_ms.sort_by(f64::total_cmp);

    let fake_install = TempDir::new().unwrap();
    let opts = FastPathOptions {
        cwd: warmup_worktree.path().to_path_buf(),
        npm_major: Some(11),
        command: Some("install".to_owned()),
        npm_argv: vec!["--ignore-scripts".to_owned(), "--no-audit".to_owned()],
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(scratch.path().to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: fake_install.path().join("bin/node"),
            npm_dir: fake_install.path().join("lib/node_modules/npm"),
        }),
        store_dir: Some(store_dir.path().to_path_buf()),
        cacache_dir: Some(cache_dir.path().join("_cacache")),
        fallback_on_dep_scripts: false,
        debug: false,
    };
    let materializer = Materializer::new();
    let mut noop_lib_ms = Vec::new();
    for _ in 0..10 {
        let t0 = Instant::now();
        let res = run_fast_path(&opts, &materializer).unwrap();
        let dt = t0.elapsed();
        assert_eq!(res.status, FastPathStatus::Noop);
        noop_lib_ms.push(dt.as_secs_f64() * 1000.0);
    }
    noop_lib_ms.sort_by(f64::total_cmp);

    eprintln!(
        "TypeScript fresh-worktree fast-path (CLI, n=5): min={:.2}ms median={:.2}ms max={:.2}ms",
        fresh_ms[0],
        fresh_ms[fresh_ms.len() / 2],
        fresh_ms[fresh_ms.len() - 1]
    );
    eprintln!(
        "TypeScript noop install (CLI, n=10): min={:.2}ms median={:.2}ms max={:.2}ms",
        noop_cli_ms[0],
        noop_cli_ms[noop_cli_ms.len() / 2],
        noop_cli_ms[noop_cli_ms.len() - 1]
    );
    eprintln!(
        "TypeScript noop install (lib, n=10): min={:.2}ms median={:.2}ms max={:.2}ms",
        noop_lib_ms[0],
        noop_lib_ms[noop_lib_ms.len() / 2],
        noop_lib_ms[noop_lib_ms.len() - 1]
    );
}
