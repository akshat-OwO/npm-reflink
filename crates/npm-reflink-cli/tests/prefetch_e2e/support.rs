use sha1::{Digest as _, Sha1};

use super::*;

const MOVED: &str = "/elsewhere";
const TOKEN: &str = "fixture-token";

#[derive(Clone)]
pub struct Pkg {
    pub name: String,
    pub tgz: Vec<u8>,
    pub integrity: Integrity,
    pub dependencies: BTreeMap<String, String>,
    pub bin: Option<(String, String)>,
    pub lock_integrity: LockIntegrity,
    pub lock_resolved: LockResolved,
    pub publishes_sha512: bool,
    pub readme_bytes: usize,
    pub published: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LockIntegrity {
    Sha512,
    Sha1,
    OtherSha1,
    Absent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LockResolved {
    Listed,
    OverHttps,
    Absent,
}

impl Pkg {
    pub fn new(name: &str, files: &[(&str, &[u8], u32)]) -> Self {
        let (tgz, integrity) = build_tgz(files);
        Self {
            name: name.to_owned(),
            tgz,
            integrity,
            dependencies: BTreeMap::new(),
            bin: None,
            lock_integrity: LockIntegrity::Sha512,
            lock_resolved: LockResolved::Listed,
            publishes_sha512: true,
            readme_bytes: 0,
            published: None,
        }
    }

    pub fn with_lock_resolved(mut self, lock_resolved: LockResolved) -> Self {
        self.lock_resolved = lock_resolved;
        self
    }

    pub fn packument_path(&self) -> String {
        format!("/{}", self.name.replace('/', "%2f"))
    }

    pub fn sha1(&self) -> Sha1Digest {
        Sha1Digest(Sha1::digest(&self.tgz).into())
    }

    fn packument(&self, base: &str) -> Vec<u8> {
        let mut dist = serde_json::json!({
            "tarball": format!("{base}{}", self.tarball_path()),
            "shasum": self.sha1().0.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
        });
        if self.publishes_sha512 {
            dist["integrity"] = self.integrity.to_sri().into();
        }
        let mut version = serde_json::json!({
            "name": self.name, "version": "1.0.0", "dist": dist, "dependencies": self.dependencies,
        });
        if let Some((name, target)) = &self.bin {
            version["bin"] = serde_json::json!({ name: target });
        }
        let mut packument = serde_json::json!({
            "name": self.name,
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": version },
            "readme": "r".repeat(self.readme_bytes),
        });
        if let Some(published) = self.published {
            packument["time"] = serde_json::json!({ "1.0.0": published });
        }
        serde_json::to_vec(&packument).unwrap()
    }

    pub fn with_lock_integrity(mut self, lock_integrity: LockIntegrity) -> Self {
        self.lock_integrity = lock_integrity;
        self
    }

    pub fn plain(name: &str) -> Self {
        let manifest = format!(r#"{{"name":"{name}","version":"1.0.0","license":"MIT"}}"#);
        let index = format!("module.exports = '{name}';\n");
        Self::new(
            name,
            &[
                ("package.json", manifest.as_bytes(), 0o644),
                ("index.js", index.as_bytes(), 0o644),
            ],
        )
    }

    pub fn tarball_path(&self) -> String {
        let base = self.name.rsplit('/').next().unwrap_or(&self.name);
        format!("/{}/-/{base}-1.0.0.tgz", self.name)
    }
}

pub fn basic_packages() -> Vec<Pkg> {
    let mut alpha = Pkg::new(
        "alpha-pkg",
        &[
            (
                "package.json",
                br#"{"name":"alpha-pkg","version":"1.0.0","license":"MIT","dependencies":{"beta-pkg":"^1.0.0"}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = 'alpha';\n", 0o644),
        ],
    );
    alpha
        .dependencies
        .insert("beta-pkg".to_owned(), "^1.0.0".to_owned());
    let mut tool = Pkg::new(
        "@demo/tool",
        &[
            (
                "package.json",
                br#"{"name":"@demo/tool","version":"1.0.0","license":"MIT","bin":{"demo-tool":"bin/cli.js"}}"#,
                0o644,
            ),
            (
                "bin/cli.js",
                b"#!/usr/bin/env node\nconsole.log('demo-tool');\n",
                0o755,
            ),
        ],
    );
    tool.bin = Some(("demo-tool".to_owned(), "bin/cli.js".to_owned()));
    vec![alpha, Pkg::plain("beta-pkg"), tool]
}

#[derive(Clone)]
pub enum Serve {
    Tarball,
    NotFound,
    Corrupt,
    Held(Arc<AtomicBool>),
    Moved,
    Private,
    Unavailable(Arc<AtomicUsize>),
    With(&'static [(&'static str, &'static str)]),
}

pub type PacoteHeaders = (String, Vec<String>);

pub struct Fixture {
    pub scratch: TempDir,
    pub packages: Vec<Pkg>,
    pub registry: LocalTarballRegistry,
    pub requests: Arc<Mutex<Vec<String>>>,
    pub pacote_headers: Arc<Mutex<Vec<PacoteHeaders>>>,
    pub hook: PathBuf,
}

impl Fixture {
    pub fn new(packages: Vec<Pkg>, overrides: &[(&str, Serve)]) -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let mut routes: BTreeMap<String, (Serve, Vec<u8>)> = packages
            .iter()
            .map(|p| (p.tarball_path(), (Serve::Tarball, p.tgz.clone())))
            .collect();
        for (name, serve) in overrides.iter().filter(|(name, _)| !name.starts_with('/')) {
            let pkg = packages.iter().find(|p| p.name == *name).unwrap();
            routes.get_mut(&pkg.tarball_path()).unwrap().0 = serve.clone();
        }
        let packuments: Vec<(String, Serve, Pkg)> = packages
            .iter()
            .filter(|p| p.lock_resolved == LockResolved::Absent)
            .map(|p| {
                let path = p.packument_path();
                let serve = overrides.iter().find(|(name, _)| *name == path);
                let serve = serve.map_or(Serve::Tarball, |(_, serve)| serve.clone());
                (path, serve, p.clone())
            })
            .collect();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let pacote_headers = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let seen_headers = Arc::clone(&pacote_headers);
        let registry = LocalTarballRegistry::serve_http(move |base| {
            routes.extend(
                packuments
                    .iter()
                    .map(|(path, serve, pkg)| (path.clone(), (serve.clone(), pkg.packument(base)))),
            );
            move |path: &str, head: &str| {
                seen.lock().unwrap().push(path.to_owned());
                let lines: Vec<String> = head
                    .lines()
                    .map(|line| line.trim().to_ascii_lowercase())
                    .collect();
                let mut pacote: Vec<String> = lines
                    .iter()
                    .filter(|line| line.starts_with("pacote-"))
                    .cloned()
                    .collect();
                pacote.sort();
                seen_headers.lock().unwrap().push((path.to_owned(), pacote));
                let moved = path.strip_prefix(MOVED);
                let (serve, body) = routes.get(moved.unwrap_or(path))?;
                if let Serve::With(headers) = serve {
                    let mut reply = HttpReply::ok("application/octet-stream", body.clone());
                    reply.headers = headers
                        .iter()
                        .map(|(name, value)| (*name, (*value).to_owned()))
                        .collect();
                    return Some(reply);
                }
                let body = match serve {
                    Serve::Moved if moved.is_none() => {
                        let mut reply = HttpReply::status("301 Moved Permanently");
                        reply.headers = vec![("Location", format!("{MOVED}{path}"))];
                        return Some(reply);
                    }
                    Serve::Private
                        if !lines.contains(&format!("authorization: bearer {TOKEN}")) =>
                    {
                        return Some(HttpReply::status("401 Unauthorized"));
                    }
                    Serve::Unavailable(times)
                        if times
                            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                            .is_ok() =>
                    {
                        return Some(HttpReply::status("503 Service Unavailable"));
                    }
                    Serve::Tarball
                    | Serve::Moved
                    | Serve::Private
                    | Serve::Unavailable(_)
                    | Serve::With(_) => body.clone(),
                    Serve::NotFound => return None,
                    Serve::Corrupt => body.iter().rev().copied().collect(),
                    Serve::Held(released) => {
                        let start = Instant::now();
                        while !released.load(Ordering::Relaxed)
                            && start.elapsed() < Duration::from_secs(60)
                        {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        body.clone()
                    }
                };
                Some(HttpReply::ok("application/octet-stream", body))
            }
        });
        Self {
            scratch,
            packages,
            registry,
            requests,
            pacote_headers,
            hook,
        }
    }

    pub fn pkg(&self, name: &str) -> &Pkg {
        self.packages.iter().find(|p| p.name == name).unwrap()
    }

    pub fn project(&self, label: &str) -> PathBuf {
        let dir = self.scratch.path().join("projects").join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\n{}/:_authToken={TOKEN}\n",
                self.registry.url(""),
                self.registry.url("").trim_start_matches("http:"),
            ),
        )
        .unwrap();
        let nested: Vec<&str> = self
            .packages
            .iter()
            .flat_map(|p| p.dependencies.keys().map(String::as_str))
            .collect();
        let deps: serde_json::Map<String, serde_json::Value> = self
            .packages
            .iter()
            .filter(|p| !nested.contains(&p.name.as_str()))
            .map(|p| (p.name.clone(), "^1.0.0".into()))
            .collect();
        let root = serde_json::json!({
            "name": "prefetch-fixture", "version": "1.0.0", "dependencies": deps,
        });
        let lock_root = root.clone();
        let mut packages = serde_json::Map::new();
        packages.insert(String::new(), lock_root);
        for p in &self.packages {
            let mut entry = serde_json::json!({
                "version": "1.0.0",
                "license": "MIT",
            });
            let url = self.registry.url(&p.tarball_path());
            match p.lock_resolved {
                LockResolved::Listed => entry["resolved"] = url.into(),
                LockResolved::OverHttps => {
                    entry["resolved"] = url.replacen("http:", "https:", 1).into();
                }
                LockResolved::Absent => {}
            }
            match p.lock_integrity {
                LockIntegrity::Sha512 => entry["integrity"] = p.integrity.to_sri().into(),
                LockIntegrity::Sha1 => {
                    entry["integrity"] = p.sha1().to_sri().into();
                }
                LockIntegrity::OtherSha1 => {
                    entry["integrity"] = Sha1Digest([0; 20]).to_sri().into();
                }
                LockIntegrity::Absent => {}
            }
            if !p.dependencies.is_empty() {
                entry["dependencies"] = serde_json::to_value(&p.dependencies).unwrap();
            }
            if let Some((name, target)) = &p.bin {
                entry["bin"] = serde_json::json!({ name: target });
            }
            packages.insert(format!("node_modules/{}", p.name), entry);
        }
        let lock = serde_json::json!({
            "name": "prefetch-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&root).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
        dir
    }

    pub fn dir(&self, label: &str) -> PathBuf {
        let dir = self.scratch.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn seed_cache(&self, cache: &Path, names: &[&str]) {
        for name in names {
            let p = self.pkg(name);
            write_cacache_blob(cache, &p.integrity, &p.tgz);
        }
    }

    pub fn take_pacote_headers(&self, tarball_path: &str) -> Vec<Vec<String>> {
        let mut all = self.pacote_headers.lock().unwrap();
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *all)
            .into_iter()
            .partition(|(path, _)| path == tarball_path);
        *all = kept;
        taken.into_iter().map(|(_, headers)| headers).collect()
    }

    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    pub fn npm(&self, project: &Path, cache: &Path, args: &[&str]) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.scratch.path(), cache);
        cmd.args(args);
        cmd
    }

    pub fn hooked(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Command {
        let mut cmd = hooked_npm_cmd(project, self.scratch.path(), cache, store, &self.hook, true);
        cmd.env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_NATIVE_FETCH")
            .args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd
    }
}

pub fn tarball_requests(requests: &[String]) -> Vec<String> {
    let mut tarballs: Vec<String> = requests
        .iter()
        .filter(|path| path.ends_with(".tgz"))
        .cloned()
        .collect();
    tarballs.sort();
    tarballs
}

pub fn staging_trees(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".npm-reflink-tmp-"))
        .collect()
}

pub const CI: &[&str] = &["ci", "--ignore-scripts", "--no-audit", "--no-fund"];

pub const NATIVE: &[(&str, &str)] = &[];
pub const PACOTE: &[(&str, &str)] = &[("NPM_REFLINK_NATIVE_FETCH", "0")];
