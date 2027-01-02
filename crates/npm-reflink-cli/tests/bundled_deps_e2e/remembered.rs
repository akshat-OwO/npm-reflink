use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use super::*;

const NOTICE: &str = "a message from the registry";
const SAVED: &str = "npm answer: saved";
const CONFIRMED: &str = "npm answer: confirmed";
const NOT_CONFIRMED: &str = "npm resolves again: ";

#[test]
fn a_tag_that_only_a_bundled_package_satisfies_is_checked_as_npm_does() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let newest_last = || bundling_host("latest", &["1.0.0", "1.1.0"]);
    let pkg = json!({
        "name": "app",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": { "host": "1.0.0" },
    });
    let both = SideBySide::new(&newest_last(), &pkg);
    let registry = both.registry.server.url("/");
    both.write(
        ".npmrc",
        &format!("registry={registry}\nfetch-retry-mintimeout=1\n"),
    );
    let workspace = |dependencies: Value| {
        json!({ "name": "ws", "version": "1.0.0", "dependencies": dependencies }).to_string()
    };
    both.write("packages/ws/package.json", &workspace(json!({})));

    both.install(&["install"], "post-resolve fast-path: status=done");
    both.install(&["install"], SAVED);
    both.install(&["install"], CONFIRMED);
    both.install(&["ci"], SAVED);
    both.install(&["ci"], CONFIRMED);

    both.registry
        .serve(&bundling_host("latest", &["1.1.0", "1.0.0"]));
    let moved = format!("{NOT_CONFIRMED}its answer changed or came with a message");
    both.install(&["install"], &moved);
    let interrupted = format!("node_modules.npm-reflink-old-{}-1", finished_process());
    both.write(&format!("{interrupted}/file"), "");
    for path in [moved.as_str(), "resolves `part` again"] {
        let rejected = both.install(&["ci"], path);
        assert!(!both.hooked.join(&interrupted).exists());
        assert!(!rejected.status.success(), "npm rejects the lockfile");
        assert!(!stderr_str(&rejected).contains(SAVED));
    }
    both.registry.serve(&newest_last());
    both.install(&["install"], SAVED);
    both.install(&["ci"], SAVED);

    both.registry.fail();
    let failed = both.install(&["ci"], &format!("{NOT_CONFIRMED}E503"));
    assert!(
        !failed.status.success(),
        "npm needs the registry to check the tag"
    );
    both.registry.serve(&newest_last());
    both.registry.notify(true);
    let noticed = both.install(&["ci"], &moved);
    assert_eq!(stderr_str(&noticed).matches(NOTICE).count(), 1);
    both.registry.notify(false);
    both.install(&["ci"], SAVED);

    both.write_npmrc("legacy-peer-deps=true\n");
    both.install(&["ci"], &format!("{NOT_CONFIRMED}its config changed"));
    both.write(
        "packages/ws/package.json",
        &workspace(json!({ "other": "1.0.0" })),
    );
    both.install(&["install"], "post-resolve fast-path: status=done");
    both.install(&["ci"], &format!("{NOT_CONFIRMED}the project changed"));
    both.install(&["ci"], CONFIRMED);
}

#[test]
fn a_saved_answer_never_keeps_shared_files_once_hardlinks_are_off() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let pkg = json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": { "host": "1.0.0", "other": "1.0.0" },
    });
    let mut published = bundling_host("latest", &["1.0.0", "1.1.0"]);
    published.retain(|package| package.name != "other");
    published.push(package("other", "1.0.0", json!({ INDEX_JS: "" })));
    let mut both = SideBySide::new(&published, &pkg);
    both.install(&["install"], "post-resolve fast-path: status=done");
    both.install(&["install"], SAVED);
    both.install(&["install"], CONFIRMED);
    both.install(&["ci"], SAVED);
    both.install(&["ci"], CONFIRMED);
    assert!(both.shares_files() || !cfg!(target_os = "linux"));

    both.hardlinks = "0";
    for (args, path, confirms) in [
        (["install"], "post-resolve fast-path: status=noop", false),
        (["install"], "post-resolve fast-path: status=noop", false),
        (["ci"], CONFIRMED, true),
        (["install"], "post-resolve fast-path: status=noop", false),
    ] {
        let out = both.install(&args, path);
        let stderr = stderr_str(&out);
        assert_eq!(stderr.contains(CONFIRMED), confirms, "{args:?}: {stderr}");
        assert!(!both.shares_files(), "{args:?}: {stderr}");
    }
}

#[test]
fn a_package_only_the_replaced_bundled_version_needs_is_installed_as_npm_does() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let serving = |latest: &'static str| {
        let mut published = bundling_host("latest", &["1.0.0", "1.1.0"]);
        let needs = [
            (
                "1.0.0",
                json!({ "optionalDependencies": { "other": "1.0.0" } }),
            ),
            ("1.1.0", json!({})),
        ];
        published.retain(|package| package.name != "part");
        published.extend(needs.map(|(version, fields)| package("part", version, fields)));
        published.sort_by_key(|package| package.version == latest);
        published
    };
    let pkg = |dependencies: Value| json!({ "name": "app", "version": "1.0.0", "dependencies": dependencies });
    let with_other = pkg(json!({ "host": "1.0.0", "other": "1.0.0" }));
    let both = SideBySide::new(&serving("1.1.0"), &with_other);
    both.install(&["install"], "post-resolve fast-path: status=done added=2");
    both.write("package.json", &pkg(json!({ "host": "1.0.0" })).to_string());
    both.install(
        &["install"],
        "post-resolve fast-path: status=done added=0 changed=0 removed=1",
    );

    both.registry.serve(&serving("1.0.0"));
    both.install(&["install"], "npm put bundled packages back");
    both.install(&["install"], "post-resolve fast-path: status=noop");
    both.registry.serve(&serving("1.1.0"));
    both.install(&["install"], "post-resolve fast-path: status=");
}

#[test]
fn bundled_packages_a_workspace_needs_lose_the_extraneous_mark_as_in_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let mut published = bundling_host("latest", &["1.1.0", "1.0.0"]);
    published.extend([
        Published {
            name: "keeper",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "other": "1.0.0" },
                "bundleDependencies": ["other"],
            }),
            bundled: &[("other", "1.0.0")],
        },
        package("keeper", "2.0.0", json!({})),
    ]);
    let pkg = json!({
        "name": "app",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": { "host": "1.0.0", "keeper": "2.0.0" },
    });
    let both = SideBySide::new(&published, &pkg);
    let workspace = json!({
        "name": "ws",
        "version": "1.0.0",
        "dependencies": { "keeper": "1.0.0" },
        "scripts": { "prepare": "node -e 0" },
    });
    both.write("packages/ws/package.json", &workspace.to_string());
    both.install(&["install"], "post-resolve fast-path: ");

    let unmarked =
        "packages/ws/node_modules/keeper/node_modules/other\": {\n      \"version\": \"1.0.0\",\n";
    let marked = format!("{unmarked}      \"extraneous\": true,\n");
    for file in ["package-lock.json", "node_modules/.package-lock.json"] {
        let saved = fs::read_to_string(both.vanilla.join(file)).unwrap();
        assert!(saved.contains(unmarked) && !saved.contains(&marked));
        both.write(file, &saved.replace(unmarked, &marked));
    }
    let out = both.install(&["install"], "npm put bundled packages back");
    assert!(stderr_str(&out).contains("reason=post-resolve-scripts"));
    let saved = fs::read_to_string(both.hooked.join("package-lock.json")).unwrap();
    assert!(saved.contains(unmarked) && !saved.contains(&marked));
}

#[test]
fn a_git_commit_that_only_a_bundled_package_satisfies_needs_no_server_once_it_is_copied() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let repos = TempDir::new().unwrap();
    let repo = fs::canonicalize(repos.path()).unwrap().join("part");
    let sha = replace_repository(&repo);
    let spec = format!("git+file://{}#{sha}", repo.display());
    let published = bundling_host(&spec, &["1.0.0"]);
    let project = |dependencies: Value| json!({ "name": "app", "version": "1.0.0", "dependencies": dependencies });
    let without_copy = SideBySide::new(&published, &project(json!({ "host": "1.0.0" })));
    let with_copy = SideBySide::new(
        &published,
        &project(json!({ "host": "1.0.0", "part": spec })),
    );
    for both in [&without_copy, &with_copy] {
        both.write_npmrc("allow-git=all\n");
        both.install(&["install"], "");
    }
    without_copy.install(&["ci"], "npm answer: not saved, this machine has no copy");
    with_copy.install(&["ci"], SAVED);
    with_copy.install(&["ci"], CONFIRMED);

    replace_repository(&repo);
    let failed = without_copy.install(&["ci"], "fallback: ");
    assert!(
        !failed.status.success(),
        "the commit is gone, and so is every copy"
    );
    let before = snapshot_tree(&with_copy.hooked.join("node_modules"));
    let installed = with_copy.npm_reflink(&["ci"]);
    assert_ok(&installed, "a removed commit with a copy");
    assert!(stderr_str(&installed).contains(CONFIRMED));
    assert_eq!(
        snapshot_tree(&with_copy.hooked.join("node_modules")),
        before
    );
}

#[test]
fn a_git_branch_and_a_url_that_only_a_bundled_package_satisfies_are_asked_for_again() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let repos = TempDir::new().unwrap();
    let repo = fs::canonicalize(repos.path()).unwrap().join("part");
    replace_repository(&repo);
    let elsewhere = Registry::start(&[package("part", "1.0.0", json!({}))]);
    let url = elsewhere.server.url("/part/-/part-1.0.0.tgz");
    let pkg = json!({ "name": "app", "version": "1.0.0", "dependencies": { "host": "1.0.0" } });
    let change_branch = || {
        fs::write(repo.join("added.js"), "").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "change"]);
    };
    let change_url = || {
        let changed = json!({ "description": "another file at the same URL" });
        elsewhere.serve(&[package("part", "1.0.0", changed)]);
    };
    let branch = format!("git+file://{}#main", repo.display());
    let changes: [(&str, &str, &dyn Fn()); 2] = [
        (&branch, "allow-git", &change_branch),
        (&url, "allow-remote", &change_url),
    ];
    for (spec, allow, change) in changes {
        let both = SideBySide::new(&bundling_host(spec, &["1.0.0"]), &pkg);
        both.write_npmrc(&format!("{allow}=all\n"));
        both.install(&["install"], "");
        both.install(&["ci"], SAVED);
        both.install(&["ci"], CONFIRMED);
        change();
        let changed = format!("{NOT_CONFIRMED}its answer changed or came with a message");
        both.install(&["ci"], &changed);
        if npm_major_version() >= Some(12) {
            both.write_npmrc(&format!("{allow}=none\n"));
            let refused = both.install(&["ci"], "fallback: ");
            assert!(!refused.status.success(), "npm 12 refuses `{spec}`");
        }
    }
}

fn finished_process() -> u32 {
    let mut child = std::process::Command::new("node")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child.wait().unwrap();
    child.id()
}

pub(super) fn package(name: &'static str, version: &'static str, fields: Value) -> Published {
    Published {
        name,
        version,
        fields,
        bundled: &[],
    }
}

fn bundling_host(part: &str, part_versions: &[&'static str]) -> Vec<Published> {
    let mut published = vec![
        Published {
            name: "host",
            version: "1.0.0",
            fields: json!({
                "dependencies": { "user": "1.0.0" },
                "bundleDependencies": ["user"],
            }),
            bundled: if part_versions.len() > 1 {
                &[("user", "1.0.0"), ("part", "1.1.0")]
            } else {
                &[("user", "1.0.0"), ("part", "1.0.0")]
            },
        },
        package("user", "1.0.0", json!({ "dependencies": { "part": part } })),
        package("other", "1.0.0", json!({})),
    ];
    published.extend(
        part_versions
            .iter()
            .map(|version| package("part", version, json!({}))),
    );
    published
}

pub(super) fn replace_repository(repo: &Path) -> String {
    if repo.exists() {
        npm_reflink_testing::remove_tree(repo).unwrap();
    }
    fs::create_dir_all(repo).unwrap();
    let nonce = TempDir::new().unwrap();
    let part = json!({ "name": "part", "version": "1.0.0", "license": "MIT" });
    fs::write(repo.join("package.json"), part.to_string()).unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["add", "."]);
    git(
        repo,
        &["commit", "-q", "-m", &nonce.path().display().to_string()],
    );
    git(repo, &["rev-parse", "HEAD"])
}

pub(super) struct Registry {
    server: LocalTarballRegistry,
    routes: Arc<Mutex<Option<Routes>>>,
    notifies: Arc<AtomicBool>,
}

impl Registry {
    fn start(published: &[Published]) -> Self {
        let routes: Arc<Mutex<Option<Routes>>> = Arc::default();
        let notifies = Arc::new(AtomicBool::new(false));
        let (served, notified) = (Arc::clone(&routes), Arc::clone(&notifies));
        let server = LocalTarballRegistry::serve_http(|_| {
            move |path: &str, _: &str| match &*served.lock().unwrap() {
                Some(routes) => routes.get(path).map(|body| {
                    let mut reply = HttpReply::ok("application/json", body.clone());
                    if notified.load(Ordering::Relaxed) {
                        reply.headers.push(("npm-notice", NOTICE.to_owned()));
                        reply.headers.push(("cache-control", "no-store".to_owned()));
                    }
                    reply
                }),
                None => Some(HttpReply::status("503 Service Unavailable")),
            }
        });
        let registry = Self {
            server,
            routes,
            notifies,
        };
        registry.serve(published);
        registry
    }

    fn serve(&self, published: &[Published]) {
        *self.routes.lock().unwrap() = Some(routes_of(&self.server.url(""), published));
    }

    fn notify(&self, notifies: bool) {
        self.notifies.store(notifies, Ordering::Relaxed);
    }

    fn fail(&self) {
        *self.routes.lock().unwrap() = None;
    }
}

pub(super) struct SideBySide {
    work: TempDir,
    registry: Registry,
    hook: PathBuf,
    pub(super) vanilla: PathBuf,
    pub(super) hooked: PathBuf,
    hardlinks: &'static str,
}

impl SideBySide {
    pub(super) fn new(published: &[Published], pkg: &Value) -> Self {
        let work = TempDir::new().unwrap();
        for folder in ["scratch", "home"] {
            fs::create_dir_all(work.path().join(folder)).unwrap();
        }
        let hook = write_isolated_hook(&work.path().join("home"));
        let registry = Registry::start(published);
        let project = |name: &str| make_project(&work.path().join(name), &registry.server, pkg);
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        Self {
            work,
            registry,
            hook,
            vanilla,
            hooked,
            hardlinks: "1",
        }
    }

    fn shares_files(&self) -> bool {
        snapshot_tree(&self.hooked.join("node_modules"))
            .values()
            .any(|entry| {
                matches!(
                    entry,
                    TreeEntry::File {
                        linked_outside: true,
                        ..
                    }
                )
            })
    }

    pub(super) fn write(&self, file: &str, contents: &str) {
        for project in [&self.vanilla, &self.hooked] {
            let path = project.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    pub(super) fn write_npmrc(&self, more: &str) {
        let registry = self.registry.server.url("/");
        self.write(
            ".npmrc",
            &format!("registry={registry}\nfetch-retries=0\n{more}"),
        );
    }

    fn npm_reflink(&self, args: &[&str]) -> Output {
        let at = |name: &str| self.work.path().join(name);
        hooked_npm_cmd(
            &self.hooked,
            &at("scratch"),
            &at("hooked-cache"),
            &at("store"),
            &self.hook,
            true,
        )
        .env("NPM_REFLINK_HARDLINKS", self.hardlinks)
        .args(args)
        .output()
        .unwrap()
    }

    pub(super) fn install(&self, args: &[&str], path: &str) -> Output {
        let at = |name: &str| self.work.path().join(name);
        let npm = isolated_npm_cmd(&self.vanilla, &at("scratch"), &at("vanilla-cache"))
            .args(args)
            .output()
            .unwrap();
        let out = self.npm_reflink(args);
        let stderr = stderr_str(&out);
        let case = format!("{args:?}, expecting `{path}`:\n{stderr}");
        assert!(stderr.contains(path), "{case}");
        assert_eq!(out.status.code(), npm.status.code(), "{case}");
        let name = |stderr: String| stderr.replace("/vanilla", "/hooked");
        assert_eq!(
            npm_error_lines(&stderr),
            npm_error_lines(&name(stderr_str(&npm))),
            "{case}"
        );
        assert_eq!(npm_summary(&out), npm_summary(&npm), "{case}");
        assert_saves_match(&case, &self.vanilla, &self.hooked);
        out
    }
}
