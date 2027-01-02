use super::*;

const PACKUMENT: &str = "/wanted";
const TARBALL: &str = "/wanted/-/wanted-1.0.0.tgz";
const WITH_NPMS_RETRIES: usize = 3;
const ONCE_MORE: &str = "asking once more";
const DOWNLOADING: &str = "post-resolve fast-path: downloading";

const RETRIES: [(&str, &str); 3] = [
    ("npm_config_fetch_retries", "2"),
    ("npm_config_fetch_retry_mintimeout", "10"),
    ("npm_config_fetch_retry_maxtimeout", "100"),
];

#[cfg(test)]
#[derive(Clone, Copy)]
struct Failure {
    path: &'static str,
    times: usize,
    reply: fn() -> HttpReply,
}

#[cfg(test)]
impl Failure {
    fn lasting(path: &'static str) -> Self {
        Self {
            path,
            times: usize::MAX,
            reply: || HttpReply::status("503 Service Unavailable"),
        }
    }
}

#[cfg(test)]
struct Installs {
    npm: Output,
    npm_requests: usize,
    hooked: Output,
    hooked_requests: usize,
    projects: [PathBuf; 2],
}

#[cfg(test)]
struct FailingRegistry {
    scratch: TempDir,
    registry: LocalTarballRegistry,
    requests: Arc<Mutex<usize>>,
    lockfile: String,
}

#[cfg(test)]
impl FailingRegistry {
    fn new(failure: Failure) -> Self {
        let requests = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&requests);
        let manifest = json!({ "name": "wanted", "version": "1.0.0" });
        let (tgz, integrity) =
            build_tgz(&[("package.json", manifest.to_string().as_bytes(), 0o644)]);
        let registry = LocalTarballRegistry::serve_http(|base| {
            let mut published = manifest.clone();
            published["dist"] = json!({
                "tarball": format!("{base}{TARBALL}"),
                "integrity": integrity.to_sri(),
            });
            let packument = json!({
                "name": "wanted",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": published },
            });
            move |path: &str, _head: &str| {
                if path == failure.path {
                    let mut requests = counted.lock().unwrap();
                    *requests += 1;
                    if *requests <= failure.times {
                        return Some((failure.reply)());
                    }
                }
                match path {
                    PACKUMENT => Some(HttpReply::ok(
                        "application/json",
                        packument.to_string().into_bytes(),
                    )),
                    TARBALL => Some(HttpReply::ok("application/octet-stream", tgz.clone())),
                    _ => None,
                }
            }
        });
        let lockfile = json!({
            "name": "failed-requests",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "failed-requests",
                    "version": "1.0.0",
                    "dependencies": { "wanted": "1.0.0" },
                },
                "node_modules/wanted": {
                    "version": "1.0.0",
                    "resolved": registry.url(TARBALL),
                    "integrity": integrity.to_sri(),
                },
            },
        });
        Self {
            scratch: TempDir::new().unwrap(),
            registry,
            requests,
            lockfile: lockfile.to_string(),
        }
    }

    fn project(&self, label: &str, locked: bool) -> PathBuf {
        let dir = self.scratch.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        let npmrc = format!("registry={}/\n", self.registry.url(""));
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        let manifest = json!({
            "name": "failed-requests",
            "version": "1.0.0",
            "dependencies": { "wanted": "1.0.0" },
        });
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        if locked {
            fs::write(dir.join("package-lock.json"), &self.lockfile).unwrap();
        }
        dir
    }

    fn run(&self, cmd: &mut Command, command: &str) -> (Output, usize) {
        *self.requests.lock().unwrap() = 0;
        let out = cmd
            .args([command, "--no-audit", "--no-fund"])
            .envs(RETRIES)
            .output()
            .unwrap();
        (out, *self.requests.lock().unwrap())
    }

    fn install(&self, command: &str, env: &[(&str, &str)]) -> Installs {
        let scratch = self.scratch.path();
        let projects = ["vanilla", "hooked"].map(|label| self.project(label, command == "ci"));
        let (npm, npm_requests) = self.run(
            &mut isolated_npm_cmd(&projects[0], scratch, &scratch.join("vanilla-cache")),
            command,
        );
        let hook = write_isolated_hook(&scratch.join("home"));
        let (hooked, hooked_requests) = self.run(
            hooked_npm_cmd(
                &projects[1],
                scratch,
                &scratch.join("hooked-cache"),
                &scratch.join("store"),
                &hook,
                true,
            )
            .env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
            .envs(env.iter().copied()),
            command,
        );
        Installs {
            npm,
            npm_requests,
            hooked,
            hooked_requests,
            projects,
        }
    }
}

#[cfg(test)]
impl Installs {
    fn assert_fail_alike(&self, npm_requests: usize, requests_before_npm: usize) {
        let [npm, hooked] = [&self.npm, &self.hooked].map(stderr_str);
        assert!(!self.npm.status.success(), "{npm}");
        assert_eq!(self.npm_requests, npm_requests, "{npm}");
        assert_eq!(
            self.hooked_requests,
            requests_before_npm + npm_requests,
            "{hooked}"
        );
        assert_eq!(
            self.hooked.status.code(),
            self.npm.status.code(),
            "{hooked}"
        );
        assert_eq!(npm_error_lines(&hooked), npm_error_lines(&npm), "{hooked}");
    }
}

#[test]
fn a_failed_tarball_prefetch_leaves_the_retries_to_npm() {
    if !assert_npm_available() {
        return;
    }
    FailingRegistry::new(Failure::lasting(TARBALL))
        .install("ci", &[("NPM_REFLINK_FAST_PATH", "0")])
        .assert_fail_alike(WITH_NPMS_RETRIES, 1);
}

#[test]
fn a_failed_packument_prefetch_leaves_the_retries_to_npm() {
    if !assert_npm_available() {
        return;
    }
    FailingRegistry::new(Failure::lasting(PACKUMENT))
        .install("install", &[])
        .assert_fail_alike(WITH_NPMS_RETRIES, 1);
}

#[test]
fn the_fast_path_asks_once_more_for_a_tarball_the_registry_failed_to_send() {
    if !assert_npm_available() {
        return;
    }
    let lasting = Failure::lasting(TARBALL);
    FailingRegistry::new(lasting)
        .install("install", &[])
        .assert_fail_alike(WITH_NPMS_RETRIES, 2);

    let registry = FailingRegistry::new(Failure {
        times: 1,
        ..lasting
    });
    let installs = registry.install("install", &[]);
    let err = stderr_str(&installs.hooked);
    assert_ok(&installs.npm, "npm after one failed request");
    assert_ok(&installs.hooked, "npm-reflink after one failed request");
    assert!(err.contains("post-resolve fast-path: status=done"), "{err}");
    assert_eq!(installs.hooked_requests, installs.npm_requests, "{err}");
    let [vanilla, hooked] = &installs.projects;
    assert_project_parity(vanilla, hooked, &[], "after one failed request");
}

#[test]
fn a_tarball_that_is_missing_or_wrong_is_not_requested_again_by_the_fast_path() {
    if !assert_npm_available() {
        return;
    }
    let missing = || HttpReply::status("404 Not Found");
    let wrong = || HttpReply::ok("application/octet-stream", b"another tarball".to_vec());
    for reply in [missing as fn() -> HttpReply, wrong] {
        let installs = FailingRegistry::new(Failure {
            reply,
            ..Failure::lasting(TARBALL)
        })
        .install("install", &[]);
        let err = stderr_str(&installs.hooked);
        assert!(!err.contains(ONCE_MORE), "{err}");
        assert!(!err.contains(DOWNLOADING), "{err}");
        assert!(!installs.npm.status.success());
        assert_eq!(
            npm_error_lines(&err),
            npm_error_lines(&stderr_str(&installs.npm)),
            "{err}"
        );
        assert_eq!(installs.hooked.status.code(), installs.npm.status.code());
    }
}
