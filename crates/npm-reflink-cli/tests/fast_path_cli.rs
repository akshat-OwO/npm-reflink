use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime},
};

use npm_reflink_core::{
    eligibility::{NpmRuntime, Platform},
    fast_path::{FastPathOptions, FastPathStatus, PackageMaterializer, SwapHandle, run_fast_path},
    store::{Store, StoreEntry},
    umask::Umask,
};
use npm_reflink_fs::Materializer;
use tempfile::TempDir;

#[cfg(test)]
mod common;

use common::*;

/// The test half of a [`Hooked`] [`Materializer`]: every method left at its default delegates to
/// [`Hooks::inner`], so a test overrides only the step it intercepts.
#[cfg(test)]
trait Hooks: Send + Sync {
    fn inner(&self) -> &Materializer;

    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        self.inner()
            .materialize_package(entry, dst, mutable, npm_umask)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        self.inner().create_staging(target)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        self.inner().acquire_project_lock(root_target)
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        self.inner()
            .stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        self.inner().stage_remove(target, preserve_dot_entries)
    }

    fn directory_entry_workers(&self, _dir: &Path) -> usize {
        1
    }
}

/// A [`PackageMaterializer`] that runs the real [`Materializer`] through a test's [`Hooks`].
#[cfg(test)]
struct Hooked<H>(H);

#[cfg(test)]
impl<H> std::ops::Deref for Hooked<H> {
    type Target = H;

    fn deref(&self) -> &H {
        &self.0
    }
}

#[cfg(test)]
impl<H: Hooks> PackageMaterializer for Hooked<H> {
    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        self.0.materialize_package(entry, dst, mutable, npm_umask)
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PackageMaterializer::copy_for_ingestion(self.0.inner(), src, dst)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        self.0.create_staging(target)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        self.0.acquire_project_lock(root_target)
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        self.0
            .stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        self.0.stage_remove(target, preserve_dot_entries)
    }

    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
        self.0.inner().commit_swap(handle)
    }

    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
        self.0.inner().rollback_swap(handle)
    }

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        self.0.inner().abort_staging(staging)
    }

    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
        self.0.inner().sweep_stale_siblings(target)
    }

    fn umask(&self) -> Umask {
        self.0.inner().umask()
    }

    fn directory_entry_workers(&self, dir: &Path) -> usize {
        self.0.directory_entry_workers(dir)
    }
}

/// Library options for a Fast-Path run of `argv[0]` (`ci` or `install`) with `argv[1..]` against
/// a fake npm runtime under `install`, with every other field at its default.
#[cfg(test)]
fn test_fast_path_opts(
    cwd: &Path,
    home: &Path,
    install: &Path,
    store: &Path,
    cache: &Path,
    argv: &[&str],
) -> FastPathOptions {
    FastPathOptions {
        cwd: cwd.to_path_buf(),
        npm_major: Some(11),
        command: Some(argv[0].to_owned()),
        npm_argv: argv[1..].iter().map(|a| (*a).to_owned()).collect(),
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(home.to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: install.join("bin/node"),
            npm_dir: install.join("lib/node_modules/npm"),
            node_version: Some("v22.0.0".to_owned()),
        }),
        store_dir: Some(store.to_path_buf()),
        cacache_dir: Some(cache.join("_cacache")),
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
    }
}

/// Staging, aside and lock siblings (`node_modules.npm-reflink-*`) left directly in `dir`.
#[cfg(test)]
fn staged_siblings(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".npm-reflink-"))
        .collect()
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

    // 2. TypeScript with a root override its lockfile predates -> fallback with exit 0.
    let stale = typescript_copy();
    let pkg = stale.path().join("package.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pkg).unwrap()).unwrap();
    manifest["overrides"] = serde_json::json!({ "has-flag": "3.0.0" });
    fs::write(&pkg, manifest.to_string()).unwrap();
    let out = run_fast_path_cli(
        stale.path(),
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

    // 4. The same with `--prefetch` (the hook's first run) -> `prefetch`, listing every registry
    //    package once, with nothing written to the project or the store.
    let project = fixtures_dir().join("workspace-monorepo");
    let out = run_fast_path_cli(
        &project,
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &[
            "--command",
            "ci",
            "--os",
            "darwin",
            "--cpu",
            "arm64",
            "--prefetch",
        ],
        true,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "prefetch", "{json}");
    assert!(json["reason"].is_null());
    let requests = json["prefetch"].as_array().unwrap();
    assert!(!requests.is_empty());
    let mut integrities: Vec<&str> = requests
        .iter()
        .map(|r| r["integrity"].as_str().unwrap())
        .collect();
    let count = integrities.len();
    integrities.sort_unstable();
    integrities.dedup();
    assert_eq!(
        integrities.len(),
        count,
        "one request per integrity: {json}"
    );
    for request in requests {
        assert!(
            request["integrity"]
                .as_str()
                .unwrap()
                .starts_with("sha512-")
        );
        assert!(
            request["resolved"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );
        assert!(
            request["location"]
                .as_str()
                .unwrap()
                .contains("node_modules/")
        );
        assert!(!request["name"].as_str().unwrap().is_empty());
    }
    assert!(!project.join("node_modules").exists());
    assert!(
        !store.path().join("v2/packages").exists()
            || fs::read_dir(store.path().join("v2/packages"))
                .unwrap()
                .next()
                .is_none()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=prefetch"),
        "{stderr}"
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
    assert_ok(&out, "fast-path failed");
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
        assert_eq!(
            ws_bin_mode,
            inherited_umask().exec_mode(),
            "workspace bin must be chmod +x"
        );
    }

    // Verify Store Entry LRU touch updates mtime on subsequent install.
    let store = Store::new(store_dir.path());
    let entry_path = store.lookup(&lp1_int).unwrap().path().to_path_buf();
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
    // Build output an install script wrote must survive the fallback.
    let generated = project
        .path()
        .join("node_modules/native-addon/generated.js");
    fs::write(&generated, "built").unwrap();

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
    assert_eq!(fs::read_to_string(&generated).unwrap(), "built");

    // A missing `.bin` link must invalidate `noop`. Which path repairs it depends on the mtimes:
    // npm (`shrinkwrap.js` `assertNoNewer`) trusts the Hidden Lockfile only while no folder is
    // more than 10 ms newer than it, and the in-place update does the same. These edits land
    // 10-20 ms after the install wrote the Hidden Lockfile, so the test sets the mtimes for
    // each case instead of leaving the outcome to how fast the runner is.
    fs::remove_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::remove_dir_all(project.path().join("packages/pkg-a/node_modules")).unwrap();
    fs::remove_file(project.path().join("node_modules/.bin/shared-tool")).unwrap();
    let hidden_lockfile = project.path().join("node_modules/.package-lock.json");
    let set_hidden_mtime = |mtime: SystemTime| {
        fs::File::options()
            .write(true)
            .open(&hidden_lockfile)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    };

    // Folders edited after the install: npm reads the tree from disk, so the Fast-Path falls
    // back before it changes anything.
    set_hidden_mtime(SystemTime::now() - Duration::from_secs(60));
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
    assert!(
        !project
            .path()
            .join("node_modules/.bin/shared-tool")
            .exists(),
        "the fallback must leave node_modules unchanged"
    );

    // No folder newer than the Hidden Lockfile, as when only the `.bin` link is deleted: npm
    // trusts the Hidden Lockfile and changes only `shared-tool`, whose bin is missing
    // (`diff.js` `getAction`). The Fast-Path updates it in place, and the next install is a
    // no-op.
    set_hidden_mtime(SystemTime::now());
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
    assert_eq!(repair_res["status"], "done");
    assert_eq!(repair_res["added"], 0);
    assert_eq!(repair_res["changed"], 1);
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/shared-tool")).unwrap(),
        PathBuf::from("../shared-tool/bin/shared-tool.js")
    );
    let noop_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(noop_out.status.success());
    assert_eq!(parse_single_json_stdout(&noop_out)["status"], "noop");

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
        assert_ok(&ls_out, "npm ls --all failed on workspace monorepo");

        let before_root = snapshot_tree(&project.path().join("node_modules"));
        let before_ws = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));

        let up_to_date = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["install", "--offline", "--ignore-scripts"])
            .output()
            .unwrap();
        assert_ok(&up_to_date, "npm install failed");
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

/// Injects a failure after all workspace swaps have completed (when swapping root `node_modules`)
/// and verifies every workspace tree and root `node_modules` rolls back to its exact prior state.
#[test]
fn publication_failure_after_workspace_swaps_rolls_back_all_trees() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailOnRootSwap {
        inner: Materializer,
        root_nm: PathBuf,
        workspace_swapped: AtomicBool,
    }

    impl Hooks for FailOnRootSwap {
        fn inner(&self) -> &Materializer {
            &self.inner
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

    let make_opts = || {
        test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--ignore-scripts"],
        )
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

    let failing_mat = Hooked(FailOnRootSwap {
        inner: Materializer::new(),
        root_nm: project.path().join("node_modules"),
        workspace_swapped: AtomicBool::new(false),
    });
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
        let leftovers = staged_siblings(&dir);
        assert!(leftovers.is_empty(), "leftovers in {dir:?}: {leftovers:?}");
    }
}

/// A fresh tree whose workspace links fail while up to 4 threads create them leaves nothing
/// behind: the error names the first taken link in plan order, and the real staging cleanup
/// removes the staged tree after every worker has stopped.
#[test]
fn failed_parallel_links_leave_no_staged_tree() {
    use std::sync::Mutex;

    /// The real [`Materializer`], with 4 threads for directory entries on every filesystem and
    /// the paths of the links `@ws/w10` and `@ws/w50` taken in each staging directory it creates.
    struct TakenLinks {
        inner: Materializer,
        staged: Mutex<Vec<PathBuf>>,
    }

    impl Hooks for TakenLinks {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            let staged = self.inner.create_staging(target)?;
            fs::create_dir(staged.join("@ws"))?;
            fs::write(staged.join("@ws/w10"), "")?;
            fs::write(staged.join("@ws/w50"), "")?;
            self.staged.lock().unwrap().push(staged.clone());
            Ok(staged)
        }

        fn directory_entry_workers(&self, _dir: &Path) -> usize {
            4
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    // 70 workspace links at one depth, past the count where parallel creation starts.
    let root = serde_json::json!({
        "name": "many-workspaces",
        "version": "1.0.0",
        "private": true,
        "workspaces": ["packages/*"]
    });
    fs::write(project.path().join("package.json"), root.to_string()).unwrap();
    let mut pkgs = serde_json::Map::new();
    pkgs.insert(
        String::new(),
        serde_json::json!({
            "name": "many-workspaces",
            "version": "1.0.0",
            "workspaces": ["packages/*"]
        }),
    );
    for i in 0..70 {
        let name = format!("@ws/w{i:02}");
        let rel = format!("packages/w{i:02}");
        let manifest = serde_json::json!({ "name": name, "version": "1.0.0" });
        let dir = project.path().join(&rel);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        let link = serde_json::json!({ "resolved": rel, "link": true });
        pkgs.insert(format!("node_modules/{name}"), link);
        pkgs.insert(rel, manifest);
    }
    let lock = serde_json::json!({
        "name": "many-workspaces",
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

    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["ci", "--ignore-scripts"],
    );
    let m = Hooked(TakenLinks {
        inner: Materializer::new(),
        staged: Mutex::default(),
    });
    let err = run_fast_path(&opts, &m).expect_err("a taken link path must fail the run");
    let message = err.to_string();
    assert!(
        message.contains("`symlink`") && message.contains("@ws/w10`"),
        "unexpected error: {message}"
    );
    let staged = m.0.staged.into_inner().unwrap();
    assert_eq!(staged.len(), 1, "{staged:?}");
    assert!(!staged[0].exists(), "{staged:?}");
    let nm = project.path().join("node_modules");
    assert!(fs::symlink_metadata(&nm).is_err(), "{nm:?}");
    let leftovers = staged_siblings(project.path());
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// Two overlapping Fast-Path runs with different plans (different root package AND different
/// workspace nested dependency) must serialize publication and always end in one consistent plan.
#[test]
fn overlapping_runs_with_different_plans_end_in_one_consistent_plan() {
    use std::{
        sync::{Arc, Barrier, mpsc},
        thread,
    };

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

    impl Hooks for SynchronizedMaterializer {
        fn inner(&self) -> &Materializer {
            &self.inner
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

    let make_opts = || {
        test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--ignore-scripts"],
        )
    };

    for _round in 0..4 {
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        write_plan_a();
        let opts_a = make_opts();
        let mat_a = Hooked(SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: Some(tx),
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        });
        let handle_a = thread::spawn(move || run_fast_path(&opts_a, &mat_a).unwrap());

        // Wait until Run A has parsed Plan A and begun staging before mutating project files to Plan B.
        rx.recv().unwrap();

        write_plan_b();
        let opts_b = make_opts();
        let mat_b = Hooked(SynchronizedMaterializer {
            inner: Materializer::new(),
            root_nm: project.path().join("node_modules"),
            on_staged: None,
            before_lock: Arc::clone(&barrier),
            pause_after_ws_swap: Duration::from_millis(15),
        });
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

/// Regression test: an `install` that sees an empty tree before staging must revalidate under the
/// project lock. Here a second `install` publishes the tree and the dependency's install script
/// writes `generated.js` while the first run is between staging and taking the lock. The first run
/// must then leave the live tree alone (no-op or `existing-tree` fallback) and clean up its staging.
#[test]
fn install_revalidates_tree_published_while_staging() {
    use std::sync::Mutex;

    type Hook = Box<dyn FnOnce() + Send>;

    /// Runs `before_lock` once, right before delegating `acquire_project_lock`.
    struct BeforeLockMaterializer {
        inner: Materializer,
        before_lock: Mutex<Option<Hook>>,
    }

    impl Hooks for BeforeLockMaterializer {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            let hook = self.before_lock.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            self.inner.acquire_project_lock(root_target)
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

    let make_opts = || {
        test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["install", "--no-audit"],
        )
    };

    let generated = project.path().join("node_modules/builder-dep/generated.js");
    let other_opts = make_opts();
    let other_generated = generated.clone();
    let first = Hooked(BeforeLockMaterializer {
        inner: Materializer::new(),
        before_lock: Mutex::new(Some(Box::new(move || {
            // The overlapping install sees the same empty tree, publishes it, and then its
            // dependency install script writes build output.
            let other = run_fast_path(&other_opts, &Materializer::new()).unwrap();
            assert_eq!(other.status, FastPathStatus::Done);
            fs::write(&other_generated, "module.exports = 'compiled-artifact';\n").unwrap();
        }))),
    });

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

    let leftovers = staged_siblings(project.path());
    assert!(
        leftovers.is_empty(),
        "leftover staging or lock files: {leftovers:?}"
    );
}

/// Runs `gc` from inside `materialize_package`, after a Fast-Path Install or an Extract Hook
/// request looked its Store Entry up and before it reads it, and checks that the Store Lock keeps
/// `gc` from evicting.
#[test]
fn gc_cannot_evict_entries_an_install_is_materializing() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use npm_reflink_core::maintenance::{GcOptions, MaintenanceError, collect_garbage};

    struct GcDuringMaterialize {
        inner: Materializer,
        store: Store,
        gc_attempts: AtomicUsize,
    }

    impl GcDuringMaterialize {
        fn gc(&self) -> Result<npm_reflink_core::maintenance::GcReport, MaintenanceError> {
            collect_garbage(
                &self.store,
                &GcOptions {
                    older_than: Duration::ZERO,
                    now: SystemTime::now() + Duration::from_secs(86_400),
                    dry_run: false,
                },
            )
        }
    }

    impl Hooks for GcDuringMaterialize {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn materialize_package(
            &self,
            entry: &StoreEntry,
            dst: &Path,
            mutable: bool,
            npm_umask: npm_reflink_core::umask::Umask,
        ) -> io::Result<()> {
            let err = self.gc().unwrap_err();
            assert!(matches!(err, MaintenanceError::Busy { .. }), "{err}");
            self.gc_attempts.fetch_add(1, Ordering::SeqCst);
            assert!(
                entry.path().join("index.js").is_file(),
                "gc evicted the source"
            );
            self.inner
                .materialize_package(entry, dst, mutable, npm_umask)
        }
    }

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    // The first install into a store that does not exist yet must hold the lock too.
    let store_root = store_dir.path().join("new-store");
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();

    let (tgz, integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &integrity, &tgz);
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"gc-race","version":"1.0.0","private":true,"dependencies":{"left-pad":"1.3.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "gc-race",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "gc-race",
                "version": "1.0.0",
                "dependencies": { "left-pad": "1.3.0" }
            },
            "node_modules/left-pad": {
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": integrity.to_sri()
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        &store_root,
        cache_dir.path(),
        &["ci", "--no-audit"],
    );
    let materializer = Hooked(GcDuringMaterialize {
        inner: Materializer::new(),
        store: Store::new(&store_root),
        gc_attempts: AtomicUsize::new(0),
    });

    let result = run_fast_path(&opts, &materializer).unwrap();
    assert_eq!(result.status, FastPathStatus::Done, "{:?}", result.reason);
    assert_eq!(materializer.gc_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        fs::read_to_string(project.path().join("node_modules/left-pad/index.js")).unwrap(),
        "module.exports = 1;\n"
    );

    // The Extract Hook holds the same lock while it materializes.
    let extract = npm_reflink_core::extract::ExtractService::new(
        npm_reflink_core::cacache::CacacheBridge::new(
            Store::new(&store_root),
            cache_dir.path().join("_cacache"),
        ),
        Hooked(GcDuringMaterialize {
            inner: Materializer::new(),
            store: Store::new(&store_root),
            gc_attempts: AtomicUsize::new(0),
        }),
    );
    let dest = scratch.path().join("extract/node_modules/left-pad");
    let outcome = extract
        .extract(&integrity, &dest, false, None, "t1", Default::default())
        .unwrap();
    assert!(
        matches!(
            outcome,
            npm_reflink_core::extract::ExtractOutcome::Hit { .. }
        ),
        "{outcome:?}"
    );
    assert!(dest.join("index.js").is_file());

    // Once nothing holds the lock, the same collection evicts the entry. Other tests in this
    // process spawn children from parallel threads; a child forked while this test held the
    // shared lock keeps a copy of that descriptor until it execs, so allow a brief `Busy`.
    let mut attempts = 0;
    let report = loop {
        match materializer.gc() {
            Err(MaintenanceError::Busy { .. }) if attempts < 100 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other.unwrap(),
        }
    };
    assert_eq!(report.removed.len(), 1);
    assert!(materializer.store.lookup(&integrity).is_none());
}

#[cfg(unix)]
#[test]
fn dependency_free_install_needs_no_writable_store() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"no-deps","version":"1.0.0","private":true}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "no-deps",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": { "": { "name": "no-deps", "version": "1.0.0" } }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["ci", "--no-audit"],
    );

    let set_mode = |mode| {
        fs::set_permissions(store_dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o555);
    let result = run_fast_path(&opts, &Materializer::new());
    set_mode(0o755);
    let result = result.unwrap();
    assert_eq!(result.status, FastPathStatus::Done, "{:?}", result.reason);
    assert!(!store_dir.path().join("store.lock").exists());
}

#[test]
fn reap_trash_cli_removes_parked_dir_and_rejects_escape_paths() {
    let dir = TempDir::new().unwrap();
    let store_root = dir.path().join("store");
    let store = Store::new(&store_root);

    let displaced = dir.path().join("old-nm");
    fs::create_dir_all(displaced.join("pkg")).unwrap();
    fs::write(displaced.join("pkg/index.js"), "module.exports = 1;\n").unwrap();

    let name = store.park_for_deletion(&displaced).unwrap();
    let parked = store.trash_dir().join(&name);
    assert!(parked.is_dir());

    let out = Command::new(bin_path())
        .args(["reap-trash", "--store-dir"])
        .arg(&store_root)
        .arg("--")
        .arg(&name)
        .output()
        .unwrap();
    assert_ok(&out, "reap-trash failed");
    assert!(!parked.exists());

    // Escape attempt must fail non-zero and leave outside files intact.
    let outside = dir.path().join("keep");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("sentinel"), "ok").unwrap();

    let bad = Command::new(bin_path())
        .args(["reap-trash", "--store-dir"])
        .arg(&store_root)
        .args(["--", "../keep"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(outside.join("sentinel").is_file());
}

#[test]
fn detached_delete_parks_and_reaps_large_tree_and_honors_sync_env() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    // Build 20 distinct packages (> DETACH_DELETE_MIN_ENTRIES = 16) in `_cacache`.
    let count = 20usize;
    let mut deps = serde_json::Map::new();
    let mut lock_pkgs = serde_json::Map::new();
    for i in 0..count {
        let pkg_name = format!("dep-{i:02}");
        let pkg_json = format!(r#"{{"name":"{pkg_name}","version":"1.0.0","license":"MIT"}}"#);
        let (tgz, integrity) = build_tgz(&[
            ("package.json", pkg_json.as_bytes(), 0o644),
            (
                "index.js",
                format!("module.exports = {i};\n").as_bytes(),
                0o644,
            ),
        ]);
        let url = format!("https://registry.npmjs.org/{pkg_name}/-/{pkg_name}-1.0.0.tgz");
        write_cacache_blob(cache_dir.path(), &integrity, &tgz);
        deps.insert(pkg_name.clone(), serde_json::json!("1.0.0"));
        lock_pkgs.insert(
            format!("node_modules/{pkg_name}"),
            serde_json::json!({
                "version": "1.0.0",
                "resolved": url,
                "integrity": integrity.to_sri(),
                "license": "MIT",
            }),
        );
    }
    lock_pkgs.insert(
        String::new(),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        }),
    );

    fs::write(
        project.path().join("package.json"),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": lock_pkgs,
        })
        .to_string(),
    )
    .unwrap();

    // 1. First install populates `node_modules` and the store.
    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    assert_eq!(json["added"], count);

    // 2. Library call with `defer_delete: true` parks the displaced tree deterministically.
    let store = Store::new(store_dir.path());
    let opts = FastPathOptions {
        defer_delete: true,
        ..test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--no-audit"],
        )
    };
    let lib_res = run_fast_path(&opts, &Materializer::new()).unwrap();
    assert_eq!(lib_res.status, FastPathStatus::Done);
    let trash = lib_res
        .deferred_trash
        .expect("large displaced node_modules should be parked in v2/trash");
    assert_eq!(trash.entries.len(), 1);
    assert!(store.trash_dir().join(&trash.entries[0]).is_dir());
    // Project directory has zero leftover `.npm-reflink-*` siblings immediately.
    let siblings = find_reflink_leftovers(project.path());
    assert!(siblings.is_empty(), "unexpected siblings: {siblings:?}");
    // Clean up the parked entry from the library call.
    store.remove_trash_entry(&trash.entries[0]).unwrap();
    assert!(!store.trash_dir().join(&trash.entries[0]).exists());

    // 3. CLI repeat `ci` (detached delete default) spawns `reap-trash`, leaving the project clean
    //    immediately and draining `v2/trash` asynchronously.
    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    let siblings = find_reflink_leftovers(project.path());
    assert!(siblings.is_empty(), "unexpected siblings: {siblings:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while store.trash_dir().exists() && fs::read_dir(store.trash_dir()).unwrap().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "detached reap-trash did not drain v2/trash within 10s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 4. `NPM_REFLINK_SYNC_DELETE=1` deletes synchronously without creating `v2/trash`.
    fs::remove_dir(store.trash_dir()).unwrap();
    let out = fast_path_cli_cmd(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    )
    .env("NPM_REFLINK_SYNC_DELETE", "1")
    .output()
    .unwrap();
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    assert!(
        !store.trash_dir().exists(),
        "NPM_REFLINK_SYNC_DELETE=1 must not park displaced trees in v2/trash"
    );
    for i in 0..count {
        assert!(
            project
                .path()
                .join(format!("node_modules/dep-{i:02}/index.js"))
                .is_file()
        );
    }

    // 5. Relative `NPM_REFLINK_DIR` must resolve before changing the reaper's working directory so
    //    `reap-trash` cleans up the parked tree instead of looking under `local-store/local-store`.
    let rel_store_name = "local-store";
    let rel_store_abs = project.path().join(rel_store_name);
    let out = fast_path_cli_cmd(
        project.path(),
        std::path::Path::new(rel_store_name),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    )
    .current_dir(project.path())
    .output()
    .unwrap();
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    let rel_trash = Store::new(&rel_store_abs).trash_dir();
    assert!(
        rel_trash.is_dir(),
        "expected relative store trash dir `{}` to be created",
        rel_trash.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::symlink_metadata(&rel_trash)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "v2/trash must be owner-only (0700)");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_dir(&rel_trash).unwrap().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "detached reap-trash with relative NPM_REFLINK_DIR did not drain v2/trash within 10s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
