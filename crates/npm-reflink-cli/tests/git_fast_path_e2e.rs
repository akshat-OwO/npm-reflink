//! Fast-Path Install of Git dependencies, end to end: real npm with `hook.cjs`, local Git
//! repositories, a local registry, and an isolated Package Store. Every install is compared with
//! plain npm byte for byte.

#[cfg(test)]
mod common;

#[cfg(test)]
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[cfg(test)]
#[cfg(unix)]
use common::*;
#[cfg(test)]
#[cfg(unix)]
use serde_json::json;

#[cfg(test)]
#[cfg(unix)]
fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// npm's `warn` lines, which hold the unreviewed install scripts report.
#[cfg(test)]
#[cfg(unix)]
fn npm_warnings(out: &Output) -> Vec<String> {
    stderr_str(out)
        .lines()
        .filter(|line| line.starts_with("npm warn"))
        .map(str::to_owned)
        .collect()
}

/// Asserts `actual` matches the vanilla project: the same `node_modules` tree (contents, modes,
/// symlinks), and byte-identical `package.json`, `package-lock.json`, and Hidden Lockfile.
#[cfg(test)]
#[cfg(unix)]
fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&actual.join("node_modules")),
        false,
    );
    for file in [
        "package.json",
        "package-lock.json",
        "node_modules/.package-lock.json",
    ] {
        assert_eq!(
            fs::read_to_string(actual.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file} differs from vanilla npm in `{}`",
            actual.display()
        );
    }
}

/// Gives every directory under `dir` write permission back, so it can be removed: Store Entry
/// directories are read-only.
#[cfg(test)]
#[cfg(unix)]
fn make_removable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            make_removable(&entry.path());
        }
    }
}

/// Deletes every Store Entry whose `package.json` names `name`, and returns how many there were.
#[cfg(test)]
#[cfg(unix)]
fn remove_store_entries_named(store: &Path, name: &str) -> usize {
    let mut removed = 0;
    for dir_rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards.flatten() {
            let Ok(entries) = fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let manifest =
                    fs::read_to_string(entry.path().join("package.json")).unwrap_or_default();
                let named = serde_json::from_str::<serde_json::Value>(&manifest)
                    .is_ok_and(|m| m["name"] == name);
                if named {
                    make_removable(&shard.path());
                    fs::remove_dir_all(entry.path()).unwrap();
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// A registry with `reg-dep@1.0.0`, which the Git dependency `git-tool` depends on.
#[cfg(test)]
#[cfg(unix)]
fn start_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let manifest = json!({ "name": "reg-dep", "version": "1.0.0", "license": "MIT" });
        let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
        let (tgz, integrity) = build_tgz(&[
            ("package.json", &package_json, 0o644),
            ("index.js", b"module.exports = 'reg';\n", 0o644),
        ]);
        let tarball = "/reg-dep/-/reg-dep-1.0.0.tgz";
        let mut version = manifest;
        version["dist"] = json!({
            "tarball": format!("{base}{tarball}"),
            "integrity": integrity.to_sri(),
        });
        let packument = json!({
            "name": "reg-dep",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": version },
        });
        BTreeMap::from([
            (tarball.to_owned(), tgz),
            (
                "/reg-dep".to_owned(),
                serde_json::to_vec(&packument).unwrap(),
            ),
        ])
    })
}

/// Two Git dependencies and everything that serves them without the network:
/// - `git-tool`, a `git+file:` repository whose `prepare` builds a bin, with a `postinstall` and
///   a registry dependency of its own;
/// - `hosted`, `github:fixture/hosted#<sha>`: a private GitHub repository as npm sees it. The
///   host's tarball answers 404 (`CODELOAD_STUB`), so pacote clones, from a local bare
///   repository through `insteadOf`. Its `extra.txt` is `export-ignore`d, so the tarball and a
///   clone hold different files.
#[cfg(test)]
#[cfg(unix)]
struct Fixture {
    tmp: tempfile::TempDir,
    registry: LocalTarballRegistry,
    hook: PathBuf,
    store: PathBuf,
    package_json: String,
    git_config: PathBuf,
    archive: PathBuf,
    codeload_log: PathBuf,
    prepare_marker: PathBuf,
    path_without_git: String,
    vanilla_options: String,
    hooked_options: String,
    /// The npm cache every hooked install uses, emptied first: npm passes its path to the
    /// `npm install` that prepares a Git dependency, so it is part of the Git Memo key.
    hooked_cache: PathBuf,
}

/// How an install reaches the host and `git`.
#[cfg(test)]
#[cfg(unix)]
#[derive(Clone, Copy)]
struct Net {
    /// The host serves the repository's tarball instead of a 404.
    tarball: bool,
    /// `git` works.
    git: bool,
}

#[cfg(test)]
#[cfg(unix)]
const PRIVATE: Net = Net {
    tarball: false,
    git: true,
};
#[cfg(test)]
#[cfg(unix)]
const OFFLINE: Net = Net {
    tarball: false,
    git: false,
};

#[cfg(test)]
#[cfg(unix)]
impl Drop for Fixture {
    fn drop(&mut self) {
        make_removable(self.tmp.path());
    }
}

#[cfg(test)]
#[cfg(unix)]
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let registry = start_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let repos = tmp.path().join("repos");
        fs::create_dir_all(&repos).unwrap();
        let tool = bare_git_dependency(
            &repos,
            "git-tool",
            &[
                (
                    "package.json",
                    r#"{
  "name": "git-tool",
  "version": "1.0.0",
  "bin": { "git-tool": "dist/cli.js" },
  "files": ["dist", "post.js"],
  "dependencies": { "reg-dep": "^1.0.0" },
  "scripts": {
    "prepare": "node build.js",
    "postinstall": "node post.js"
  }
}
"#,
                ),
                (
                    "build.js",
                    "const fs = require('fs');\n\
                     fs.appendFileSync(process.env.GIT_PREP_MARKER, 'prepare\\n');\n\
                     if (process.env.GIT_PREP_FAIL) process.exit(1);\n\
                     if (process.env.GIT_PREP_FAIL_IF && fs.existsSync(process.env.GIT_PREP_FAIL_IF)) process.exit(1);\n\
                     if (process.env.GIT_PREP_HOLD) { fs.writeFileSync(process.env.GIT_PREP_HOLD, ''); const until = Date.now() + 60000; const release = process.env.GIT_PREP_RELEASE; while (Date.now() < until && !(release && fs.existsSync(release))) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 50); }\n\
                     fs.mkdirSync('dist', { recursive: true });\n\
                     fs.writeFileSync('dist/cli.js', '#!/usr/bin/env node\\nconsole.log(1);\\n', { mode: 0o755 });\n",
                ),
                (
                    "post.js",
                    "const env = process.env;\n\
                     require('fs').writeFileSync('built.txt', \
                     `${env.npm_package_resolved} ${env.npm_package_integrity}\\n`);\n",
                ),
                (".gitignore", "dist\nnode_modules\n"),
            ],
        );
        let hosted = bare_git_dependency(
            &repos,
            "hosted",
            &[
                (
                    "package.json",
                    "{\"name\":\"hosted\",\"version\":\"1.0.0\"}\n",
                ),
                ("index.js", "module.exports = 'hosted';\n"),
                // The host's tarball leaves this out; a clone keeps it.
                ("extra.txt", "only in a clone\n"),
                (".gitattributes", "extra.txt export-ignore\n"),
            ],
        );
        let sha = hosted.rsplit('#').next().unwrap().to_owned();
        let bare = repos.join("hosted.git");
        let archive = tmp.path().join("codeload.tgz");
        git(
            &bare,
            &[
                "archive",
                "--format=tar.gz",
                &format!("--prefix=hosted-{sha}/"),
                "-o",
                archive.to_str().unwrap(),
                &sha,
            ],
        );
        let git_config = tmp.path().join("gitconfig");
        fs::write(
            &git_config,
            format!(
                "[url \"file://{}\"]\n\tinsteadOf = https://github.com/fixture/hosted.git\n\
                 \tinsteadOf = ssh://git@github.com/fixture/hosted.git\n\
                 \tinsteadOf = git@github.com:fixture/hosted.git\n",
                bare.display()
            ),
        )
        .unwrap();
        let stub = tmp.path().join("codeload-stub.cjs");
        fs::write(&stub, CODELOAD_STUB).unwrap();
        let vanilla_options = node_options_for_hook(&stub);
        let hooked_options = format!("{} {vanilla_options}", node_options_for_hook(&hook));
        let package_json = format!(
            "{{\n  \"name\": \"git-fast-path\",\n  \"version\": \"1.0.0\",\n  \
             \"dependencies\": {{\n    \"git-tool\": \"{tool}\",\n    \
             \"hosted\": \"github:fixture/hosted#{sha}\"\n  }}\n}}\n"
        );
        Self {
            path_without_git: path_without_git(&tmp.path().join("no-git")),
            store: tmp.path().join("store"),
            codeload_log: tmp.path().join("codeload.log"),
            prepare_marker: tmp.path().join("prepare-runs.log"),
            hooked_cache: tmp.path().join("hooked-npm-cache"),
            tmp,
            registry,
            hook,
            package_json,
            git_config,
            archive,
            vanilla_options,
            hooked_options,
        }
    }

    /// A project depending on both Git dependencies. `allow_git` adds `allow-git=all` on npm 12,
    /// which refuses Git dependencies by default.
    fn project(&self, name: &str, allow_git: bool) -> PathBuf {
        let dir = self.tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut npmrc = format!("registry={}/\n", self.registry.url(""));
        if allow_git && npm_major_version().unwrap_or(0) >= 12 {
            npmrc.push_str("allow-git=all\n");
        }
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        fs::write(dir.join("package.json"), &self.package_json).unwrap();
        dir
    }

    fn env(&self, cmd: &mut Command, net: Net) {
        cmd.env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_PREP_MARKER", &self.prepare_marker)
            .env("FAKE_CODELOAD_LOG", &self.codeload_log)
            .env("FAKE_CODELOAD_TARBALL", &self.archive);
        if !net.tarball {
            cmd.env("FAKE_CODELOAD_STATUS", "404");
        }
        if !net.git {
            cmd.env("PATH", &self.path_without_git);
        }
    }

    fn vanilla_cmd(&self, project: &Path, args: &[&str]) -> Command {
        self.vanilla_net_cmd(project, args, PRIVATE)
    }

    fn vanilla_net_cmd(&self, project: &Path, args: &[&str], net: Net) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.tmp.path(), &project.with_extension("cache"));
        self.env(&mut cmd, net);
        cmd.env("NODE_OPTIONS", &self.vanilla_options).args(args);
        cmd
    }

    fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let out = self.vanilla_cmd(project, args).output().unwrap();
        assert_ok(&out, "vanilla npm");
        out
    }

    fn hooked_cmd(&self, project: &Path, net: Net, env: &[(&str, &str)]) -> Command {
        let _ = fs::remove_dir_all(&self.hooked_cache);
        let mut cmd = hooked_npm_cmd(
            project,
            self.tmp.path(),
            &self.hooked_cache,
            &self.store,
            &self.hook,
            true,
        );
        self.env(&mut cmd, net);
        cmd.env("NODE_OPTIONS", &self.hooked_options);
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd.arg("ci");
        cmd
    }

    fn hooked(&self, project: &Path, net: Net, env: &[(&str, &str)]) -> Output {
        let out = self.hooked_cmd(project, net, env).output().unwrap();
        assert_ok(&out, "hooked npm ci");
        out
    }

    fn prepare_runs(&self) -> usize {
        fs::read_to_string(&self.prepare_marker)
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Requests for the host's tarball since the last call.
    fn codeload_requests(&self) -> usize {
        let n = fs::read_to_string(&self.codeload_log)
            .unwrap_or_default()
            .lines()
            .count();
        let _ = fs::remove_file(&self.codeload_log);
        n
    }

    fn copy_lockfile(&self, from: &Path, to: &Path) {
        fs::copy(from.join("package-lock.json"), to.join("package-lock.json")).unwrap();
    }
}

/// Cases that need only the lockfile can skip a second clone and prepare in `npm ci`.
#[cfg(test)]
#[cfg(unix)]
fn vanilla_lockfile(f: &Fixture, name: &str) -> PathBuf {
    let vanilla = f.project(name, true);
    f.vanilla(&vanilla, &["install"]);
    f.codeload_requests();
    vanilla
}

/// Capture a separate clean install when the test compares trees, scripts or output.
#[cfg(test)]
#[cfg(unix)]
fn vanilla_reference(f: &Fixture, name: &str) -> (PathBuf, Output) {
    let vanilla = vanilla_lockfile(f, name);
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    let out = f.vanilla(&vanilla, &["ci"]);
    f.codeload_requests();
    (vanilla, out)
}

#[cfg(test)]
#[cfg(unix)]
fn skip() -> bool {
    !assert_npm_available() || !git_available()
}

/// A warm install of a project with Git dependencies takes the Fast-Path: no `git`, no
/// `prepare`, one request to the host, and the result plain npm writes.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependencies_take_the_fast_path_once_recorded() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let (vanilla, vanilla_out) = vanilla_reference(&f, "vanilla");
    let lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
    let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
    // npm records the digest of the tarball it packed for a hosted repository only, and
    // `npm ci` warns that it skips checking it.
    for (path, prefix, integrity) in [
        ("node_modules/git-tool", "git+file://", false),
        (
            "node_modules/hosted",
            "git+ssh://git@github.com/fixture/hosted.git#",
            true,
        ),
    ] {
        let entry = &lock["packages"][path];
        assert!(
            entry["resolved"].as_str().unwrap().starts_with(prefix),
            "{entry}"
        );
        assert_eq!(entry.get("integrity").is_some(), integrity, "{entry}");
    }
    assert!(
        npm_warnings(&vanilla_out).contains(
            &"npm warn skipping integrity check for git dependency \
              ssh://git@github.com/fixture/hosted.git"
                .to_owned()
        ),
        "{}",
        stderr_str(&vanilla_out)
    );
    let runs_per_install = f.prepare_runs() / 2;
    assert!(runs_per_install > 0, "npm never ran `prepare`");

    // An empty store with `NPM_REFLINK_PREFETCH=0`: the Fast-Path falls back before it builds
    // a key, and npm clones and prepares. The Extract Hook records both results. (With the
    // prefetch on, the Fast-Path prepares them itself; see
    // `git_dependencies_without_a_usable_record_are_prepared`.)
    let first = f.project("first", true);
    f.copy_lockfile(&vanilla, &first);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&first, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]));
    assert!(
        log.contains("hook fallback: status=fallback reason=git-miss: no Git Memo record"),
        "{log}"
    );
    assert!(!log.contains("hook git keys"), "{log}");
    assert_eq!(count(&log, "hook git miss (not-recorded)"), 2, "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    wait_for_git_records(&f.store, 2);
    assert_eq!(git_record_count(&f.store), 2, "{log}");
    assert_project_matches(&vanilla, &first);
    f.codeload_requests();

    // With the records: the Fast-Path, with a `git` that fails and nothing in npm's cache. The
    // host is asked once, as pacote would, to learn the hosted dependency's source.
    let warm = f.project("warm", true);
    f.copy_lockfile(&vanilla, &warm);
    let before = f.prepare_runs();
    let out = f.hooked(&warm, OFFLINE, &[]);
    let log = stderr_str(&out);
    assert!(log.contains("hook git keys: 2 in "), "{log}");
    assert!(log.contains("hook git probes: 1 in "), "{log}");
    // Two runs: the first answers `git`; one session run answers `git` again, then
    // `git_probe` and `done` with the keys and the probed source.
    assert_eq!(count(&log, "fast-path status=git "), 2, "{log}");
    assert_eq!(count(&log, "fast-path status=git-probe "), 1, "{log}");
    assert_eq!(count(&log, "fast-path status=done "), 1, "{log}");
    assert!(
        log.contains("hook git session: 3 answers from one fast-path run"),
        "{log}"
    );
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert!(!log.contains("git disabled"), "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "{log}");
    assert_project_matches(&vanilla, &warm);
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    // The `postinstall` follows the Script Policy: it runs before npm 12, and sees what npm
    // passes for a Git dependency.
    let built = |p: &Path| fs::read_to_string(p.join("node_modules/git-tool/built.txt")).ok();
    assert_eq!(built(&warm), built(&vanilla));
    if npm_major_version().unwrap_or(0) < 12 {
        let text = built(&warm).unwrap();
        assert!(
            text.starts_with("git+file://") && text.ends_with(" null\n"),
            "{text}"
        );
        // The second warm install restores what the first one's `postinstall` built.
        let rebuilt = f.project("rebuilt", true);
        f.copy_lockfile(&vanilla, &rebuilt);
        let log = stderr_str(&f.hooked(&rebuilt, OFFLINE, &[]));
        assert!(
            log.contains("hook build hit node_modules/git-tool"),
            "{log}"
        );
        assert_project_matches(&vanilla, &rebuilt);
        f.codeload_requests();
    }

    // `npm install` on the installed tree: nothing to do, and no key or probe needed.
    let mut install = hooked_npm_cmd(
        &warm,
        f.tmp.path(),
        &f.hooked_cache,
        &f.store,
        &f.hook,
        true,
    );
    f.env(&mut install, OFFLINE);
    install
        .env("NODE_OPTIONS", &f.hooked_options)
        .arg("install");
    let out = install.output().unwrap();
    assert_ok(&out, "hooked npm install");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=noop "), "{log}");
    assert!(!log.contains("hook git keys"), "{log}");
    assert_eq!(f.codeload_requests(), 0, "{log}");
    assert_project_matches(&vanilla, &warm);

    // npm 12 refuses Git dependencies unless `allow-git` lets it; so does the Fast-Path.
    if npm_major_version().unwrap_or(0) >= 12 {
        let refused = f.project("refused", false);
        f.copy_lockfile(&vanilla, &refused);
        let vanilla_out = f.vanilla_cmd(&refused, &["ci"]).output().unwrap();
        let out = f.hooked_cmd(&refused, OFFLINE, &[]).output().unwrap();
        let log = stderr_str(&out);
        assert!(!vanilla_out.status.success());
        assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
        assert!(log.contains("`allow-git=none`"), "{log}");
    }
}

/// With the prefetch on, a Git dependency without a usable record is prepared on the Fast-Path
/// by npm's own pacote (ADR 0005): with no Git Memo at all, when the host now serves a tarball
/// that has no record, when a record's Store Entry is gone, and when the lockfile moves a
/// dependency to a new commit. Registry packages missing beside recorded Git dependencies are
/// fetched in the same round. Every result matches plain npm, and `prepare` runs as often as it
/// would under npm.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependencies_without_a_usable_record_are_prepared() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let (vanilla, vanilla_out) = vanilla_reference(&f, "vanilla");
    let runs_per_install = f.prepare_runs() / 2;
    assert!(runs_per_install > 0, "npm never ran `prepare`");

    // No Git Memo, an empty store, and an empty npm cache: one Fast-Path run prepares both Git
    // dependencies and downloads the registry package, then installs.
    let cold = f.project("cold", true);
    f.copy_lockfile(&vanilla, &cold);
    let before = f.prepare_runs();
    let out = f.hooked(&cold, PRIVATE, &[]);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "fast-path status=prefetch "), 1, "{log}");
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert!(
        log.contains("hook git prepared clone node_modules/hosted"),
        "{log}"
    );
    assert!(
        log.contains("hook prefetch: 1 packages (0 streamed), 2 Git prepared, 0 probed"),
        "{log}"
    );
    assert_eq!(count(&log, "fast-path status=done "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_eq!(git_record_count(&f.store), 2, "{log}");
    // pacote asks the host for the tarball first, as for npm, and clones after the 404.
    assert_eq!(f.codeload_requests(), 1, "{log}");
    assert_project_matches(&vanilla, &cold);
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert_eq!(npm_summary(&out), npm_summary(&vanilla_out));

    // What it recorded serves the next install: no `git`, no `prepare`.
    let warm = f.project("warm", true);
    f.copy_lockfile(&vanilla, &warm);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&warm, OFFLINE, &[]));
    assert!(!log.contains("hook git prepared"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(count(&log, "fast-path status=git-probe "), 1, "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "the probe only: {log}");
    assert_project_matches(&vanilla, &warm);

    // Recorded Git dependencies, and a registry package in neither the store nor npm's cache:
    // the package is downloaded in the round that probes the host, and nothing is prepared.
    assert!(remove_store_entries_named(&f.store, "reg-dep") >= 1);
    let registry_miss = f.project("registry-miss", true);
    f.copy_lockfile(&vanilla, &registry_miss);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&registry_miss, PRIVATE, &[]));
    assert!(
        log.contains("hook prefetch: 1 packages (0 streamed), 0 Git prepared, 1 probed"),
        "{log}"
    );
    assert!(!log.contains("hook git prepared"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs(), before, "{log}");
    assert_eq!(f.codeload_requests(), 1, "the probe only: {log}");
    assert_project_matches(&vanilla, &registry_miss);

    // The host now serves the tarball, which has no record: the probe says so, and the hosted
    // dependency is prepared from the tarball and recorded under it. The clone's record, which
    // holds `extra.txt`, never stands in for the tarball, which doesn't.
    let net = Net {
        tarball: true,
        git: true,
    };
    let tarball_vanilla = f.project("tarball-vanilla", true);
    f.copy_lockfile(&vanilla, &tarball_vanilla);
    let out = f
        .vanilla_net_cmd(&tarball_vanilla, &["ci"], net)
        .output()
        .unwrap();
    assert_ok(&out, "vanilla npm ci from the tarball");
    f.codeload_requests();
    let has_extra = |p: &Path| p.join("node_modules/hosted/extra.txt").is_file();
    assert!(has_extra(&vanilla) && !has_extra(&tarball_vanilla));
    let tarball = f.project("tarball", true);
    f.copy_lockfile(&vanilla, &tarball);
    let log = stderr_str(&f.hooked(&tarball, net, &[]));
    assert!(
        log.contains("hook git prepared tarball node_modules/hosted"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(
        f.codeload_requests(),
        2,
        "the probe and pacote's download: {log}"
    );
    assert_eq!(git_record_count(&f.store), 3, "{log}");
    assert!(!has_extra(&tarball), "served the clone's files: {log}");
    assert_project_matches(&tarball_vanilla, &tarball);

    // A record whose Store Entry is gone (and npm's cache has no copy): prepared again. On a
    // store with writable entries, the Fast-Path left one beside the read-only one. The hosted
    // dependency, cloned again, gets the clone's record, not the tarball's.
    assert!(remove_store_entries_named(&f.store, "git-tool") >= 1);
    let missing = f.project("missing", true);
    f.copy_lockfile(&vanilla, &missing);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&missing, PRIVATE, &[]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_eq!(git_record_count(&f.store), 3, "{log}");
    assert!(has_extra(&missing), "served the tarball's files: {log}");
    assert_project_matches(&vanilla, &missing);
    f.codeload_requests();

    // The lockfile moves `git-tool` to a new commit: only that dependency is prepared.
    let repos = f.tmp.path().join("repos");
    let work = repos.join("git-tool-src");
    fs::write(work.join("CHANGES.md"), "next\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "next"]);
    let bare = repos.join("git-tool.git");
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:main"]);
    let old_sha = f
        .package_json
        .split("git-tool.git#")
        .nth(1)
        .and_then(|rest| rest.get(..40))
        .unwrap()
        .to_owned();
    let new_sha = git(&work, &["rev-parse", "HEAD"]);
    let next_json = f.package_json.replace(&old_sha, new_sha.trim());
    assert_ne!(next_json, f.package_json);
    let next_vanilla = f.project("next-vanilla", true);
    fs::write(next_vanilla.join("package.json"), &next_json).unwrap();
    f.vanilla(&next_vanilla, &["install"]);
    fs::remove_dir_all(next_vanilla.join("node_modules")).unwrap();
    f.vanilla(&next_vanilla, &["ci"]);
    f.codeload_requests();
    let next = f.project("next", true);
    fs::write(next.join("package.json"), &next_json).unwrap();
    f.copy_lockfile(&next_vanilla, &next);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&next, PRIVATE, &[]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_project_matches(&next_vanilla, &next);
}

/// A Git dependency whose `prepare` fails would fail under npm too: the Fast-Path waits for
/// the other preparations, falls back before `node_modules` changes, and npm fails with the
/// error pacote threw, its own error code and exit code, without running `prepare` again. `ignore-scripts` reaches pacote as it does under npm, and the tree
/// matches plain `npm ci --ignore-scripts`.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependency_preparation_follows_npm() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let vanilla = vanilla_lockfile(&f, "vanilla");

    // `build.js` exits 1 after counting the run.
    let failing_vanilla = f.project("failing-vanilla", true);
    f.copy_lockfile(&vanilla, &failing_vanilla);
    let before = f.prepare_runs();
    let vanilla_out = f
        .vanilla_cmd(&failing_vanilla, &["ci"])
        .env("GIT_PREP_FAIL", "1")
        .output()
        .unwrap();
    assert!(!vanilla_out.status.success());
    let vanilla_runs = f.prepare_runs() - before;
    assert!(vanilla_runs > 0, "{}", stderr_str(&vanilla_out));
    let failing = f.project("failing", true);
    f.copy_lockfile(&vanilla, &failing);
    let before = f.prepare_runs();
    let out = f
        .hooked_cmd(&failing, PRIVATE, &[("GIT_PREP_FAIL", "1")])
        .output()
        .unwrap();
    let log = stderr_str(&out);
    assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
    assert!(
        log.contains("hook fallback: git prepare failed for node_modules/git-tool"),
        "{log}"
    );
    assert!(!log.contains("fast-path status=done "), "{log}");
    // npm gets the failure from the Fast-Path rather than preparing again, so `prepare` ran as
    // often as without the hook.
    assert!(
        log.lines().any(
            |line| line.contains("git prepare already failed, not repeated: ")
                && line.ends_with("node_modules/git-tool")
        ),
        "{log}"
    );
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    // npm reports the failure itself, as without the hook.
    let npm_error_code = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("npm error code "))
            .map(str::to_owned)
    };
    assert!(
        npm_error_code(&stderr_str(&vanilla_out)).is_some(),
        "{}",
        stderr_str(&vanilla_out)
    );
    assert_eq!(
        npm_error_code(&log),
        npm_error_code(&stderr_str(&vanilla_out)),
        "{log}"
    );
    // The hosted dependency, which has no `prepare`, was prepared and stays recorded.
    assert_eq!(git_record_count(&f.store), 1, "{log}");
    f.codeload_requests();

    // Over an existing tree, the hook moves it aside before preparing, as `npm ci` empties it,
    // and puts it back before falling back; npm then gets the same failure without preparing
    // again.
    let installed = f.project("failing-installed", true);
    f.copy_lockfile(&vanilla, &installed);
    fs::create_dir_all(installed.join("node_modules/stale")).unwrap();
    let before = f.prepare_runs();
    let out = f
        .hooked_cmd(&installed, PRIVATE, &[("GIT_PREP_FAIL", "1")])
        .output()
        .unwrap();
    let log = stderr_str(&out);
    assert_eq!(out.status.code(), vanilla_out.status.code(), "{log}");
    assert!(
        log.contains("git prepare: moved 1 node_modules aside"),
        "{log}"
    );
    assert!(
        log.contains("hook fallback: git prepare failed for node_modules/git-tool"),
        "{log}"
    );
    assert!(
        log.contains("git prepare: put 1 node_modules back"),
        "{log}"
    );
    assert!(
        log.contains("git prepare already failed, not repeated: "),
        "{log}"
    );
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    assert_eq!(
        npm_error_code(&log),
        npm_error_code(&stderr_str(&vanilla_out)),
        "{log}"
    );
    assert_eq!(trees_aside(&installed), Vec::<String>::new(), "{log}");
    f.codeload_requests();

    // `ignore-scripts` reaches pacote as under npm, which runs `prepare` or not depending on
    // its version (npm 10's pacote still prepares a Git dependency; npm 11 and 12 skip it).
    let ignored_vanilla = f.project("ignored-vanilla", true);
    f.copy_lockfile(&vanilla, &ignored_vanilla);
    let before = f.prepare_runs();
    let out = f
        .vanilla_cmd(&ignored_vanilla, &["ci"])
        .env("npm_config_ignore_scripts", "true")
        .output()
        .unwrap();
    assert_ok(&out, "vanilla npm ci --ignore-scripts");
    let vanilla_runs = f.prepare_runs() - before;
    f.codeload_requests();
    let ignored = f.project("ignored", true);
    f.copy_lockfile(&vanilla, &ignored);
    let before = f.prepare_runs();
    let log = stderr_str(&f.hooked(&ignored, PRIVATE, &[("npm_config_ignore_scripts", "true")]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, vanilla_runs, "{log}");
    let built = |p: &Path| p.join("node_modules/git-tool/dist/cli.js").is_file();
    assert_eq!(built(&ignored), built(&ignored_vanilla));
    assert_project_matches(&ignored_vanilla, &ignored);
}

/// The `.npm-reflink-old-node_modules-*` folders left in `dir`.
#[cfg(test)]
fn trees_aside(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter(|name| name.starts_with(".npm-reflink-old-node_modules-"))
        .collect()
}

/// An interrupt or a forced kill while `prepare` runs with the old tree aside: `npm ci` would not
/// have emptied it yet, so the tree comes back or the next install retires it. Both use the same
/// repositories, lockfile and plain npm tree, each with a cold store so that the prepare script
/// reaches its own barrier.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_preparation_recovers_before_and_after_publication() {
    if skip() {
        return;
    }
    let mut f = Fixture::new();
    let (vanilla, _) = vanilla_reference(&f, "vanilla");
    an_interrupted_preparation_puts_the_old_tree_back(&f, &vanilla);
    f.store = f.tmp.path().join("killed-store");
    the_next_install_retires_a_tree_a_killed_one_left_aside(&f, &vanilla);
}

/// An interrupt while the old tree waits aside puts it back before the install ends: `npm ci`
/// would not have emptied it yet either.
#[cfg(test)]
#[cfg(unix)]
fn an_interrupted_preparation_puts_the_old_tree_back(f: &Fixture, vanilla: &Path) {
    use std::{
        os::unix::process::CommandExt as _,
        thread,
        time::{Duration, Instant},
    };
    let dir = f.project("interrupted", true);
    f.copy_lockfile(vanilla, &dir);
    fs::create_dir_all(dir.join("node_modules/stale")).unwrap();
    let started = f.tmp.path().join("interrupt-started");
    let mut cmd = f.hooked_cmd(
        &dir,
        PRIVATE,
        &[("GIT_PREP_HOLD", started.to_str().unwrap())],
    );
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(Instant::now() < deadline, "prepare never started");
        thread::sleep(Duration::from_millis(25));
    }
    // Aside while `prepare` runs.
    assert!(!dir.join("node_modules/stale").exists());
    assert_eq!(trees_aside(&dir).len(), 1);
    let killed = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", child.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    let out = child.wait_with_output().unwrap();
    let log = stderr_str(&out);
    assert!(!out.status.success(), "{log}");
    assert!(
        log.contains("git prepare: put 1 node_modules back"),
        "{log}"
    );
    assert!(dir.join("node_modules/stale").is_dir(), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    let records = fs::read_dir(f.store.join("v2/aside")).unwrap().count();
    assert_eq!(records, 0, "{log}");
}

/// A forced kill while the old tree waits aside leaves it there, recorded under
/// `<store>/v2/aside/`; the next install retires it, as the killed `npm ci` would have.
#[cfg(test)]
#[cfg(unix)]
fn the_next_install_retires_a_tree_a_killed_one_left_aside(f: &Fixture, vanilla: &Path) {
    use std::{
        os::unix::process::CommandExt as _,
        thread,
        time::{Duration, Instant},
    };
    let dir = f.project("killed", true);
    f.copy_lockfile(vanilla, &dir);
    fs::create_dir_all(dir.join("node_modules/stale")).unwrap();
    let started = f.tmp.path().join("kill-started");
    let mut cmd = f.hooked_cmd(
        &dir,
        PRIVATE,
        &[("GIT_PREP_HOLD", started.to_str().unwrap())],
    );
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(Instant::now() < deadline, "prepare never started");
        thread::sleep(Duration::from_millis(25));
    }
    let killed = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    child.wait().unwrap();
    let records = f.store.join("v2/aside");
    assert_eq!(trees_aside(&dir).len(), 1);
    assert_eq!(fs::read_dir(&records).unwrap().count(), 1);
    assert_eq!(fs::read_dir(dir.join("node_modules")).unwrap().count(), 0);

    let log = stderr_str(&f.hooked(&dir, PRIVATE, &[]));
    assert!(
        log.contains("retired 1 node_modules an interrupted install left aside"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 0, "{log}");
    assert!(!dir.join("node_modules/stale").exists(), "{log}");
    assert_project_matches(vanilla, &dir);
}

/// One `fast-path --git-session` run of the `git-dep` fixture (a hosted Git dependency whose Git
/// Memo records the host's tarball): it answers on stdout one JSON line at a time and reads the
/// hook's keys from stdin.
#[cfg(test)]
#[cfg(unix)]
struct GitSessionRun {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    output: std::io::BufReader<std::process::ChildStdout>,
}

#[cfg(test)]
#[cfg(unix)]
impl GitSessionRun {
    fn start(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    /// The next answer line, parsed.
    fn answer(&mut self) -> serde_json::Value {
        use std::io::BufRead as _;
        let mut line = String::new();
        let read = self.output.read_line(&mut line).unwrap();
        assert!(read > 0, "the run ended without an answer");
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"))
    }

    fn send(&mut self, line: &str) {
        use std::io::Write as _;
        let input = self.input.as_mut().unwrap();
        input.write_all(line.as_bytes()).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    /// Closes stdin, then expects nothing more on stdout and a clean exit.
    fn end(mut self) {
        use std::io::Read as _;
        drop(self.input.take());
        let mut rest = String::new();
        self.output.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "", "nothing follows the last answer");
        assert!(self.child.wait().unwrap().success());
    }
}

/// `fast-path --git-session` keeps one run open while the hook builds keys and probes the host:
/// `git`, then `git_probe`, then the install, with each round reading the keys from stdin. A hook
/// that closes the session, sends something that isn't keys, or leaves out the probed source
/// makes the run fall back, and nothing is published.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_session_continues_one_run_through_keys_and_probe() {
    use npm_reflink_core::git_cache::{GitKey, GitKeyInputs, GitMemo};

    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    copy_dir_recursive(&fixtures_dir().join("git-dep"), &project);
    if npm_major_version().unwrap_or(0) >= 12 {
        fs::write(project.join(".npmrc"), "allow-git=all\n").unwrap();
    }
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let location = "node_modules/my-git-pkg";
    let resolved =
        "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";

    // What npm prepared from the host's tarball: in npm's cache, recorded in the Git Memo.
    let (tgz, integrity) = build_tgz(&[(
        "package.json",
        br#"{"name":"my-git-pkg","version":"1.0.0"}"#,
        0o644,
    )]);
    write_cacache_blob(&cache, &integrity, &tgz);
    let key = json!({
        "resolved": resolved,
        "npmVersion": "11.0.0",
        "nodeVersion": "v22.0.0",
        "nodeAbi": "127",
        "platform": "darwin",
        "arch": "arm64",
        "ignoreScripts": false,
        "config": {
            "default": {}, "builtin": {}, "global": {}, "user": {}, "env": {},
            "rawEnv": {}, "cli": ["install"],
        },
    });
    let mut recorded: GitKeyInputs = serde_json::from_value(key.clone()).unwrap();
    recorded.source = Some(npm_reflink_core::git_cache::GitSource::Tarball);
    let memo = GitMemo::new(&store);
    let secret = memo.secret_or_create().unwrap();
    memo.put(&GitKey::new(&recorded, &secret).unwrap(), &integrity)
        .unwrap();
    let keys = |source: Option<&str>| {
        let mut node = json!({ "key": key, "hosted": true });
        if let Some(source) = source {
            node["source"] = json!(source);
        }
        json!({ "nodes": { location: node } }).to_string()
    };
    let start = || {
        let mut cmd = fast_path_cli_cmd(
            &project,
            &store,
            &cache,
            tmp.path(),
            Some((&node, &npm_dir)),
            &["--git-session", "--", "ci"],
            false,
        );
        cmd.env_remove("NPM_REFLINK_GIT_CACHE");
        GitSessionRun::start(cmd)
    };
    let fallback_reason = |answer: &serde_json::Value| {
        assert_eq!(answer["status"], "fallback", "{answer}");
        answer["reason"].as_str().unwrap().to_owned()
    };

    // The hook closes the session instead of answering.
    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    drop(run.input.take());
    assert_eq!(
        fallback_reason(&run.answer()),
        "git-session: the hook closed the session"
    );
    run.end();

    // The hook answers with something that isn't keys.
    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send("not json");
    let reason = fallback_reason(&run.answer());
    assert!(
        reason.starts_with("git-session: invalid keys: "),
        "{reason}"
    );
    run.end();

    // The keys after the probe leave the probed source out.
    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "git_probe");
    run.send(&keys(None));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-key: `{location}` has no probed source")
    );
    run.end();

    // The probe found the clone, which has no record.
    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "git_probe");
    run.send(&keys(Some("clone")));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-miss: no Git Memo record for `{location}`")
    );
    run.end();
    assert!(!project.join("node_modules").exists());

    // Keys, then the probed source: one run installs.
    let mut run = start();
    let git = run.answer();
    assert_eq!(git["status"], "git", "{git}");
    assert_eq!(git["gitNodes"][0]["location"], location, "{git}");
    run.send(&keys(None));
    let probe = run.answer();
    assert_eq!(probe["status"], "git_probe", "{probe}");
    assert_eq!(
        probe["gitProbe"],
        json!([{ "location": location, "sources": ["tarball"] }])
    );
    run.send(&keys(Some("tarball")));
    let done = run.answer();
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["added"], 1, "{done}");
    run.end();
    assert_eq!(
        fs::read_to_string(project.join("node_modules/my-git-pkg/package.json")).unwrap(),
        r#"{"name":"my-git-pkg","version":"1.0.0"}"#
    );

    // With `--prefetch` and a store without a Git Memo: the keys are asked for, then the
    // dependency is listed for the hook to prepare.
    fs::remove_dir_all(project.join("node_modules")).unwrap();
    let cold_store = tmp.path().join("cold-store");
    let start_prefetch = || {
        let mut cmd = fast_path_cli_cmd(
            &project,
            &cold_store,
            &cache,
            tmp.path(),
            Some((&node, &npm_dir)),
            &["--git-session", "--prefetch", "--", "ci"],
            false,
        );
        cmd.env_remove("NPM_REFLINK_GIT_CACHE");
        GitSessionRun::start(cmd)
    };
    let mut run = start_prefetch();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    let prefetch = run.answer();
    assert_eq!(prefetch["status"], "prefetch", "{prefetch}");
    assert_eq!(prefetch["gitPrepare"], json!([{ "location": location }]));
    assert!(prefetch.get("gitProbe").is_none(), "{prefetch}");
    assert!(prefetch.get("prefetch").is_none(), "{prefetch}");
    // The hook answers without having recorded anything: no second request for it.
    run.send(&keys(Some("tarball")));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-miss: `{location}` is still missing after preparing it")
    );
    run.end();
    assert!(!project.join("node_modules").exists());

    // The hook prepares it (here: records what is already in npm's cache) and names the source
    // pacote used: the same run installs.
    let mut run = start_prefetch();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "prefetch");
    let cold_memo = GitMemo::new(&cold_store);
    let cold_secret = cold_memo.secret_or_create().unwrap();
    cold_memo
        .put(&GitKey::new(&recorded, &cold_secret).unwrap(), &integrity)
        .unwrap();
    run.send(&keys(Some("tarball")));
    let done = run.answer();
    assert_eq!(done["status"], "done", "{done}");
    run.end();
    assert_eq!(
        fs::read_to_string(project.join("node_modules/my-git-pkg/package.json")).unwrap(),
        r#"{"name":"my-git-pkg","version":"1.0.0"}"#
    );

    // A recorded source whose Store Entry is gone, with nothing in npm's cache: listed for
    // preparation again.
    fs::remove_dir_all(project.join("node_modules")).unwrap();
    let empty_cache = tmp.path().join("empty-cache");
    let gone_store = tmp.path().join("gone-store");
    let gone_memo = GitMemo::new(&gone_store);
    let gone_secret = gone_memo.secret_or_create().unwrap();
    gone_memo
        .put(&GitKey::new(&recorded, &gone_secret).unwrap(), &integrity)
        .unwrap();
    let mut cmd = fast_path_cli_cmd(
        &project,
        &gone_store,
        &empty_cache,
        tmp.path(),
        Some((&node, &npm_dir)),
        &["--git-session", "--prefetch", "--", "ci"],
        false,
    );
    cmd.env_remove("NPM_REFLINK_GIT_CACHE");
    let mut run = GitSessionRun::start(cmd);
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(Some("tarball")));
    let prefetch = run.answer();
    assert_eq!(prefetch["status"], "prefetch", "{prefetch}");
    assert_eq!(prefetch["gitPrepare"], json!([{ "location": location }]));
    drop(run.input.take());
    assert_eq!(
        fallback_reason(&run.answer()),
        "git-session: the hook closed the session"
    );
    run.end();
}
