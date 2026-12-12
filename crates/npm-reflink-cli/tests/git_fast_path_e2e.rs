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
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[cfg(test)]
#[cfg(unix)]
fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[cfg(test)]
#[cfg(unix)]
fn assert_success(label: &str, out: &Output) {
    assert!(
        out.status.success(),
        "{label} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// npm's `warn` lines, which hold the unreviewed install scripts report.
#[cfg(test)]
#[cfg(unix)]
fn npm_warnings(out: &Output) -> Vec<String> {
    stderr(out)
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
///   repository through `insteadOf`.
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
        let mut cmd = isolated_npm_cmd(project, self.tmp.path(), &project.with_extension("cache"));
        self.env(&mut cmd, PRIVATE);
        cmd.env("NODE_OPTIONS", &self.vanilla_options).args(args);
        cmd
    }

    fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let out = self.vanilla_cmd(project, args).output().unwrap();
        assert_success("vanilla npm", &out);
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
        assert_success("hooked npm ci", &out);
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
        stderr(&vanilla_out)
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
    let log = stderr(&f.hooked(&first, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]));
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
    let log = stderr(&out);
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
        let log = stderr(&f.hooked(&rebuilt, OFFLINE, &[]));
        assert!(
            log.contains("hook build hit node_modules/git-tool"),
            "{log}"
        );
        assert_project_matches(&vanilla, &rebuilt);
        f.codeload_requests();
    }

    // A session that lingers after its last answer: the hook waits for it to exit and keeps
    // the Fast-Path result, instead of ending it and falling back over the published tree.
    let wrapper = f.tmp.path().join("slow-exit-npm-reflink");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\"{}\" \"$@\"\nstatus=$?\n\
             case \" $* \" in *\" --git-session \"*) sleep 1 ;; esac\nexit $status\n",
            bin_path().display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&wrapper, perms).unwrap();
    let slow = f.project("slow-exit", true);
    f.copy_lockfile(&vanilla, &slow);
    let wrapper = wrapper.to_string_lossy();
    let log = stderr(&f.hooked(&slow, OFFLINE, &[("NPM_REFLINK_BIN", &wrapper)]));
    assert!(
        log.contains("hook git session: 3 answers from one fast-path run"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert!(!log.contains("hook extract hook installed"), "{log}");
    assert_project_matches(&vanilla, &slow);
    f.codeload_requests();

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
    assert_success("hooked npm install", &out);
    let log = stderr(&out);
    assert!(log.contains("fast-path status=noop "), "{log}");
    assert!(!log.contains("hook git keys"), "{log}");
    assert_eq!(f.codeload_requests(), 0, "{log}");
    assert_project_matches(&vanilla, &warm);
}

/// npm's summary line without its duration.
#[cfg(test)]
#[cfg(unix)]
fn summary(out: &Output) -> Option<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|line| line.starts_with("added ") || line.starts_with("up to date"))
        .and_then(|line| line.split(" in ").next())
        .map(str::to_owned)
}

/// A warm install of a project whose only install script is a Git dependency's `postinstall`:
/// the npm config the hook loaded for the Git keys also keys the build cache. When that script is
/// a build hit and npm has nothing to report (no unreviewed-scripts report, no Git warning), npm
/// itself never loads, and the result is what plain npm writes.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependency_build_hit_reuses_the_git_keys_config() {
    if skip() || !common::active_npm_has_lifecycle_api() {
        return;
    }
    let npm_major = npm_major_version().unwrap_or(0);
    if npm_major >= 12 {
        // npm 12 skips the unreviewed `postinstall` of a Git dependency, so nothing is built.
        return;
    }
    let reports_unreviewed = detect_active_npm_runtime()
        .is_some_and(|(_, npm_dir)| npm_dir.join("lib/utils/check-allow-scripts.js").is_file());
    let f = Fixture::new();
    let full: serde_json::Value = serde_json::from_str(&f.package_json).unwrap();
    let manifest = json!({
        "name": "git-build",
        "version": "1.0.0",
        "dependencies": { "git-tool": full["dependencies"]["git-tool"] },
    });
    let project = |name: &str| {
        let dir = f.project(name, true);
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        dir
    };
    let vanilla = project("vanilla");
    f.vanilla(&vanilla, &["install"]);
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    let vanilla_out = f.vanilla(&vanilla, &["ci"]);

    // npm prepares the dependency, and the Extract Hook records it. (The prefetch would prepare
    // it on the Fast-Path, which would also save the `postinstall` build.)
    let seed = project("seed");
    f.copy_lockfile(&vanilla, &seed);
    f.hooked(&seed, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]);
    wait_for_git_records(&f.store, 1);

    // The Fast-Path: the `postinstall` misses, so npm loads and runs it, and it is saved.
    let cold = project("cold");
    f.copy_lockfile(&vanilla, &cold);
    let out = f.hooked(&cold, OFFLINE, &[]);
    let log = stderr(&out);
    assert!(
        log.contains("hook git session: 2 answers from one fast-path run"),
        "{log}"
    );
    if !reports_unreviewed {
        assert!(
            log.contains("hook build cache: keyed on the npm config the Git keys came from"),
            "{log}"
        );
        assert!(
            log.contains("hook npm load: 1 of 1 scripts still run"),
            "{log}"
        );
    }
    assert!(
        log.contains("hook build save saved node_modules/git-tool"),
        "{log}"
    );
    assert_project_matches(&vanilla, &cold);
    assert_eq!(summary(&out), summary(&vanilla_out));

    // A build hit: without anything else for npm to print, npm never loads.
    let warm = project("warm");
    f.copy_lockfile(&vanilla, &warm);
    let out = f.hooked(&warm, OFFLINE, &[]);
    let log = stderr(&out);
    assert!(
        log.contains("hook build hit node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(
        log.contains("hook npm load skipped: the build cache served every script"),
        !reports_unreviewed,
        "{log}"
    );
    assert_project_matches(&vanilla, &warm);
    assert_eq!(summary(&out), summary(&vanilla_out));
    assert_eq!(npm_warnings(&out), npm_warnings(&vanilla_out), "{log}");
    assert_eq!(out.status.code(), Some(0));
}

/// Every way a Git dependency stays with npm: the opt-out, and npm 12's default
/// `allow-git=none`; and with `NPM_REFLINK_PREFETCH=0`, a missing Store Entry and a host that now
/// serves a tarball the store has no record of (with the prefetch on, the Fast-Path prepares
/// those; see `git_dependencies_without_a_usable_record_are_prepared`).
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependencies_without_a_usable_record_fall_back_to_npm() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let (vanilla, _) = vanilla_reference(&f, "vanilla");
    let seed = f.project("seed", true);
    f.copy_lockfile(&vanilla, &seed);
    f.hooked(&seed, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]);
    wait_for_git_records(&f.store, 2);
    f.codeload_requests();

    // `NPM_REFLINK_GIT_CACHE=0`: the Fast-Path falls back before reading the Git Memo.
    let opt_out = f.project("opt-out", true);
    f.copy_lockfile(&vanilla, &opt_out);
    let log = stderr(&f.hooked(&opt_out, PRIVATE, &[("NPM_REFLINK_GIT_CACHE", "0")]));
    assert!(
        log.contains("hook fallback: status=fallback reason=git-cache-disabled"),
        "{log}"
    );
    assert!(!log.contains("hook git "), "{log}");
    assert_project_matches(&vanilla, &opt_out);
    f.codeload_requests();

    // The host serves the tarball now, and only the clone was recorded: the Fast-Path's probe
    // says so, and npm fetches the tarball. The Extract Hook reuses the probe's answer.
    let tarball = f.project("tarball", true);
    f.copy_lockfile(&vanilla, &tarball);
    let net = Net {
        tarball: true,
        git: true,
    };
    let log = stderr(&f.hooked(&tarball, net, &[("NPM_REFLINK_PREFETCH", "0")]));
    assert!(
        log.contains("hook fallback: git-miss: no record of the tarball for node_modules/hosted"),
        "{log}"
    );
    assert!(log.contains("git-probes=0"), "{log}");
    assert_eq!(
        f.codeload_requests(),
        2,
        "the probe and npm's download: {log}"
    );

    // A mixed plan whose non-hosted Git dependency lost its Store Entry (and npm's cache has no
    // copy) while its record and every other entry remain: the Fast-Path falls back before it
    // probes the host, so the only request to the host is the one npm's own install makes,
    // through the Extract Hook.
    assert_eq!(remove_store_entries_named(&f.store, "git-tool"), 1);
    let mixed = f.project("mixed", true);
    f.copy_lockfile(&vanilla, &mixed);
    let log = stderr(&f.hooked(&mixed, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]));
    assert!(log.contains("fast-path status=git "), "{log}");
    assert!(log.contains("hook git keys: 2 in "), "{log}");
    assert!(
        log.contains("hook fallback: status=fallback reason=cache-miss"),
        "{log}"
    );
    assert!(!log.contains("status=git-probe"), "{log}");
    assert!(!log.contains("hook git probes"), "{log}");
    assert!(log.contains("git-probes=1"), "{log}");
    assert_eq!(f.codeload_requests(), 1, "npm's own request only: {log}");
    assert_project_matches(&vanilla, &mixed);

    // Store Entries gone (`gc`, a deleted directory) while the Git Memo remains: the Cacache
    // Bridge finds nothing, so npm installs as it would without the Fast-Path.
    for dir_rel in ["v2/packages", "v2/writable-packages"] {
        let dir = f.store.join(dir_rel);
        if dir.exists() {
            make_removable(&dir);
            fs::remove_dir_all(&dir).unwrap();
        }
    }
    let missing = f.project("missing", true);
    f.copy_lockfile(&vanilla, &missing);
    let log = stderr(&f.hooked(&missing, PRIVATE, &[("NPM_REFLINK_PREFETCH", "0")]));
    assert!(log.contains("fast-path status=fallback "), "{log}");
    assert!(!log.contains("hook git keys"), "{log}");
    assert_project_matches(&vanilla, &missing);
    f.codeload_requests();

    // npm 12 refuses Git dependencies unless `allow-git` lets it; so does the Fast-Path.
    if npm_major_version().unwrap_or(0) >= 12 {
        let refused = f.project("refused", false);
        f.copy_lockfile(&vanilla, &refused);
        let vanilla_out = f.vanilla_cmd(&refused, &["ci"]).output().unwrap();
        let out = f.hooked_cmd(&refused, PRIVATE, &[]).output().unwrap();
        assert!(!vanilla_out.status.success());
        assert_eq!(
            out.status.code(),
            vanilla_out.status.code(),
            "{}",
            stderr(&out)
        );
        assert!(
            stderr(&out).contains("`allow-git=none`"),
            "{}",
            stderr(&out)
        );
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
    let log = stderr(&out);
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
    assert_eq!(summary(&out), summary(&vanilla_out));

    // What it recorded serves the next install: no `git`, no `prepare`.
    let warm = f.project("warm", true);
    f.copy_lockfile(&vanilla, &warm);
    let before = f.prepare_runs();
    let log = stderr(&f.hooked(&warm, OFFLINE, &[]));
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
    let log = stderr(&f.hooked(&registry_miss, PRIVATE, &[]));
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
    // dependency is prepared from the tarball and recorded under it.
    let tarball = f.project("tarball", true);
    f.copy_lockfile(&vanilla, &tarball);
    let net = Net {
        tarball: true,
        git: true,
    };
    let log = stderr(&f.hooked(&tarball, net, &[]));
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
    assert_project_matches(&vanilla, &tarball);

    // A record whose Store Entry is gone (and npm's cache has no copy): prepared again. On a
    // store with writable entries, the Fast-Path left one beside the read-only one.
    assert!(remove_store_entries_named(&f.store, "git-tool") >= 1);
    let missing = f.project("missing", true);
    f.copy_lockfile(&vanilla, &missing);
    let before = f.prepare_runs();
    let log = stderr(&f.hooked(&missing, PRIVATE, &[]));
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert_eq!(count(&log, "hook git prepared "), 1, "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(f.prepare_runs() - before, runs_per_install, "{log}");
    assert_eq!(git_record_count(&f.store), 3, "{log}");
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
    let log = stderr(&f.hooked(&next, PRIVATE, &[]));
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
    assert!(vanilla_runs > 0, "{}", stderr(&vanilla_out));
    let failing = f.project("failing", true);
    f.copy_lockfile(&vanilla, &failing);
    let before = f.prepare_runs();
    let out = f
        .hooked_cmd(&failing, PRIVATE, &[("GIT_PREP_FAIL", "1")])
        .output()
        .unwrap();
    let log = stderr(&out);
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
        npm_error_code(&stderr(&vanilla_out)).is_some(),
        "{}",
        stderr(&vanilla_out)
    );
    assert_eq!(
        npm_error_code(&log),
        npm_error_code(&stderr(&vanilla_out)),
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
    let log = stderr(&out);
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
        npm_error_code(&stderr(&vanilla_out)),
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
    assert_success("vanilla npm ci --ignore-scripts", &out);
    let vanilla_runs = f.prepare_runs() - before;
    f.codeload_requests();
    let ignored = f.project("ignored", true);
    f.copy_lockfile(&vanilla, &ignored);
    let before = f.prepare_runs();
    let log = stderr(&f.hooked(&ignored, PRIVATE, &[("npm_config_ignore_scripts", "true")]));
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

/// `npm ci` empties the root's and each workspace's `node_modules` before it prepares a Git
/// dependency, so the hook moves those trees aside before preparing, and the install stays on the
/// Fast-Path: a `prepare` that fails only while a stale entry exists passes, as under npm, runs as
/// often as under npm, and the old tree is gone afterwards, as under npm.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_preparation_sees_the_trees_npm_ci_empties() {
    if skip() {
        return;
    }
    for stale in ["node_modules/stale", "ws/node_modules/stale"] {
        let f = Fixture::new();
        let package_json = f
            .package_json
            .replacen('{', "{\n  \"workspaces\": [\"ws\"],", 1);
        let setup = |name: &str| {
            let dir = f.project(name, true);
            fs::write(dir.join("package.json"), &package_json).unwrap();
            fs::create_dir_all(dir.join("ws")).unwrap();
            fs::write(
                dir.join("ws/package.json"),
                "{\"name\":\"ws\",\"version\":\"1.0.0\"}\n",
            )
            .unwrap();
            dir
        };
        let locked = setup("locked");
        f.vanilla(&locked, &["install"]);
        f.codeload_requests();
        let run = |name: &str, hooked: bool| {
            let dir = setup(name);
            f.copy_lockfile(&locked, &dir);
            fs::create_dir_all(dir.join(stale)).unwrap();
            let marker = dir.join(stale);
            let marker = marker.to_str().unwrap();
            let before = f.prepare_runs();
            let out = if hooked {
                f.hooked_cmd(&dir, PRIVATE, &[("GIT_PREP_FAIL_IF", marker)])
                    .output()
                    .unwrap()
            } else {
                f.vanilla_cmd(&dir, &["ci"])
                    .env("GIT_PREP_FAIL_IF", marker)
                    .output()
                    .unwrap()
            };
            f.codeload_requests();
            (dir, out, f.prepare_runs() - before)
        };
        let (vanilla_dir, vanilla_out, vanilla_runs) = run("vanilla", false);
        assert_success("vanilla npm ci", &vanilla_out);
        assert!(vanilla_runs > 0, "{stale}");
        let (dir, out, runs) = run("hooked", true);
        let log = stderr(&out);
        assert_success("hooked npm ci", &out);
        assert!(
            log.contains("node_modules aside, as npm ci empties them"),
            "{stale}: {log}"
        );
        assert!(
            log.contains("hook git prepared clone node_modules/git-tool"),
            "{stale}: {log}"
        );
        assert!(!log.contains("hook fallback"), "{stale}: {log}");
        assert!(log.contains("fast-path status=done"), "{stale}: {log}");
        assert_eq!(runs, vanilla_runs, "{stale}: {log}");
        assert!(!dir.join(stale).exists(), "{stale}: {log}");
        assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{stale}: {log}");
        assert_eq!(
            trees_aside(&dir.join("ws")),
            Vec::<String>::new(),
            "{stale}: {log}"
        );
        let records = fs::read_dir(f.store.join("v2/aside")).unwrap().count();
        assert_eq!(records, 0, "{stale}: {log}");
        assert_project_matches(&vanilla_dir, &dir);
    }
}

// All three interruptions use the same repositories, lockfile and plain npm tree.
// Each needs a cold store so that the prepare script reaches its own barrier.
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
    f.store = f.tmp.path().join("published-store");
    a_cleanup_error_after_publishing_keeps_the_fast_path(&f, &vanilla);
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
    let log = stderr(&out);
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
        os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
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
    let set_mode = |p: &Path, mode: u32| {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    };
    // Permissions only bind a process that isn't root.
    set_mode(&dir, 0o000);
    let enforced = fs::read_dir(&dir).is_err();
    set_mode(&dir, 0o755);

    if enforced {
        // While the project can't be read, another install keeps the record to retry later.
        let other = f.project("other", true);
        f.copy_lockfile(vanilla, &other);
        set_mode(&dir, 0o000);
        let log = stderr(&f.hooked(&other, PRIVATE, &[]));
        set_mode(&dir, 0o755);
        assert!(!log.contains("retired"), "{log}");
        assert_eq!(fs::read_dir(&records).unwrap().count(), 1, "{log}");
    }

    // A record that can't be removed doesn't undo an install that published.
    if enforced {
        set_mode(&records, 0o555);
    }
    let log = stderr(&f.hooked(&dir, PRIVATE, &[]));
    if enforced {
        set_mode(&records, 0o755);
    }
    assert!(
        log.contains("retired 1 node_modules an interrupted install left aside"),
        "{log}"
    );
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    assert!(!dir.join("node_modules/stale").exists(), "{log}");
    assert_project_matches(vanilla, &dir);

    // A stale record must never authorize removing an unrelated directory.
    // Reuse the reaped child's PID, just like the real record above.
    let unrelated = f.tmp.path().join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), b"untouched").unwrap();
    fs::write(
        records.join("unrelated.json"),
        json!({"pid": child.id(), "aside": unrelated}).to_string(),
    )
    .unwrap();
    // The next install drops a record whose tree is gone.
    let log = stderr(&f.hooked(&dir, PRIVATE, &[]));
    assert!(!log.contains("retired"), "{log}");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 0, "{log}");
    assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"untouched");
}

/// A record that can't be removed once the install published (`<store>/v2/aside/` turned
/// read-only while `prepare` ran) leaves the published Fast-Path install as it is: no fallback to
/// npm. The next install drops the record.
#[cfg(test)]
#[cfg(unix)]
fn a_cleanup_error_after_publishing_keeps_the_fast_path(f: &Fixture, vanilla: &Path) {
    use std::{
        os::unix::fs::PermissionsExt as _,
        thread,
        time::{Duration, Instant},
    };
    let set_mode = |p: &Path, mode: u32| {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    };
    // Permissions only bind a process that isn't root.
    let probe = f.tmp.path().join("probe");
    fs::create_dir_all(&probe).unwrap();
    set_mode(&probe, 0o555);
    let enforced = fs::write(probe.join("file"), "").is_err();
    set_mode(&probe, 0o755);
    if !enforced {
        return;
    }
    let dir = f.project("published", true);
    f.copy_lockfile(vanilla, &dir);
    fs::create_dir_all(dir.join("node_modules/stale")).unwrap();
    let started = f.tmp.path().join("publish-started");
    let release = f.tmp.path().join("prepare-release");
    let mut cmd = f.hooked_cmd(
        &dir,
        PRIVATE,
        &[
            ("GIT_PREP_HOLD", started.to_str().unwrap()),
            ("GIT_PREP_RELEASE", release.to_str().unwrap()),
        ],
    );
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(Instant::now() < deadline, "prepare never started");
        thread::sleep(Duration::from_millis(25));
    }
    let records = f.store.join("v2/aside");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 1);
    set_mode(&records, 0o555);
    fs::write(&release, "").unwrap();
    let out = child.wait_with_output().unwrap();
    set_mode(&records, 0o755);
    let log = stderr(&out);
    assert_success("hooked npm ci", &out);
    assert!(
        log.contains("hook git prepared clone node_modules/git-tool"),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(trees_aside(&dir), Vec::<String>::new(), "{log}");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 1, "{log}");
    assert_project_matches(vanilla, &dir);

    let log = stderr(&f.hooked(&dir, PRIVATE, &[]));
    assert_eq!(fs::read_dir(&records).unwrap().count(), 0, "{log}");
}

/// A Git edge moved to another repository while the node's `resolved` still names the old one
/// (a merge that edited `package.json` and the root lockfile entry only): npm's `dep-valid.js`
/// takes the edge as invalid and installs the new repository, so the Fast-Path must fall back on
/// `npm ci` and must not report a no-op on `npm install`. Two local repositories hold the same
/// package version.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_edge_to_another_repository_falls_back_to_npm() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let repos = f.tmp.path().join("dual-repos");
    fs::create_dir_all(&repos).unwrap();
    let repo = |name: &str, says: &str| {
        let resolved = bare_git_dependency(
            &repos,
            name,
            &[
                (
                    "package.json",
                    "{\"name\":\"dual\",\"version\":\"1.0.0\"}\n",
                ),
                ("index.js", &format!("module.exports = '{says}';\n")),
            ],
        );
        resolved.split_once('#').unwrap().0.to_owned()
    };
    let (repo_a, repo_b) = (repo("dual-a", "a"), repo("dual-b", "b"));
    let write_manifest = |dir: &Path, spec: &str| {
        fs::write(
            dir.join("package.json"),
            format!(
                "{{\n  \"name\": \"dual-app\",\n  \"version\": \"1.0.0\",\n  \
                 \"dependencies\": {{\n    \"dual\": \"{spec}\"\n  }}\n}}\n"
            ),
        )
        .unwrap();
    };
    let project = |name: &str| {
        let dir = f.project(name, true);
        write_manifest(&dir, &repo_a);
        dir
    };
    // `package.json` and the root lockfile entry now ask for B; `node_modules/dual` still
    // resolves to A.
    let retarget = |dir: &Path| {
        write_manifest(dir, &repo_b);
        let path = dir.join("package-lock.json");
        let text = fs::read_to_string(&path).unwrap();
        let edge = format!("\"dual\": \"{repo_a}\"");
        assert_eq!(text.matches(&edge).count(), 1, "{text}");
        let text = text.replace(&edge, &format!("\"dual\": \"{repo_b}\""));
        let lock: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(lock["packages"][""]["dependencies"]["dual"], json!(repo_b));
        assert!(
            lock["packages"]["node_modules/dual"]["resolved"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{repo_a}#")),
            "{lock}"
        );
        fs::write(&path, text).unwrap();
    };
    let says = |dir: &Path| fs::read_to_string(dir.join("node_modules/dual/index.js")).unwrap();
    let hooked_install = |dir: &Path| {
        let mut cmd = hooked_npm_cmd(dir, f.tmp.path(), &f.hooked_cache, &f.store, &f.hook, true);
        f.env(&mut cmd, PRIVATE);
        cmd.env("NODE_OPTIONS", &f.hooked_options).arg("install");
        let out = cmd.output().unwrap();
        assert_success("hooked npm install", &out);
        stderr(&out)
    };

    // The lockfile npm writes for A, and a store that records A: a warm `npm ci` takes the
    // Fast-Path.
    let source = project("dual-source");
    f.vanilla(&source, &["install"]);
    let seed = project("dual-seed");
    f.copy_lockfile(&source, &seed);
    f.hooked(&seed, PRIVATE, &[]);
    wait_for_git_records(&f.store, 1);
    let warm = project("dual-warm");
    f.copy_lockfile(&source, &warm);
    let log = stderr(&f.hooked(&warm, PRIVATE, &[]));
    assert!(log.contains("fast-path status=done "), "{log}");
    assert_eq!(says(&warm), "module.exports = 'a';\n");

    // `npm ci` with the stale `resolved`: npm installs B, and so must the hooked install.
    let vanilla = project("dual-vanilla");
    f.copy_lockfile(&source, &vanilla);
    retarget(&vanilla);
    f.vanilla(&vanilla, &["ci"]);
    assert_eq!(says(&vanilla), "module.exports = 'b';\n");
    let hooked = project("dual-hooked");
    f.copy_lockfile(&source, &hooked);
    retarget(&hooked);
    let log = stderr(&f.hooked(&hooked, PRIVATE, &[]));
    assert!(log.contains("may name another repository"), "{log}");
    assert!(!log.contains("fast-path status=done "), "{log}");
    assert!(!log.contains("hook git keys"), "{log}");
    assert_project_matches(&vanilla, &hooked);

    // `npm install` over a tree that installed A, with the Hidden Lockfile npm wrote for it: not
    // a no-op, and the result is what plain npm makes of the same tree.
    let vanilla_install = project("dual-vanilla-install");
    f.copy_lockfile(&source, &vanilla_install);
    f.vanilla(&vanilla_install, &["ci"]);
    retarget(&vanilla_install);
    f.vanilla(&vanilla_install, &["install"]);
    assert_eq!(says(&vanilla_install), "module.exports = 'b';\n");
    retarget(&warm);
    let log = hooked_install(&warm);
    assert!(!log.contains("fast-path status=noop "), "{log}");
    assert!(log.contains("may name another repository"), "{log}");
    assert_project_matches(&vanilla_install, &warm);
}

/// Warm installs under umask `002` and `022`, several at once against one store, each matching
/// plain npm under the same umask.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn warm_git_installs_match_npm_across_umasks_concurrency_and_equivalent_specs() {
    if skip() {
        return;
    }
    let f = Fixture::new();
    let lockfile_source = vanilla_lockfile(&f, "lockfile-source");
    let seed = f.project("seed", true);
    f.copy_lockfile(&lockfile_source, &seed);
    f.hooked(&seed, PRIVATE, &[]);
    wait_for_git_records(&f.store, 2);
    f.codeload_requests();

    for umask in ["002", "022"] {
        let vanilla = f.project(&format!("vanilla-{umask}"), true);
        f.copy_lockfile(&lockfile_source, &vanilla);
        let out = under_umask(&f.vanilla_cmd(&vanilla, &["ci"]), umask)
            .output()
            .unwrap();
        assert_success("vanilla npm ci", &out);

        let hooked = f.project(&format!("hooked-{umask}"), true);
        f.copy_lockfile(&lockfile_source, &hooked);
        let out = under_umask(&f.hooked_cmd(&hooked, OFFLINE, &[]), umask)
            .output()
            .unwrap();
        assert_success("hooked npm ci", &out);
        let log = stderr(&out);
        assert!(log.contains("fast-path status=done "), "{umask}: {log}");
        assert_project_matches(&vanilla, &hooked);
    }
    f.codeload_requests();

    // Three installs at once read the same records; none writes the Git Memo.
    let _ = fs::remove_dir_all(&f.hooked_cache);
    let projects: Vec<PathBuf> = (0..3)
        .map(|i| {
            let p = f.project(&format!("concurrent-{i}"), true);
            f.copy_lockfile(&lockfile_source, &p);
            p
        })
        .collect();
    let children: Vec<_> = projects
        .iter()
        .map(|p| {
            let mut cmd = hooked_npm_cmd(p, f.tmp.path(), &f.hooked_cache, &f.store, &f.hook, true);
            f.env(&mut cmd, OFFLINE);
            cmd.env("NODE_OPTIONS", &f.hooked_options)
                .arg("ci")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let vanilla = f.project("vanilla", true);
    f.copy_lockfile(&lockfile_source, &vanilla);
    f.vanilla(&vanilla, &["ci"]);
    for (project, child) in projects.iter().zip(children) {
        let out = child.wait_with_output().unwrap();
        assert_success("concurrent hooked npm ci", &out);
        assert!(
            stderr(&out).contains("fast-path status=done "),
            "{}",
            stderr(&out)
        );
        assert_project_matches(&vanilla, project);
    }
    assert_eq!(git_record_count(&f.store), 2);

    // The concurrent readers leave the same two records for the alternate spellings.
    f.codeload_requests();
    assert_equivalent_git_specs(&f, &lockfile_source);
}

/// The hosted dependency spelled the other ways npm reads as the same repository (`hosted.ssh()`
/// in `dep-valid.js`), in both `package.json` and the root lockfile entry: each still takes the
/// Fast-Path, and matches plain npm.
#[cfg(test)]
#[cfg(unix)]
fn assert_equivalent_git_specs(f: &Fixture, source: &Path) {
    let lock = fs::read_to_string(source.join("package-lock.json")).unwrap();
    let shortcut = "\"hosted\": \"github:fixture/hosted#";
    assert_eq!(lock.matches(shortcut).count(), 1, "{lock}");
    for (i, form) in [
        "fixture/hosted#",
        "git+ssh://git@github.com/fixture/hosted.git#",
        "git+ssh://git@github.com:fixture/hosted.git#",
        "git+https://github.com/fixture/hosted#",
    ]
    .into_iter()
    .enumerate()
    {
        let respell = |dir: &Path| {
            let to = format!("\"hosted\": \"{form}");
            let manifest = f.package_json.replace(shortcut, &to);
            assert_ne!(manifest, f.package_json);
            fs::write(dir.join("package.json"), manifest).unwrap();
            fs::write(dir.join("package-lock.json"), lock.replace(shortcut, &to)).unwrap();
        };
        let vanilla = f.project(&format!("vanilla-{i}"), true);
        respell(&vanilla);
        f.vanilla(&vanilla, &["ci"]);
        f.codeload_requests();
        let hooked = f.project(&format!("hooked-{i}"), true);
        respell(&hooked);
        let log = stderr(&f.hooked(&hooked, OFFLINE, &[]));
        assert!(log.contains("fast-path status=done "), "{form}: {log}");
        assert_eq!(f.codeload_requests(), 1, "{form}: {log}");
        assert_project_matches(&vanilla, &hooked);
    }
}

/// The `fast-path` side of the protocol: with Git dependencies and a Git Memo, it asks for their
/// keys; without a usable key, or opted out, it falls back.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn fast_path_asks_the_hook_for_git_keys() {
    use std::io::Write as _;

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
    let run = |args: &[&str], env: &[(&str, &str)], stdin: Option<&str>| {
        let mut cmd = fast_path_cli_cmd(
            &project,
            &store,
            &cache,
            tmp.path(),
            Some((&node, &npm_dir)),
            args,
            false,
        );
        cmd.env_remove("NPM_REFLINK_GIT_CACHE");
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.unwrap_or("").as_bytes()).unwrap();
        drop(input);
        child.wait_with_output().unwrap()
    };

    // No Git Memo yet: nothing to ask for.
    let out = run(&["--", "ci"], &[], None);
    assert_success("fast-path", &out);
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback", "{json}");
    assert_eq!(json["reason"], "git-miss: no Git Memo record", "{json}");
    // With the prefetch, the hook prepares what has no record, so the keys are still asked for.
    let out = run(&["--prefetch", "--", "ci"], &[], None);
    assert_success("fast-path", &out);
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "git", "{json}");
    assert!(!store.join("v2/git/hmac-key").exists());

    npm_reflink_core::git_cache::GitMemo::new(&store)
        .secret_or_create()
        .unwrap();
    let out = run(&["--", "ci"], &[], None);
    assert_success("fast-path", &out);
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "git", "{json}");
    assert_eq!(
        json["gitNodes"],
        json!([{
            "location": "node_modules/my-git-pkg",
            "name": "my-git-pkg",
            "resolved": "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567",
            "hasIntegrity": false,
            "rootDependency": true,
        }])
    );
    // Nothing was published.
    assert!(!project.join("node_modules").exists());

    let out = run(&["--", "ci"], &[("NPM_REFLINK_GIT_CACHE", "0")], None);
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["reason"], "git-cache-disabled", "{json}");

    // Keys that leave a node out, or name another URL, are no keys.
    let out = run(
        &["--git-keys-stdin", "--", "ci"],
        &[],
        Some(r#"{"nodes":{}}"#),
    );
    assert_success("fast-path", &out);
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback", "{json}");
    assert!(
        json["reason"].as_str().unwrap().starts_with("git-key: "),
        "{json}"
    );

    let out = run(&["--git-keys-stdin", "--", "ci"], &[], Some("not json"));
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());

    // The two ways to pass keys exclude each other.
    let out = run(
        &["--git-keys-stdin", "--git-session", "--", "ci"],
        &[],
        None,
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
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

/// A script-free Git dependency materialized by a warm `npm ci --ignore-scripts` (hardlinked on
/// Linux) must be isolated into private writable files when a subsequent bare `npm install` hits
/// `noop` and runs a root `postinstall` that patches it in place, leaving the Package Store
/// entry untouched.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependency_retained_from_ignore_scripts_is_isolated_for_root_postinstall() {
    use std::os::unix::fs::MetadataExt as _;

    if skip() || !common::active_npm_has_lifecycle_api() {
        return;
    }
    let f = Fixture::new();
    let vanilla = vanilla_lockfile(&f, "vanilla");

    // Seed the Git Memo with `--ignore-scripts`.
    let seed = f.project("seed-ign", true);
    f.copy_lockfile(&vanilla, &seed);
    let mut seed_cmd = hooked_npm_cmd(
        &seed,
        f.tmp.path(),
        &f.hooked_cache,
        &f.store,
        &f.hook,
        true,
    );
    f.env(&mut seed_cmd, PRIVATE);
    seed_cmd
        .env("NODE_OPTIONS", &f.hooked_options)
        .args(["ci", "--ignore-scripts"]);
    let seed_out = seed_cmd.output().unwrap();
    assert_success("seed git ci --ignore-scripts", &seed_out);
    wait_for_git_records(&f.store, 2);

    // Warm project with a root `postinstall` that patches `node_modules/hosted/index.js` in place.
    let patched_body = "module.exports = 'hosted-patched';\n";
    let proj = f.project("git-patch", true);
    f.copy_lockfile(&vanilla, &proj);
    let mut pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(proj.join("package.json")).unwrap()).unwrap();
    pkg["scripts"] = json!({ "postinstall": "node patch-hosted.js" });
    fs::write(proj.join("package.json"), pkg.to_string()).unwrap();
    fs::write(
        proj.join("patch-hosted.js"),
        format!(
            "require('node:fs').writeFileSync('node_modules/hosted/index.js', {});\n",
            serde_json::to_string(patched_body).unwrap()
        ),
    )
    .unwrap();

    // 1. Warm Fast-Path `npm ci --ignore-scripts` (hardlinks `hosted` on Linux).
    let mut ci_cmd = hooked_npm_cmd(
        &proj,
        f.tmp.path(),
        &f.hooked_cache,
        &f.store,
        &f.hook,
        true,
    );
    f.env(&mut ci_cmd, OFFLINE);
    ci_cmd
        .env("NODE_OPTIONS", &f.hooked_options)
        .args(["ci", "--ignore-scripts"]);
    let ci_out = ci_cmd.output().unwrap();
    assert_success("warm git ci --ignore-scripts", &ci_out);
    let ci_log = stderr(&ci_out);
    assert!(ci_log.contains("fast-path status=done "), "{ci_log}");

    // Locate the Store Entry holding `hosted/index.js` to verify it stays untouched.
    let store_hosted_index = find_store_entry_file(&f.store, "hosted", "index.js")
        .expect("hosted Store Entry must exist");
    let orig_store_bytes = fs::read_to_string(&store_hosted_index).unwrap();
    assert_eq!(orig_store_bytes, "module.exports = 'hosted';\n");

    // 2. Bare `npm install` hits `noop` before Git resolution, isolates the retained Git
    //    dependency, and runs root `postinstall` to patch `node_modules/hosted/index.js`.
    let mut install_cmd = hooked_npm_cmd(
        &proj,
        f.tmp.path(),
        &f.hooked_cache,
        &f.store,
        &f.hook,
        true,
    );
    f.env(&mut install_cmd, OFFLINE);
    install_cmd
        .env("NODE_OPTIONS", &f.hooked_options)
        .arg("install");
    let install_out = install_cmd.output().unwrap();
    assert_success("bare npm install patching retained git dep", &install_out);
    let install_log = stderr(&install_out);
    assert!(
        install_log.contains("fast-path status=noop "),
        "{install_log}"
    );

    let hosted_index = proj.join("node_modules/hosted/index.js");
    assert_eq!(fs::read_to_string(&hosted_index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&hosted_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(&store_hosted_index).unwrap(),
        orig_store_bytes,
        "root postinstall patching retained Git dependency must never modify the Package Store"
    );
}

/// A script-free `git+file:` dependency has no integrity in either lockfile, so after its package
/// directory loses the hardlink marker (for example, through a copy that strips xattrs), retained
/// isolation must confirm its Store alias through the Git Memo. A bare `npm install` that hits
/// `noop` then gives root `postinstall` a private writable file and leaves the Store Entry
/// untouched.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_dependency_without_integrity_is_isolated_after_marker_loss() {
    use std::os::unix::fs::MetadataExt as _;

    use npm_reflink_core::fast_path::PackageMaterializer as _;

    if skip() || !common::active_npm_has_lifecycle_api() {
        return;
    }
    let f = Fixture::new();
    let plain = bare_git_dependency(
        &f.tmp.path().join("repos"),
        "plain-git",
        &[
            (
                "package.json",
                "{\"name\":\"plain-git\",\"version\":\"1.0.0\"}\n",
            ),
            ("index.js", "module.exports = 'plain';\n"),
        ],
    );
    let manifest = |scripts: serde_json::Value| {
        json!({
            "name": "plain-git-project",
            "version": "1.0.0",
            "dependencies": { "plain-git": plain },
            "scripts": scripts,
        })
        .to_string()
    };
    let hooked = |proj: &Path, net: Net, args: &[&str]| {
        let mut cmd = hooked_npm_cmd(proj, f.tmp.path(), &f.hooked_cache, &f.store, &f.hook, true);
        f.env(&mut cmd, net);
        cmd.env("NODE_OPTIONS", &f.hooked_options).args(args);
        cmd.output().unwrap()
    };

    let vanilla = f.project("plain-vanilla", true);
    fs::write(vanilla.join("package.json"), manifest(json!({}))).unwrap();
    f.vanilla(&vanilla, &["install"]);

    // Seed the Git Memo with `--ignore-scripts`.
    let seed = f.project("plain-seed", true);
    fs::write(seed.join("package.json"), manifest(json!({}))).unwrap();
    f.copy_lockfile(&vanilla, &seed);
    assert_success(
        "seed plain git ci --ignore-scripts",
        &hooked(&seed, PRIVATE, &["ci", "--ignore-scripts"]),
    );
    wait_for_git_records(&f.store, 1);

    let patched_body = "module.exports = 'plain-patched';\n";
    let proj = f.project("plain-patch", true);
    fs::write(
        proj.join("package.json"),
        manifest(json!({ "postinstall": "node patch-plain.js" })),
    )
    .unwrap();
    f.copy_lockfile(&vanilla, &proj);
    fs::write(
        proj.join("patch-plain.js"),
        format!(
            "require('node:fs').writeFileSync('node_modules/plain-git/index.js', {});\n",
            serde_json::to_string(patched_body).unwrap()
        ),
    )
    .unwrap();

    // 1. Warm Fast-Path `npm ci --ignore-scripts` (hardlinks `plain-git` on Linux).
    let ci_out = hooked(&proj, OFFLINE, &["ci", "--ignore-scripts"]);
    assert_success("warm plain git ci --ignore-scripts", &ci_out);
    let ci_log = stderr(&ci_out);
    assert!(ci_log.contains("fast-path status=done "), "{ci_log}");

    for lock in ["package-lock.json", "node_modules/.package-lock.json"] {
        let raw = fs::read_to_string(proj.join(lock)).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let entry = &val["packages"]["node_modules/plain-git"];
        assert!(entry.is_object(), "{lock}: {val}");
        assert!(
            entry.get("integrity").is_none(),
            "{lock} must not record an integrity for the Git dependency: {entry}"
        );
    }

    let store_index = find_store_entry_file(&f.store, "plain-git", "index.js")
        .expect("plain-git Store Entry must exist");
    let orig_store_bytes = fs::read_to_string(&store_index).unwrap();
    assert_eq!(orig_store_bytes, "module.exports = 'plain';\n");

    // Drop the hardlink marker, as a copy that strips xattrs would.
    let plain_dir = proj.join("node_modules/plain-git");
    let materializer = npm_reflink_fs::Materializer::new();
    materializer.clear_hardlink_marker(&plain_dir);
    assert!(!materializer.has_hardlink_marker(&plain_dir));

    // 2. Bare `npm install` hits `noop`, isolates the Store alias found through the Git Memo,
    //    and runs root `postinstall`.
    let install_out = hooked(&proj, OFFLINE, &["install"]);
    assert_success("bare npm install patching unmarked git dep", &install_out);
    let install_log = stderr(&install_out);
    assert!(
        install_log.contains("fast-path status=noop "),
        "{install_log}"
    );

    let index = plain_dir.join("index.js");
    assert_eq!(fs::read_to_string(&index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(&store_index).unwrap(),
        orig_store_bytes,
        "root postinstall patching an unmarked Git dependency must never modify the Package Store"
    );
}

#[cfg(test)]
#[cfg(unix)]
fn find_store_entry_file(store_root: &Path, pkg_name: &str, file: &str) -> Option<PathBuf> {
    for subdir in ["v2/writable-packages", "v2/packages"] {
        let base = store_root.join(subdir);
        let Ok(shards) = fs::read_dir(&base) else {
            continue;
        };
        for shard in shards.flatten() {
            let Ok(entries) = fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let pkg_json = entry.path().join("package.json");
                if let Ok(raw) = fs::read_to_string(&pkg_json)
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                    && val.get("name").and_then(|v| v.as_str()) == Some(pkg_name)
                {
                    let target = entry.path().join(file);
                    if target.is_file() {
                        return Some(target);
                    }
                }
            }
        }
    }
    None
}
