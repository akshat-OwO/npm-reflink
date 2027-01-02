use super::{
    certificates::{TlsProxy, npm_errors, self_signed, serve_tls},
    without_sha512::assert_same_install,
    *,
};

struct Sources {
    f: Fixture,
    proxy: TlsProxy,
    lockfile: String,
}

impl Sources {
    fn new() -> Self {
        let f = Fixture::new(vec![Pkg::plain("remote-pkg")], &[]);
        let proxy = serve_tls(&f, "remote", &self_signed());
        let mut sources = Self {
            f,
            proxy,
            lockfile: String::new(),
        };
        let locked = sources.project("locked", "");
        let out = sources
            .f
            .npm(&locked, &sources.f.dir("locked-cache"), INSTALL)
            .output()
            .unwrap();
        assert_ok(&out, "npm install");
        let lockfile = fs::read_to_string(locked.join("package-lock.json")).unwrap();
        for resolved in [
            r#""resolved": "file:vendor/root-pkg-1.0.0.tgz""#.to_owned(),
            r#""resolved": "file:packages/ws/ws-pkg-1.0.0.tgz""#.to_owned(),
            format!(r#""resolved": "{}""#, sources.remote_url()),
        ] {
            assert!(lockfile.contains(&resolved), "{resolved}: {lockfile}");
        }
        let remote = sources.f.pkg("remote-pkg");
        sources.lockfile = lockfile.replace(&remote.integrity.to_sri(), &remote.sha1().to_sri());
        assert_ne!(sources.lockfile, lockfile);
        sources.f.take_requests();
        sources
    }

    fn remote_url(&self) -> String {
        let path = self.f.pkg("remote-pkg").tarball_path();
        format!("https://127.0.0.1:{}{path}", self.proxy.port)
    }

    fn project(&self, label: &str, npmrc: &str) -> PathBuf {
        let dir = self.f.dir(&format!("projects/{label}"));
        let allows = if npm_major_version().unwrap_or(0) >= 12 {
            "allow-remote=all\n"
        } else {
            ""
        };
        let ws = dir.join("packages/ws");
        for folder in [&dir.join("vendor"), &ws] {
            fs::create_dir_all(folder).unwrap();
        }
        let write = |file: PathBuf, value: serde_json::Value| {
            fs::write(file, serde_json::to_string_pretty(&value).unwrap()).unwrap();
        };
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\nstrict-ssl=false\n{allows}{npmrc}",
                self.f.registry.url("")
            ),
        )
        .unwrap();
        write(
            dir.join("package.json"),
            serde_json::json!({
                "name": "tarball-sources", "version": "1.0.0", "workspaces": ["packages/*"],
                "dependencies": {
                    "remote-pkg": self.remote_url(),
                    "root-pkg": "file:./vendor/root-pkg-1.0.0.tgz",
                },
            }),
        );
        write(
            ws.join("package.json"),
            serde_json::json!({
                "name": "ws", "version": "1.0.0",
                "dependencies": {
                    "root-pkg": "file:../../vendor/root-pkg-1.0.0.tgz",
                    "ws-pkg": "file:ws-pkg-1.0.0.tgz",
                },
            }),
        );
        fs::write(
            dir.join("vendor/root-pkg-1.0.0.tgz"),
            Pkg::plain("root-pkg").tgz,
        )
        .unwrap();
        fs::write(ws.join("ws-pkg-1.0.0.tgz"), Pkg::plain("ws-pkg").tgz).unwrap();
        if !self.lockfile.is_empty() {
            fs::write(dir.join("package-lock.json"), &self.lockfile).unwrap();
        }
        dir
    }
}

const INSTALL: &[&str] = &["install", "--ignore-scripts", "--no-audit", "--no-fund"];

#[test]
fn tarballs_from_files_and_urls_install_as_npm_installs_them() {
    if !assert_npm_available() {
        return;
    }
    let s = Sources::new();
    let vanilla = s.project("vanilla", "");
    let out = s.f.npm(&vanilla, &s.f.dir("vanilla-cache"), CI).output();
    assert_ok(&out.unwrap(), "vanilla npm ci");
    let expected_requests = s.f.take_requests();

    let store = s.f.dir("store");
    let project = s.project("hooked", "");
    let cache = s.f.dir("cache");
    let hooked = |project: &Path, args: &[&str]| {
        let out = s.f.hooked(project, &cache, &store, args, &[]).output();
        let out = out.unwrap();
        assert_ok(&out, "hooked npm");
        let log = stderr_str(&out);
        assert!(!log.contains("hook fallback"), "{log}");
        log
    };
    let log = hooked(&project, CI);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(s.f.take_requests(), expected_requests, "{log}");
    assert_same_install(&vanilla, &project);

    let log = hooked(&project, INSTALL);
    assert!(log.contains("fast-path status=noop"), "{log}");
    assert_ok(
        &s.f.npm(&vanilla, &s.f.dir("vanilla-cache"), INSTALL)
            .output()
            .unwrap(),
        "vanilla npm install",
    );
    assert_same_install(&vanilla, &project);

    let installed = s.project("installed", "");
    let log = hooked(&installed, INSTALL);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(s.f.take_requests(), Vec::<String>::new(), "{log}");
    assert_same_install(&vanilla, &installed);

    fs::remove_file(project.join("vendor/root-pkg-1.0.0.tgz")).unwrap();
    let out =
        s.f.hooked(&project, &cache, &store, INSTALL, &[])
            .output()
            .unwrap();
    assert_ok(&out, "npm install without a tarball it has installed");
    assert_same_install(&vanilla, &project);
}

#[test]
fn tarballs_npm_refuses_fail_as_in_npm() {
    if !assert_npm_available() {
        return;
    }
    let s = Sources::new();
    let warm = s.project("warm", "");
    let store = s.f.dir("store");
    let out =
        s.f.hooked(&warm, &s.f.dir("cache"), &store, CI, &[])
            .output();
    assert_ok(&out.unwrap(), "hooked npm ci");

    let mut cases = vec![("changed", "", "EINTEGRITY"), ("missing", "", "ENOENT")];
    if active_npm_defines_allow_file() {
        cases.push(("no files", "allow-file=none\n", "EALLOWFILE"));
    }
    if active_npm_defines_allow_remote() {
        cases.push(("no urls", "allow-remote=none\n", "EALLOWREMOTE"));
    }
    for (case, npmrc, code) in cases {
        let project = |label: &str| {
            let dir = s.project(&format!("{case}-{label}"), npmrc);
            let tarball = dir.join("vendor/root-pkg-1.0.0.tgz");
            match case {
                "changed" => fs::write(tarball, Pkg::plain("other-pkg").tgz).unwrap(),
                "missing" => fs::remove_file(tarball).unwrap(),
                _ => {}
            }
            dir
        };
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        let v =
            s.f.npm(&vanilla, &s.f.dir(&format!("{case}-vanilla-cache")), CI)
                .output()
                .unwrap();
        let h =
            s.f.hooked(&hooked, &s.f.dir(&format!("{case}-cache")), &store, CI, &[])
                .output()
                .unwrap();
        let log = stderr_str(&h);
        let errors = |out: &std::process::Output, project: &Path| {
            let project = project.canonicalize().unwrap();
            npm_errors(out)
                .join("\n")
                .replace(project.to_str().unwrap(), "<project>")
        };
        let expected = errors(&v, &vanilla);
        assert!(expected.contains(code), "{case}: {expected}");
        assert_eq!(errors(&h, &hooked), expected, "{case}: {log}");
        assert_eq!(h.status.code(), v.status.code(), "{case}: {log}");
        assert!(!log.contains("fast-path status=done"), "{case}: {log}");
        assert_eq!(
            hooked.join("node_modules").exists(),
            vanilla.join("node_modules").exists(),
            "{case}"
        );
    }
}
