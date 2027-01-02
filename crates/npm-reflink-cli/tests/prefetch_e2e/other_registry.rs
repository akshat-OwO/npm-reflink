use super::*;

const MIRROR_TOKEN: &str = "mirror-token";
const WITH_SCRIPTS: &[&str] = &["ci", "--no-audit", "--no-fund"];

type SeenRequest = (String, Option<String>);

struct Host {
    server: LocalTarballRegistry,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
}

impl Host {
    fn new(reply: impl Fn(&str) -> Option<HttpReply> + Send + Sync + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let server = LocalTarballRegistry::serve_http(move |_| {
            move |path: &str, head: &str| {
                let authorization = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_owned())
                });
                recorded
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), authorization));
                reply(path)
            }
        });
        Self { server, seen }
    }

    fn take_requests(&self) -> Vec<SeenRequest> {
        let mut requests = std::mem::take(&mut *self.seen.lock().unwrap());
        requests.sort();
        requests
    }
}

struct Mirrored {
    fixture: Fixture,
    mirror: Host,
    cdn: Host,
    paths: BTreeMap<&'static str, &'static str>,
}

impl Mirrored {
    fn new() -> Self {
        let mut packages = basic_packages();
        packages.push(Pkg::plain("moved-pkg"));
        packages.push(Pkg::plain("old-pkg").with_lock_integrity(LockIntegrity::Sha1));
        packages.push(Pkg::plain("bare-pkg").with_lock_integrity(LockIntegrity::Absent));
        packages.push(Pkg::new(
            "scripted-pkg",
            &[(
                "package.json",
                br#"{"name":"scripted-pkg","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt', process.env.npm_package_resolved)\""}}"#,
                0o644,
            )],
        ));
        let paths = BTreeMap::from([
            ("alpha-pkg", "/alpha-pkg/-/alpha-pkg-1.0.0.tgz"),
            ("@demo/tool", "/@demo/tool/download/tool-1.0.0.tgz"),
            ("moved-pkg", "/moved-pkg/download/moved-pkg-1.0.0.tgz"),
            (
                "old-pkg",
                "/old-pkg/download/old-pkg-1.0.0.tgz?cache=0&other_urls=http%3A%2F%2Fa.test%2Fold",
            ),
            ("bare-pkg", "/bare-pkg/-/bare-pkg-1.0.0.tgz"),
            (
                "scripted-pkg",
                "/scripted-pkg/download/scripted-pkg-1.0.0.tgz",
            ),
        ]);
        let tarballs: BTreeMap<String, Vec<u8>> = packages
            .iter()
            .filter_map(|p| Some((paths.get(p.name.as_str())?.to_string(), p.tgz.clone())))
            .collect();
        let moved = tarballs[paths["moved-pkg"]].clone();
        let cdn =
            Host::new(move |_| Some(HttpReply::ok("application/octet-stream", moved.clone())));
        let elsewhere =
            cdn.server
                .url("/cdn/moved-pkg-1.0.0.tgz")
                .replacen("127.0.0.1", "localhost", 1);
        let mirror = Host::new(move |path| {
            if path == "/moved-pkg/download/moved-pkg-1.0.0.tgz" {
                let mut reply = HttpReply::status("302 Found");
                reply.headers = vec![("Location", elsewhere.clone())];
                return Some(reply);
            }
            let body = tarballs.get(path)?.clone();
            Some(HttpReply::ok("application/octet-stream", body))
        });
        Self {
            fixture: Fixture::new(packages, &[("beta-pkg", Serve::Private)]),
            mirror,
            cdn,
            paths,
        }
    }

    fn project(&self, label: &str, npmrc: &str) -> PathBuf {
        let dir = self.fixture.project(label);
        let lockfile = dir.join("package-lock.json");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&lockfile).unwrap()).unwrap();
        for (name, path) in &self.paths {
            lock["packages"][format!("node_modules/{name}")]["resolved"] =
                self.mirror.server.url(path).into();
        }
        lock["packages"]["node_modules/scripted-pkg"]["hasInstallScript"] = true.into();
        write_json_file(&lockfile, &lock);
        let mut config = fs::read_to_string(dir.join(".npmrc")).unwrap();
        config.push_str(npmrc);
        fs::write(dir.join(".npmrc"), config).unwrap();
        dir
    }

    fn take_requests(&self) -> [Vec<SeenRequest>; 3] {
        let mut registry = tarball_requests(&self.fixture.take_requests());
        registry.dedup();
        [
            registry.into_iter().map(|path| (path, None)).collect(),
            self.mirror.take_requests(),
            self.cdn.take_requests(),
        ]
    }

    fn mirror_login(&self) -> String {
        let host = self.mirror.server.url("");
        format!(
            "{}/:_authToken={MIRROR_TOKEN}\n",
            host.trim_start_matches("http:")
        )
    }
}

pub(super) fn allow_remote_tarballs() -> &'static str {
    if npm_major_version().is_some_and(|major| major >= 12) {
        "allow-remote=all\n"
    } else {
        ""
    }
}

fn messages(stderr: &str) -> Vec<String> {
    let mut lines: Vec<String> = stderr
        .lines()
        .filter(|line| line.starts_with("npm ") && !line.contains("complete log"))
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

fn assert_same_install(npm: &Path, hooked: &Path, label: &str) {
    assert_project_parity(npm, hooked, &[], label);
    let hidden = "node_modules/.package-lock.json";
    assert_hidden_lockfiles_match_npm(
        &fs::read(npm.join(hidden)).unwrap(),
        &fs::read(hooked.join(hidden)).unwrap(),
        label,
    );
}

#[test]
fn fetches_from_the_lockfiles_registry_without_the_configured_ones_token() {
    if !assert_npm_available() {
        return;
    }
    let m = Mirrored::new();
    let f = &m.fixture;
    for (login, npmrc) in [("no login", String::new()), ("own login", m.mirror_login())] {
        let npmrc = format!("{npmrc}{}", allow_remote_tarballs());
        let vanilla = m.project(&format!("{login}-vanilla"), &npmrc);
        let vanilla_cache = f.dir(&format!("{login}-vanilla-cache"));
        let npm = f
            .npm(&vanilla, &vanilla_cache, WITH_SCRIPTS)
            .output()
            .unwrap();
        assert_ok(&npm, "vanilla npm ci");
        let expected = m.take_requests();
        let token = (login == "own login").then(|| format!("Bearer {MIRROR_TOKEN}"));
        let mut from_mirror: Vec<SeenRequest> = m
            .paths
            .values()
            .map(|path| ((*path).to_owned(), token.clone()))
            .collect();
        from_mirror.sort();
        assert_eq!(
            expected,
            [
                vec![(f.pkg("beta-pkg").tarball_path(), None)],
                from_mirror,
                vec![("/cdn/moved-pkg-1.0.0.tgz".to_owned(), None)],
            ],
            "{login}: npm's requests"
        );

        for (downloads, env) in [("native", NATIVE), ("pacote", PACOTE)] {
            let case = format!("{login}-{downloads}");
            let cache = f.dir(&format!("{case}-cache"));
            let store = f.dir(&format!("{case}-store"));
            for warm in [false, true] {
                let project = m.project(&format!("{case}-{warm}"), &npmrc);
                let out = f
                    .hooked(&project, &cache, &store, WITH_SCRIPTS, env)
                    .output()
                    .unwrap();
                assert_ok(&out, &case);
                let log = stderr_str(&out);
                assert!(log.contains("fast-path status=done"), "{case}: {log}");
                assert!(!log.contains("hook fallback"), "{case}: {log}");
                assert_eq!(
                    log.contains("fast-path status=prefetch"),
                    !warm,
                    "{case}: {log}"
                );
                let requests = m.take_requests();
                if warm {
                    assert_eq!(requests, [vec![], vec![], vec![]], "{case}");
                } else {
                    assert_eq!(requests, expected, "{case}");
                }
                assert_same_install(&vanilla, &project, &case);
                assert_eq!(npm_summary(&out), npm_summary(&npm), "{case}");
                assert_eq!(messages(&log), messages(&stderr_str(&npm)), "{case}");
            }
        }
    }
}

#[test]
fn a_replaced_registry_host_gets_every_request_and_the_mirror_none() {
    if !assert_npm_available() {
        return;
    }
    let packages = ["alpha-pkg", "beta-pkg", "@demo/tool"];
    let f = Fixture::new(
        basic_packages(),
        &packages.map(|name| (name, Serve::Private)),
    );
    let mirror = Host::new(|_| None);
    let project = |label: &str| {
        let dir = f.project(label);
        let lockfile = dir.join("package-lock.json");
        let locked = fs::read_to_string(&lockfile)
            .unwrap()
            .replace(&f.registry.url("/"), &mirror.server.url("/"));
        fs::write(&lockfile, locked).unwrap();
        let mut config = fs::read_to_string(dir.join(".npmrc")).unwrap();
        config.push_str("replace-registry-host=always\n");
        config.push_str(allow_remote_tarballs());
        fs::write(dir.join(".npmrc"), config).unwrap();
        dir
    };
    let vanilla = project("vanilla");
    assert_ok(
        &f.npm(&vanilla, &f.dir("vanilla-cache"), CI)
            .output()
            .unwrap(),
        "vanilla npm ci",
    );
    let expected = tarball_requests(&f.take_requests());
    assert_eq!(expected.len(), packages.len());

    let hooked = project("hooked");
    let out = f
        .hooked(&hooked, &f.dir("cache"), &f.dir("store"), CI, NATIVE)
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(tarball_requests(&f.take_requests()), expected);
    assert_eq!(mirror.take_requests(), vec![]);
    assert_same_install(&vanilla, &hooked, "replace-registry-host=always");
}

#[test]
fn npm_refuses_the_lockfiles_registry_where_allow_remote_does() {
    if !assert_npm_available() || npm_major_version().is_none_or(|major| major < 12) {
        return;
    }
    let m = Mirrored::new();
    let f = &m.fixture;
    let vanilla = m.project("vanilla", "");
    let npm = f
        .npm(&vanilla, &f.dir("vanilla-cache"), CI)
        .output()
        .unwrap();
    let hooked = m.project("hooked", "");
    m.take_requests();
    let out = f
        .hooked(&hooked, &f.dir("cache"), &f.dir("store"), CI, NATIVE)
        .output()
        .unwrap();
    let log = stderr_str(&out);
    assert!(!npm.status.success());
    assert!(log.contains("EALLOWREMOTE"), "{log}");
    assert!(log.contains("hook fallback"), "{log}");
    assert_eq!(out.status.code(), npm.status.code(), "{log}");
    assert_eq!(m.mirror.take_requests(), vec![]);
    assert_eq!(
        hooked.join("node_modules").exists(),
        vanilla.join("node_modules").exists()
    );
}

#[test]
fn allowed_scripts_match_as_in_npm_when_the_url_names_no_package() {
    if !assert_npm_available() || !active_npm_has_script_policy() {
        return;
    }
    let scripted = Pkg::new(
        "scripted-pkg",
        &[(
            "package.json",
            br#"{"name":"scripted-pkg","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt', '')\""}}"#,
            0o644,
        )],
    );
    let f = Fixture::new(vec![scripted.clone()], &[]);
    let registry = Host::new(move |_| {
        Some(HttpReply::ok(
            "application/octet-stream",
            scripted.tgz.clone(),
        ))
    });
    let project = |label: &str, allow_scripts: &serde_json::Value| {
        let dir = f.project(label);
        for (file, field) in [
            ("package.json", None),
            ("package-lock.json", Some("packages")),
        ] {
            let path = dir.join(file);
            let mut json: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            if field.is_some() {
                let entry = &mut json["packages"]["node_modules/scripted-pkg"];
                entry["resolved"] =
                    "http://mirror.test/scripted-pkg/download/scripted-pkg-1.0.0.tgz".into();
                entry["hasInstallScript"] = true.into();
            } else {
                json["allowScripts"] = allow_scripts.clone();
            }
            write_json_file(&path, &json);
        }
        let config = format!(
            "registry={}\nreplace-registry-host=always\n{}",
            registry.server.url("/"),
            allow_remote_tarballs()
        );
        fs::write(dir.join(".npmrc"), config).unwrap();
        dir
    };
    for (label, allow_scripts) in [
        ("denied", serde_json::json!({ "scripted-pkg": false })),
        ("allowed", serde_json::json!({ "scripted-pkg": true })),
        (
            "allowed-version",
            serde_json::json!({ "scripted-pkg@1.0.0": true }),
        ),
    ] {
        let vanilla = project(&format!("{label}-vanilla"), &allow_scripts);
        let npm = f
            .npm(&vanilla, &f.dir("vanilla-cache"), WITH_SCRIPTS)
            .output()
            .unwrap();
        assert_ok(&npm, "vanilla npm ci");
        let hooked = project(&format!("{label}-hooked"), &allow_scripts);
        let out = f
            .hooked(
                &hooked,
                &f.dir("cache"),
                &f.dir("store"),
                WITH_SCRIPTS,
                NATIVE,
            )
            .output()
            .unwrap();
        assert_ok(&out, "hooked npm ci");
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{label}: {log}");
        let built = |dir: &Path| dir.join("node_modules/scripted-pkg/built.txt").exists();
        assert_eq!(built(&hooked), built(&vanilla), "{label}: {log}");
        assert_same_install(&vanilla, &hooked, label);
        assert_eq!(messages(&log), messages(&stderr_str(&npm)), "{label}");
    }
}

#[test]
fn allowed_scripts_match_as_in_npm_when_an_alias_has_no_url() {
    if !assert_npm_available() || !active_npm_has_script_policy() {
        return;
    }
    let scripted = Pkg::new(
        "scripted-pkg",
        &[(
            "package.json",
            br#"{"name":"scripted-pkg","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt', '')\""}}"#,
            0o644,
        )],
    );
    let f = Fixture::new(vec![scripted.with_lock_resolved(LockResolved::Absent)], &[]);
    let dependencies = serde_json::json!({ "alias-pkg": "npm:scripted-pkg@1.0.0" });
    let project = |label: &str, allow_scripts: &serde_json::Value| {
        let dir = f.project(label);
        let edit = |file: &str, change: &dyn Fn(&mut serde_json::Value)| {
            let path = dir.join(file);
            let mut json = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            change(&mut json);
            write_json_file(&path, &json);
        };
        edit("package.json", &|json| {
            json["dependencies"] = dependencies.clone();
            json["allowScripts"] = allow_scripts.clone();
        });
        edit("package-lock.json", &|json| {
            let packages = json["packages"].as_object_mut().unwrap();
            let mut entry = packages.remove("node_modules/scripted-pkg").unwrap();
            entry["name"] = "scripted-pkg".into();
            entry["hasInstallScript"] = true.into();
            packages.insert("node_modules/alias-pkg".to_owned(), entry);
            packages[""]["dependencies"] = dependencies.clone();
        });
        dir
    };
    for (label, allow_scripts) in [
        ("denied", serde_json::json!({ "scripted-pkg": false })),
        ("denied-folder", serde_json::json!({ "alias-pkg": false })),
    ] {
        let vanilla = project(&format!("{label}-vanilla"), &allow_scripts);
        let npm = f
            .npm(&vanilla, &f.dir("vanilla-cache"), WITH_SCRIPTS)
            .output()
            .unwrap();
        assert_ok(&npm, "vanilla npm ci");
        let hooked = project(&format!("{label}-hooked"), &allow_scripts);
        let out = f
            .hooked(
                &hooked,
                &f.dir("cache"),
                &f.dir("store"),
                WITH_SCRIPTS,
                NATIVE,
            )
            .output()
            .unwrap();
        assert_ok(&out, "hooked npm ci");
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{label}: {log}");
        let built = |dir: &Path| dir.join("node_modules/alias-pkg/built.txt").exists();
        assert_eq!(built(&hooked), built(&vanilla), "{label}: {log}");
        assert_same_install(&vanilla, &hooked, label);
        assert_eq!(messages(&log), messages(&stderr_str(&npm)), "{label}");
    }
}
