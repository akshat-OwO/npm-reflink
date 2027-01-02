use super::*;

const PACKUMENT: &str = "/wanted";
const TARBALL: &str = "/wanted/-/wanted-1.0.0.tgz";
const NPM_REQUESTS: usize = 3;
const ONE_PREFETCH: usize = 1;

const RETRIES: [(&str, &str); 3] = [
    ("npm_config_fetch_retries", "2"),
    ("npm_config_fetch_retry_mintimeout", "10"),
    ("npm_config_fetch_retry_maxtimeout", "100"),
];

#[cfg(test)]
struct FailingRegistry {
    scratch: TempDir,
    registry: LocalTarballRegistry,
    requests: Arc<Mutex<usize>>,
    lockfile: String,
}

#[cfg(test)]
impl FailingRegistry {
    fn new(failing: &'static str) -> Self {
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
                if path == failing {
                    *counted.lock().unwrap() += 1;
                    return Some(HttpReply::status("503 Service Unavailable"));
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

    fn assert_one_request_more_than_npm(&self, command: &str, env: &[(&str, &str)]) {
        let locked = command == "ci";
        let scratch = self.scratch.path();
        let (npm, npm_requests) = self.run(
            &mut isolated_npm_cmd(
                &self.project("vanilla", locked),
                scratch,
                &scratch.join("vanilla-cache"),
            ),
            command,
        );
        assert!(!npm.status.success(), "{}", stderr_str(&npm));
        assert_eq!(npm_requests, NPM_REQUESTS, "{}", stderr_str(&npm));

        let hook = write_isolated_hook(&scratch.join("home"));
        let (hooked, requests) = self.run(
            hooked_npm_cmd(
                &self.project("hooked", locked),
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
        let err = stderr_str(&hooked);
        assert_eq!(requests, ONE_PREFETCH + NPM_REQUESTS, "{err}");
        assert_eq!(hooked.status.code(), npm.status.code(), "{err}");
        assert_eq!(
            npm_error_lines(&err),
            npm_error_lines(&stderr_str(&npm)),
            "{err}"
        );
    }
}

#[test]
fn a_failed_tarball_prefetch_leaves_the_retries_to_npm() {
    if !assert_npm_available() {
        return;
    }
    FailingRegistry::new(TARBALL)
        .assert_one_request_more_than_npm("ci", &[("NPM_REFLINK_FAST_PATH", "0")]);
}

#[test]
fn a_failed_packument_prefetch_leaves_the_retries_to_npm() {
    if !assert_npm_available() {
        return;
    }
    FailingRegistry::new(PACKUMENT).assert_one_request_more_than_npm("install", &[]);
}
