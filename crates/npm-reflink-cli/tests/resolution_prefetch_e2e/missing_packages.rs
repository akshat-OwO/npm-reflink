use npm_reflink_core::{cacache::content_path, integrity_lookup::Sha1Digest, store::Integrity};
use sha1::{Digest as _, Sha1};

use super::*;

const INSTALL: [&str; 3] = ["install", "--no-audit", "--no-fund"];
const CI: [&str; 3] = ["ci", "--no-audit", "--no-fund"];
const DONE: &str = "post-resolve fast-path: status=done";

#[cfg(test)]
fn tarballs(requests: Vec<String>) -> Vec<String> {
    let mut paths: Vec<String> = requests
        .into_iter()
        .filter(|path| path.ends_with(".tgz"))
        .collect();
    paths.sort();
    paths
}

#[test]
fn packages_missing_after_npm_resolved_are_downloaded_once_and_installed_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &INSTALL);
    let helper = tarball_path("plat-helper", "1.0.0");
    let keeps_helper = vanilla.join("node_modules/plat-helper").exists();
    let every_tarball: Vec<String> = tarballs(fx.take_requests())
        .into_iter()
        .filter(|path| keeps_helper || *path != helper)
        .collect();
    let locked = lockfile(&vanilla);

    let install = |project: &Path, expected: &[String], label: &str| {
        let out = fx
            .hooked_cmd(project, &fx.cache("hooked"), &INSTALL)
            .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
            .output()
            .unwrap();
        assert_ok(&out, label);
        let err = stderr_str(&out);
        assert!(err.contains(DONE), "{label}: {err}");
        assert_eq!(extract_counts(&err), (0, 0, 0), "{label}: {err}");
        assert_eq!(tarballs(fx.take_requests()), expected, "{label}: {err}");
    };

    let hooked = fx.project("hooked");
    install(&hooked, &every_tarball, "every package is missing");
    assert_project_parity(&vanilla, &hooked, &[], "every package is missing");

    let changed = |label: &str, extra: &Value| {
        let project = fx.project_with(label, "dependencies", extra);
        fs::write(project.join("package-lock.json"), &locked).unwrap();
        project
    };
    let extra = json!({ "extra": "1.0.0" });
    let fresh_vanilla = changed("vanilla-outdated", &extra);
    fx.vanilla(&fresh_vanilla, &INSTALL);
    let missing = tarballs(fx.take_requests());
    assert!(missing.contains(&tarball_path("extra", "1.0.0")));
    let label = "one package is missing with an outdated lockfile";
    let fresh = changed("outdated", &extra);
    install(&fresh, &missing, label);
    assert_project_parity(&fresh_vanilla, &fresh, &[], label);

    let alias = json!({ "old-shared": "npm:shared@1.0.0" });
    for project in ["vanilla", "hooked"] {
        fx.project_with(project, "dependencies", &alias);
    }
    fx.vanilla(&vanilla, &INSTALL);
    fx.take_requests();
    let label = "one package is missing from an installed tree";
    install(&hooked, &[tarball_path("shared", "1.0.0")], label);
    assert_project_parity(&vanilla, &hooked, &[], label);
}

#[cfg(test)]
fn with_only_sha1(lock: &str, cache: &Path, name: &str) -> String {
    let mut parsed: Value = serde_json::from_str(lock).unwrap();
    let location = format!("node_modules/{name}");
    let integrity = &mut parsed["packages"][location.as_str()]["integrity"];
    let sha512 = Integrity::parse(integrity.as_str().unwrap()).unwrap();
    let tarball = fs::read(content_path(&cache.join("_cacache"), &sha512)).unwrap();
    *integrity = json!(Sha1Digest(Sha1::digest(&tarball).into()).to_sri());
    format!("{}\n", serde_json::to_string_pretty(&parsed).unwrap())
}

#[cfg(test)]
fn without_bundled(lock: &str) -> String {
    let mut parsed: Value = serde_json::from_str(lock).unwrap();
    let packages = parsed["packages"].as_object_mut().unwrap();
    packages.retain(|_, entry| entry["inBundle"] != true);
    format!("{}\n", serde_json::to_string_pretty(&parsed).unwrap())
}

#[test]
fn npm_ci_waits_for_the_downloads_of_a_tree_npm_resolves() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let npm_resolves_again = json!({ "bundler": "1.0.0", "conflicted": "1.0.0" });
    let vanilla = fx.project_with("vanilla", "dependencies", &npm_resolves_again);
    fx.vanilla(&vanilla, &INSTALL);
    let only_sha1 = with_only_sha1(&lockfile(&vanilla), &fx.cache("vanilla"), "dev-tool");
    fs::write(vanilla.join("package-lock.json"), only_sha1).unwrap();
    fx.vanilla(&vanilla, &CI);
    let hooked = fx.project_with("hooked", "dependencies", &npm_resolves_again);
    fs::write(hooked.join("package-lock.json"), lockfile(&vanilla)).unwrap();
    fx.take_requests();

    let (wrapper, release) = fx.held_stream_ingest();
    let out = output_releasing(
        fx.hooked_cmd(&hooked, &fx.cache("hooked"), &CI)
            .env("NPM_REFLINK_BIN", &wrapper),
        120,
        Some((STAGING_WHILE_DOWNLOADING, &release)),
    );
    assert_ok(&out, "hooked npm ci");
    let err = stderr_str(&out);
    assert!(err.contains(STAGING_WHILE_DOWNLOADING), "{err}");
    assert!(err.contains(DONE), "{err}");
    assert_eq!(extract_counts(&err), (0, 0, 0), "{err}");
    for (path, n) in counts(&fx.take_requests()) {
        assert!(n == 1 || !path.ends_with(".tgz"), "{path}: {n}\n{err}");
    }
    assert_project_parity(&vanilla, &hooked, &[], "npm ci");
}

#[cfg(test)]
fn without_resolved_and_integrity(lock: &str, names: &[&str]) -> String {
    let mut parsed: Value = serde_json::from_str(lock).unwrap();
    for name in names {
        let location = format!("node_modules/{name}");
        let entry = parsed["packages"][location.as_str()]
            .as_object_mut()
            .unwrap();
        assert!(entry.remove("resolved").is_some(), "{name}");
        assert!(entry.remove("integrity").is_some(), "{name}");
    }
    format!("{}\n", serde_json::to_string_pretty(&parsed).unwrap())
}

#[test]
fn entries_with_only_a_version_are_requested_as_npm_requests_them() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let conflicted = json!({ "conflicted": "1.0.0", "big-packument": "1.0.0" });
    let source = fx.project_with("source", "dependencies", &conflicted);
    fx.vanilla(&source, &INSTALL);
    let only_versions = without_resolved_and_integrity(
        &lockfile(&source),
        &["shared", "aliased", "dev-tool", "big-packument"],
    );
    let mut outdated = conflicted.clone();
    outdated["extra"] = json!("1.0.0");
    for (label, args, dependencies) in [("ci", &CI, &conflicted), ("install", &INSTALL, &outdated)]
    {
        let project = |side: &str| {
            let dir = fx.project_with(&format!("{side}-{label}"), "dependencies", dependencies);
            fs::write(dir.join("package-lock.json"), &only_versions).unwrap();
            dir
        };
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        fx.take_requests();
        let cold = fx.cache(&format!("cold-{label}"));
        let npm = isolated_npm_cmd(&vanilla, fx.scratch.path(), &cold)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&npm, label);
        let mut expected = fx.take_requests();

        let out = fx
            .hooked_cmd(&hooked, &fx.cache(&format!("hooked-{label}")), args)
            .env(
                "NPM_REFLINK_DIR",
                fx.scratch.path().join(format!("store-{label}")),
            )
            .output()
            .unwrap();
        assert_ok(&out, label);
        let err = stderr_str(&out);
        assert!(err.contains(DONE), "{label}: {err}");
        assert_eq!(extract_counts(&err), (0, 0, 0), "{label}: {err}");
        let mut actual = fx.take_requests();
        expected.sort();
        expected.dedup();
        actual.sort();
        assert_eq!(actual, expected, "{label}: {err}");
        assert_project_parity(&vanilla, &hooked, &[], label);
    }
}

#[test]
fn a_missing_package_that_fails_to_download_is_left_to_npm() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries = [
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    let fx = Fixture::serving(Some("extra"));
    let extra = json!({ "extra": "1.0.0" });
    let vanilla = fx.project_with("vanilla", "dependencies", &extra);
    let npm = isolated_npm_cmd(&vanilla, fx.scratch.path(), &fx.cache("vanilla"))
        .args(INSTALL)
        .envs(fast_retries)
        .output()
        .unwrap();
    let hooked = fx.project_with("hooked", "dependencies", &extra);
    let out = fx
        .hooked_cmd(&hooked, &fx.cache("hooked"), &INSTALL)
        .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
        .envs(fast_retries)
        .output()
        .unwrap();
    let err = stderr_str(&out);
    assert!(err.contains("extra failed to download"), "{err}");
    assert!(!npm.status.success() && stderr_str(&npm).contains("EINTEGRITY"));
    assert_eq!(out.status.code(), npm.status.code(), "{err}");
    assert!(err.contains("EINTEGRITY"), "{err}");
    for file in ["package-lock.json", "node_modules"] {
        assert_eq!(
            hooked.join(file).exists(),
            vanilla.join(file).exists(),
            "{file}: {err}"
        );
    }
    assert!(find_reflink_leftovers(&hooked).is_empty(), "{err}");
}

#[test]
fn an_installed_tree_downloads_only_what_npm_downloads_with_a_cold_store() {
    if !assert_npm_available() {
        return;
    }
    for name in ["dev-tool", "optional-bundler"] {
        let fx = Fixture::new();
        let bundler = json!({ "optional-bundler": "1.0.0" });
        let vanilla = fx.project_with("vanilla", "optionalDependencies", &bundler);
        fx.vanilla(&vanilla, &INSTALL);
        for file in ["package-lock.json", "node_modules/.package-lock.json"] {
            let lock = fs::read_to_string(vanilla.join(file)).unwrap();
            let changed = if name == "dev-tool" {
                with_only_sha1(&lock, &fx.cache("vanilla"), name)
            } else {
                without_bundled(&lock)
            };
            fs::write(vanilla.join(file), changed).unwrap();
        }
        let manifest = vanilla.join("package.json");
        let mut root: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        root["dependencies"]["extra"] = json!("1.0.0");
        fs::write(&manifest, root.to_string()).unwrap();
        let hooked = vanilla.with_file_name("hooked");
        let copied = Command::new("cp")
            .arg("-pR")
            .args([&vanilla, &hooked])
            .status();
        assert!(copied.unwrap().success());
        fx.take_requests();

        let npm = isolated_npm_cmd(&vanilla, fx.scratch.path(), &fx.cache("cold"))
            .args(INSTALL)
            .output()
            .unwrap();
        assert_ok(&npm, name);
        let expected = tarballs(fx.take_requests());
        assert!(expected.contains(&tarball_path("extra", "1.0.0")), "{name}");

        let out = fx.hooked(&hooked, &fx.cache("hooked"), &INSTALL);
        let err = stderr_str(&out);
        assert!(!err.contains("missing packages"), "{name}: {err}");
        assert_eq!(tarballs(fx.take_requests()), expected, "{name}: {err}");
        assert_project_parity(&vanilla, &hooked, &[], name);
    }
}

#[cfg(unix)]
fn project_with_git_tools(fx: &Fixture, label: &str, tools: &[(&str, &str)]) -> PathBuf {
    let repos = fx.scratch.path().join(format!("{label}-repos"));
    let mut specs = json!({});
    for (name, build) in tools {
        let package_json = json!({
            "name": name,
            "version": "1.0.0",
            "scripts": { "prepare": "node build.js" },
        });
        let package_json = package_json.to_string();
        let files = [
            ("package.json", package_json.as_str()),
            ("build.js", *build),
            (".gitignore", "node_modules\n"),
        ];
        specs[*name] = json!(bare_git_dependency(&repos, name, &files));
    }
    let project = fx.project_with(label, "dependencies", &specs);
    if npm_major_version().unwrap_or(0) >= 12 {
        let npmrc = project.join(".npmrc");
        let registry = fs::read_to_string(&npmrc).unwrap();
        fs::write(npmrc, registry + "allow-git=all\n").unwrap();
    }
    project
}

#[cfg(unix)]
fn copy_manifests(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for file in ["package.json", ".npmrc"] {
        fs::copy(from.join(file), to.join(file)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_git_dependency_is_prepared_while_the_other_packages_are_still_downloading() {
    if !assert_npm_available() || !git_available() {
        return;
    }
    let fx = Fixture::new();
    let build = "require('fs').writeFileSync('built.js', '');\n";
    let vanilla = project_with_git_tools(&fx, "vanilla", &[("git-tool", build)]);
    let hooked = vanilla.with_file_name("hooked");
    copy_manifests(&vanilla, &hooked);
    fx.vanilla(&vanilla, &INSTALL);
    fx.take_requests();

    let (wrapper, release) = fx.held_stream_ingest();
    let prepared = "git prepared clone node_modules/git-tool";
    let out = output_releasing(
        fx.hooked_cmd(&hooked, &fx.cache("hooked"), &INSTALL)
            .env("NPM_REFLINK_BIN", &wrapper),
        120,
        Some((prepared, &release)),
    );
    assert_ok(&out, "hooked npm install");
    let err = stderr_str(&out);
    assert!(release.exists(), "{err}");
    assert!(err.contains(DONE), "{err}");
    assert_eq!(extract_counts(&err), (0, 0, 0), "{err}");
    for (path, n) in counts(&fx.take_requests()) {
        assert_eq!(n, 1, "{path}: {err}");
    }
    assert_project_parity(&vanilla, &hooked, &[], "a Git dependency");
}

#[cfg(unix)]
#[test]
fn npm_waits_for_a_git_preparation_that_outlives_the_fast_path_process() {
    if !assert_npm_available() || !git_available() {
        return;
    }
    let fx = Fixture::new();
    let build = "const fs = require('fs');\n\
         const { FAST_PATH_PID, PREPARED, RELEASE } = process.env;\n\
         fs.appendFileSync(PREPARED, 'prepare\\n');\n\
         if (FAST_PATH_PID && fs.existsSync(FAST_PATH_PID)) {\n\
           const pid = Number(fs.readFileSync(FAST_PATH_PID, 'utf8'));\n\
           fs.rmSync(FAST_PATH_PID);\n\
           process.kill(pid, 'SIGKILL');\n\
           const sleeper = new Int32Array(new SharedArrayBuffer(4));\n\
           for (let i = 0; i < 600 && !fs.existsSync(RELEASE); i += 1) Atomics.wait(sleeper, 0, 0, 50);\n\
         }\n\
         fs.writeFileSync('built.js', '');\n";
    let vanilla = project_with_git_tools(&fx, "vanilla", &[("git-tool", build)]);
    let hooked = vanilla.with_file_name("hooked");
    copy_manifests(&vanilla, &hooked);
    let scratch = |name: &str| fx.scratch.path().join(name);
    let runs = |side: &str| {
        let text = fs::read_to_string(scratch(side)).unwrap_or_default();
        text.lines().count()
    };
    let npm = isolated_npm_cmd(&vanilla, fx.scratch.path(), &fx.cache("vanilla"))
        .args(INSTALL)
        .env("PREPARED", scratch("npm-runs"))
        .output()
        .unwrap();
    assert_ok(&npm, "vanilla npm install");

    let (pid, release) = (scratch("fast-path.pid"), scratch("release-prepare"));
    let write_pid = format!(
        "case \"$PWD\" in */hooked) echo $$ > '{}';; esac",
        pid.display()
    );
    let wrapper = fx.bin_wrapper("npm-reflink-with-pid", "fast-path", &write_pid);
    let out = output_releasing(
        fx.hooked_cmd(&hooked, &fx.cache("hooked"), &INSTALL)
            .env("NPM_REFLINK_BIN", &wrapper)
            .env("PREPARED", scratch("hooked-runs"))
            .env("FAST_PATH_PID", &pid)
            .env("RELEASE", &release),
        120,
        Some(("npm waits for 1 Git preparations", &release)),
    );
    assert_ok(&out, "hooked npm install");
    let err = stderr_str(&out);
    assert!(
        err.contains("post-resolve fast-path: fallback: terminated by signal SIGKILL"),
        "{err}"
    );
    assert!(release.exists(), "{err}");
    assert_eq!(runs("hooked-runs"), runs("npm-runs"), "{err}");
    assert_project_parity(&vanilla, &hooked, &[], "an interrupted Fast-Path");
}

#[cfg(unix)]
#[test]
fn a_recorded_preparation_is_not_repeated_when_the_worker_dies_during_another() {
    if !assert_npm_available() || !git_available() {
        return;
    }
    let fx = Fixture::new();
    let first = "const fs = require('fs');\n\
         fs.appendFileSync(process.env.PREPARED, 'first\\n');\n\
         fs.writeFileSync('built.js', '');\n";
    let second = "const fs = require('fs');\n\
         const { WORKER_PID, PREPARED, RELEASE } = process.env;\n\
         fs.appendFileSync(PREPARED, 'second\\n');\n\
         if (WORKER_PID && fs.existsSync(WORKER_PID)) {\n\
           const sleeper = new Int32Array(new SharedArrayBuffer(4));\n\
           for (let i = 0; i < 600 && !fs.existsSync(RELEASE); i += 1) Atomics.wait(sleeper, 0, 0, 50);\n\
           process.kill(Number(fs.readFileSync(WORKER_PID, 'utf8')), 'SIGKILL');\n\
           fs.rmSync(WORKER_PID);\n\
         }\n\
         fs.writeFileSync('built.js', '');\n";
    let tools = [("git-first", first), ("git-second", second)];
    let vanilla = project_with_git_tools(&fx, "vanilla", &tools);
    let hooked = vanilla.with_file_name("hooked");
    copy_manifests(&vanilla, &hooked);
    let scratch = |name: &str| fx.scratch.path().join(name);
    let runs = |side: &str| {
        let text = fs::read_to_string(scratch(side)).unwrap();
        let mut runs: Vec<String> = text.lines().map(str::to_owned).collect();
        runs.sort();
        runs
    };
    let npm = isolated_npm_cmd(&vanilla, fx.scratch.path(), &fx.cache("vanilla"))
        .args(INSTALL)
        .env("PREPARED", scratch("npm-runs"))
        .output()
        .unwrap();
    assert_ok(&npm, "vanilla npm install");

    let (pid, release) = (scratch("worker.pid"), scratch("release-prepare"));
    let write_pid = format!(
        "case \"$PWD\" in */hooked) echo $$ > '{}';; esac",
        pid.display()
    );
    let wrapper = fx.bin_wrapper("npm-reflink-with-pid", "worker", &write_pid);
    let out = output_releasing(
        fx.hooked_cmd(&hooked, &fx.cache("hooked"), &INSTALL)
            .env("NPM_REFLINK_BIN", &wrapper)
            .env("PREPARED", scratch("hooked-runs"))
            .env("WORKER_PID", &pid)
            .env("RELEASE", &release),
        120,
        Some(("git prepared clone node_modules/git-first", &release)),
    );
    assert_ok(&out, "hooked npm install");
    let err = stderr_str(&out);
    assert!(release.exists() && !pid.exists(), "{err}");
    assert!(
        err.contains("fallback: git ingest failed for node_modules/git-second"),
        "{err}"
    );
    assert_eq!(runs("hooked-runs"), runs("npm-runs"), "{err}");
    let warnings = |out: &Output| {
        let text = stderr_str(out);
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| line.starts_with("npm warn"))
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };
    assert_eq!(warnings(&out), warnings(&npm), "{err}");
    if npm_major_version().unwrap_or(0) >= 11 {
        assert!(!warnings(&npm).is_empty());
    }
    assert_eq!(npm_summary(&out), npm_summary(&npm), "{err}");
    assert_project_parity(&vanilla, &hooked, &[], "a worker that died");
}
