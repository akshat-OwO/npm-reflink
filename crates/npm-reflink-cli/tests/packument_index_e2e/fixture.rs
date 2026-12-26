use super::*;

#[derive(Clone)]
pub(super) struct RouteEntry {
    pub(super) body: Vec<u8>,
    pub(super) etag: String,
}

type RequestEntry = (String, Option<String>, u16);

pub(super) struct CacheableRegistry {
    server: LocalTarballRegistry,
    pub(super) routes: Arc<Mutex<BTreeMap<String, RouteEntry>>>,
    pub(super) requests: Arc<Mutex<Vec<RequestEntry>>>,
}

impl CacheableRegistry {
    fn start(build: impl FnOnce(&str) -> BTreeMap<String, RouteEntry>) -> Self {
        let routes = Arc::new(Mutex::new(BTreeMap::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (routes_bg, reqs_bg) = (Arc::clone(&routes), Arc::clone(&requests));
        let server = LocalTarballRegistry::serve_http(move |base| {
            *routes_bg.lock().unwrap() = build(base);
            move |path: &str, req: &str| {
                let if_none_match = req.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("if-none-match")
                        .then(|| v.trim().to_owned())
                });
                let entry = routes_bg.lock().unwrap().get(path).cloned();
                let not_modified = entry
                    .as_ref()
                    .is_some_and(|e| if_none_match.as_deref() == Some(e.etag.as_str()));
                let status = match &entry {
                    None => 404,
                    Some(_) if not_modified => 304,
                    Some(_) => 200,
                };
                reqs_bg
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), if_none_match, status));
                let entry = entry?;
                let mut reply = if not_modified {
                    HttpReply::status("304 Not Modified")
                } else if path.ends_with(".tgz") {
                    HttpReply::ok("application/octet-stream", entry.body)
                } else {
                    HttpReply::ok("application/json", entry.body)
                };
                reply.headers = vec![
                    ("ETag", entry.etag),
                    ("Cache-Control", "public, max-age=300".to_owned()),
                ];
                Some(reply)
            }
        });
        Self {
            server,
            routes,
            requests,
        }
    }

    pub(super) fn base_url(&self) -> String {
        self.server.url("")
    }

    pub(super) fn take_requests(&self) -> Vec<RequestEntry> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    pub(super) fn set_route(&self, path: impl Into<String>, entry: RouteEntry) {
        self.routes.lock().unwrap().insert(path.into(), entry);
    }
}

pub(super) const INSTALL: &[&str] = &["install", "--no-audit", "--no-fund"];
pub(super) const PREFER_ONLINE: &[&str] =
    &["install", "--prefer-online", "--no-audit", "--no-fund"];
pub(super) const ADD_EXTRA: &[&str] = &["install", "extra", "--no-audit", "--no-fund"];

pub(super) struct Fixture {
    pub(super) scratch: TempDir,
    pub(super) registry: CacheableRegistry,
    pub(super) hook: PathBuf,
}

pub(super) fn make_pkg_tarball(
    name: &str,
    version: &str,
    extra_pkg_fields: &Value,
    extra_files: &[(&str, &[u8], u32)],
) -> (Vec<u8>, Integrity, Value) {
    let mut pkg = json!({
        "name": name,
        "version": version,
        "license": "MIT",
        "funding": { "type": "opencollective", "url": "https://example.test/fund" },
    });
    if let Value::Object(fields) = extra_pkg_fields {
        for (k, v) in fields {
            pkg[k] = v.clone();
        }
    }
    let pkg_text = serde_json::to_string(&pkg).unwrap();
    let index_js = format!("module.exports = '{name}@{version}';\n");
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("package.json", pkg_text.as_bytes(), 0o644),
        ("index.js", index_js.as_bytes(), 0o644),
    ];
    files.extend_from_slice(extra_files);
    let (tgz, integrity) = build_tgz(&files);
    (tgz, integrity, pkg)
}

type FixtureVersion<'a> = (&'a str, Value, &'a [(&'a str, &'a [u8], u32)], &'a str);

fn add_package(
    routes: &mut BTreeMap<String, RouteEntry>,
    base: &str,
    name: &str,
    versions: &[FixtureVersion<'_>],
    pack_extra: Value,
) {
    let mut pack = json!({ "name": name, "dist-tags": {}, "versions": {}, "time": {} });
    for (ver, extra, files, time) in versions {
        let (tgz, integrity, mut mani) = make_pkg_tarball(name, ver, extra, files);
        let path = format!("/{name}/-/{name}-{ver}.tgz");
        mani["dist"] = json!({
            "tarball": format!("{base}{path}"),
            "integrity": integrity.to_sri(),
        });
        let etag = format!("\"{name}-{ver}\"");
        routes.insert(path, RouteEntry { body: tgz, etag });
        pack["versions"][*ver] = mani;
        pack["time"][*ver] = json!(time);
        pack["dist-tags"]["latest"] = json!(ver);
    }
    if let Value::Object(fields) = pack_extra {
        for (k, v) in fields {
            pack[k] = v;
        }
    }
    let body = serde_json::to_vec(&pack).unwrap();
    let etag = format!("\"{name}-v1\"");
    routes.insert(format!("/{name}"), RouteEntry { body, etag });
}

impl Fixture {
    pub(super) fn new() -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let registry = CacheableRegistry::start(|base| {
            let mut routes = BTreeMap::new();
            let cli: &[(&str, &[u8], u32)] = &[(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('alpha');\n",
                0o755,
            )];
            add_package(
                &mut routes,
                base,
                "alpha",
                &[
                    (
                        "1.0.0",
                        json!({
                            "bin": "./cli.js",
                            "dependencies": { "beta": "^1.0.0", "old-dep": "^1.0.0" },
                            "engines": { "node": ">=12" },
                        }),
                        cli,
                        "2023-01-01T00:00:00.000Z",
                    ),
                    (
                        "1.1.0",
                        json!({
                            "deprecated": "broken release, avoid",
                            "dependencies": { "beta": "^1.0.0" },
                            "engines": { "node": ">=12" },
                        }),
                        &[],
                        "2023-06-01T00:00:00.000Z",
                    ),
                    (
                        "1.2.0",
                        json!({
                            "dependencies": { "beta": "^1.0.0", "old-dep": "^1.0.0" },
                            "engines": { "node": ">=999.0.0" },
                        }),
                        &[],
                        "2024-01-01T00:00:00.000Z",
                    ),
                ],
                json!({
                    "_id": "alpha",
                    "readme": "alpha package readme with \"quotes\" and { braces }",
                }),
            );
            let plain = |ver: &'static str, time: &'static str| (ver, json!({}), &[][..], time);
            add_package(
                &mut routes,
                base,
                "beta",
                &[
                    plain("1.0.0", "2022-01-01T00:00:00.000Z"),
                    plain("1.1.0", "2024-02-01T00:00:00.000Z"),
                ],
                json!({}),
            );
            add_package(
                &mut routes,
                base,
                "old-dep",
                &[(
                    "1.0.0",
                    json!({ "deprecated": "use new-dep instead" }),
                    &[],
                    "2021-01-01T00:00:00.000Z",
                )],
                json!({}),
            );
            add_package(
                &mut routes,
                base,
                "extra",
                &[plain("1.0.0", "2024-03-01T00:00:00.000Z")],
                json!({}),
            );
            routes
        });
        Self {
            scratch,
            registry,
            hook,
        }
    }

    pub(super) fn publish(&self, packages: &[(&str, &[(&str, Value)])]) {
        let base = self.registry.base_url();
        let mut routes = self.registry.routes.lock().unwrap();
        for (name, versions) in packages {
            let versions: Vec<FixtureVersion<'_>> = versions
                .iter()
                .map(|(version, fields)| {
                    (
                        *version,
                        fields.clone(),
                        &[][..],
                        "2024-01-01T00:00:00.000Z",
                    )
                })
                .collect();
            add_package(&mut routes, &base, name, &versions, json!({}));
        }
    }

    pub(super) fn project(&self, label: &str, deps: Value) -> PathBuf {
        let dir = self.scratch.path().join("projects").join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.registry.base_url()),
        )
        .unwrap();
        let pkg = json!({
            "name": "packument-index-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
        dir
    }

    pub(super) fn cache(&self, label: &str) -> PathBuf {
        self.scratch.path().join("caches").join(label)
    }

    pub(super) fn store(&self, label: &str) -> PathBuf {
        self.scratch.path().join("stores").join(label)
    }

    pub(super) fn vanilla(&self, project: &Path, cache: &Path, args: &[&str]) -> Output {
        self.vanilla_cmd(project, cache, args).output().unwrap()
    }

    pub(super) fn hooked(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
    ) -> Output {
        self.hooked_cmd(project, cache, store, args)
            .output()
            .unwrap()
    }

    pub(super) fn hooked_no_resolve_prefetch(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
    ) -> Output {
        self.hooked_cmd(project, cache, store, args)
            .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
            .output()
            .unwrap()
    }

    fn vanilla_cmd(&self, project: &Path, cache: &Path, args: &[&str]) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.scratch.path(), cache);
        cmd.args(args);
        cmd
    }

    pub(super) fn hooked_cmd(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
    ) -> Command {
        let mut cmd = hooked_npm_cmd(project, self.scratch.path(), cache, store, &self.hook, true);
        cmd.env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_NATIVE_FETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
            .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
            .env("NPM_REFLINK_RESOLVER", "0")
            .args(args);
        cmd
    }
}
