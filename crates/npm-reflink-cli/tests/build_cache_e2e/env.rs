use super::*;

pub(super) struct Env {
    pub(super) scratch: TempDir,
    pub(super) cache: TempDir,
    pub(super) store: TempDir,
    pub(super) hook: PathBuf,
    pub(super) log: PathBuf,
    pub(super) server: LocalTarballRegistry,
    pub(super) downloads: Arc<AtomicUsize>,
    nodedir: Option<PathBuf>,
    tarballs: BTreeSet<Integrity>,
}

impl Env {
    pub(super) fn new(packages: &[&Pkg]) -> Self {
        let scratch = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let store = TempDir::new().unwrap();
        let hook = write_isolated_hook(scratch.path());
        let downloads = Arc::new(AtomicUsize::new(0));
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut tarballs = BTreeSet::new();
        for p in packages {
            routes.insert(tarball_path(p), p.tgz.clone());
            write_cacache_blob(cache.path(), &p.integrity, &p.tgz);
            tarballs.insert(p.integrity);
        }
        routes.insert(BINARY_PATH.to_owned(), BINARY_BODY.to_vec());
        let counter = Arc::clone(&downloads);
        let server = LocalTarballRegistry::serve(move |_| {
            move |path: &str, _head: &str| {
                if path == BINARY_PATH {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        });
        let log = scratch.path().join("scripts.log");
        Self {
            scratch,
            cache,
            store,
            hook,
            log,
            server,
            downloads,
            nodedir: packages
                .iter()
                .any(|package| package.name == NATIVE_PACKAGE)
                .then(native_nodedir)
                .flatten(),
            tarballs,
        }
    }

    pub(super) fn write_project(&self, dir: &Path, deps: &[&Pkg], packages: &[&Pkg], extra: Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.server.url("")),
        )
        .unwrap();
        let dependencies: serde_json::Map<String, Value> = deps
            .iter()
            .map(|p| (p.name.to_owned(), json!(format!("^{}", p.version))))
            .collect();
        let allow: serde_json::Map<String, Value> = packages
            .iter()
            .map(|p| (p.name.to_owned(), json!(true)))
            .collect();
        let mut manifest = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "dependencies": dependencies,
            "allowScripts": allow,
        });
        let mut root = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "dependencies": dependencies,
        });
        let mut lock_packages = serde_json::Map::new();
        if let Some(scripts) = extra.get("scripts") {
            manifest["scripts"] = scripts.clone();
        }
        if let Some(workspaces) = extra.get("workspaces") {
            manifest["workspaces"] = workspaces.clone();
            root["workspaces"] = workspaces.clone();
        }
        if let Some(Value::Object(entries)) = extra.get("lock") {
            lock_packages.extend(entries.clone());
        }
        lock_packages.insert(String::new(), root);
        for p in packages {
            lock_packages.insert(format!("node_modules/{}", p.name), self.lock_entry(p));
        }
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let lock = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": lock_packages,
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    }

    pub(super) fn lock_entry(&self, p: &Pkg) -> Value {
        let mut entry = json!({
            "version": p.version,
            "resolved": self.server.url(&tarball_path(p)),
            "integrity": p.integrity.to_sri(),
            "license": "MIT",
        });
        if let Value::Object(fields) = &p.lock {
            entry.as_object_mut().unwrap().extend(fields.clone());
        }
        entry
    }

    pub(super) fn fixture_env(&self, mut cmd: Command) -> Command {
        cmd.env("FIXTURE_LOG", &self.log)
            .env("FIXTURE_BINARY_URL", self.server.url(BINARY_PATH))
            .env("ZERO_AR_DATE", "1")
            .env("PYTHONHASHSEED", "0")
            .env_remove("NPM_REFLINK_BUILD_CACHE");
        if let Some(nodedir) = &self.nodedir {
            cmd.env("npm_config_nodedir", nodedir);
        }
        cmd
    }

    fn with_fixture_env(&self, cmd: Command) -> Command {
        let mut cmd = self.fixture_env(cmd);
        cmd.args(["ci", "--no-audit", "--no-fund"]);
        cmd
    }

    pub(super) fn vanilla(&self, dir: &Path) -> Output {
        self.vanilla_with(dir, &[])
    }

    pub(super) fn vanilla_with(&self, dir: &Path, args: &[&str]) -> Output {
        let cmd = isolated_npm_cmd(dir, self.scratch.path(), self.cache.path());
        self.with_fixture_env(cmd).args(args).output().unwrap()
    }

    pub(super) fn hooked_cmd(&self, dir: &Path) -> Command {
        let cmd = hooked_npm_cmd(
            dir,
            self.scratch.path(),
            self.cache.path(),
            self.store.path(),
            &self.hook,
            true,
        );
        self.with_fixture_env(cmd)
    }

    pub(super) fn hooked(&self, dir: &Path) -> Output {
        self.hooked_cmd(dir).output().unwrap()
    }

    pub(super) fn log_lines(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn built_entries(&self) -> usize {
        let mut built = std::collections::BTreeSet::new();
        for dir_rel in ["v2/packages", "v2/writable-packages"] {
            let Ok(shards) = fs::read_dir(self.store.path().join(dir_rel)) else {
                continue;
            };
            for shard in shards {
                let shard = shard.unwrap();
                let prefix = shard.file_name().into_string().unwrap();
                if prefix.starts_with('.') {
                    continue;
                }
                for entry in fs::read_dir(shard.path()).unwrap() {
                    let rest = entry.unwrap().file_name().into_string().unwrap();
                    if rest.contains('.') {
                        continue;
                    }
                    let hex = format!("{prefix}{rest}");
                    if !self.tarballs.iter().any(|i| i.hex() == hex) {
                        built.insert(hex);
                    }
                }
            }
        }
        built.len()
    }

    pub(super) fn secret_exists(&self) -> bool {
        self.store.path().join("v2/git/hmac-key").exists()
    }
}

fn tarball_path(p: &Pkg) -> String {
    format!("/{0}/-/{0}-{1}.tgz", p.name, p.version)
}

fn native_nodedir() -> Option<PathBuf> {
    let out = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    let exec = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let prefix = exec.parent()?.parent()?.to_path_buf();
    let tools = ["python3", "make", "cc"].iter().all(|tool| {
        Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .is_ok_and(|out| out.status.success())
    });
    (tools && prefix.join("include/node/node_api.h").is_file()).then_some(prefix)
}

pub(super) fn require_native(env: &Env, test: &str) -> bool {
    if env.nodedir.is_some() {
        return true;
    }
    assert!(
        !require_npm_parity(),
        "{test}: node-gyp needs python3, make, cc, and Node headers"
    );
    eprintln!("skipping {test}: no node-gyp toolchain");
    false
}

pub(super) fn native_build_saveable() -> bool {
    !cfg!(target_os = "macos") || inherited_umask().exec_mode() == 0o755
}

pub(super) fn skip(test: &str) -> bool {
    if !assert_npm_available() {
        return true;
    }
    if !active_npm_has_lifecycle_api() {
        eprintln!("skipping {test}: active npm lacks the lifecycle API, so the hook falls back");
        return true;
    }
    false
}

#[derive(Debug, PartialEq)]
pub(super) struct LinkedRerunLeft {
    pub(super) node_modules: Option<BTreeMap<String, TreeEntry>>,
    lockfile: Option<Vec<u8>>,
    errors: Vec<String>,
}

pub(super) fn linked_rerun_left(dir: &Path, out: &Output) -> LinkedRerunLeft {
    let node_modules = dir.join("node_modules");
    LinkedRerunLeft {
        node_modules: node_modules.exists().then(|| snapshot_tree(&node_modules)),
        lockfile: fs::read(dir.join("package-lock.json")).ok(),
        errors: linked_rerun_failure(&stderr_str(out), dir, &["fixture-inner"]),
    }
}

pub(super) fn assert_fast_path(out: &Output, what: &str) {
    assert!(
        stderr_str(out).contains("fast-path status=done"),
        "{what} must take the Fast-Path:\n{}",
        stderr_str(out)
    );
}

impl Env {
    pub(super) fn parity(&self, vanilla: &BTreeMap<String, TreeEntry>, dir: &Path) {
        let node_modules = dir.join("node_modules");
        assert_trees_match_npm(vanilla, &snapshot_tree(&node_modules));
        assert_store_links_read_only(self.store.path(), &node_modules);
        if self.store.path().join("v2/packages").is_dir()
            || self.store.path().join("v2/writable-packages").is_dir()
        {
            assert_store_entries_published(self.store.path());
        }
    }
}

fn assert_store_links_read_only(store: &Path, dir: &Path) {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    fn walk(dir: &Path, out: &mut Vec<(PathBuf, fs::Metadata)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else if meta.is_file() {
                out.push((path, meta));
            }
        }
    }
    let mut store_files = Vec::new();
    walk(store, &mut store_files);
    let inodes: BTreeSet<(u64, u64)> = store_files
        .iter()
        .map(|(_, meta)| (meta.dev(), meta.ino()))
        .collect();
    let mut files = Vec::new();
    walk(dir, &mut files);
    for (path, meta) in files {
        if inodes.contains(&(meta.dev(), meta.ino())) {
            let mode = meta.permissions().mode() & 0o777;
            assert_eq!(
                mode & 0o222,
                0,
                "`{}` shares an inode with the Package Store and must be read-only, got {mode:#o}",
                path.display()
            );
        }
    }
}

pub(super) fn node_eval(dir: &Path, script: &str) -> String {
    let out = Command::new("node")
        .current_dir(dir)
        .args(["-p", script])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert_ok(&out, "node -p");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}
