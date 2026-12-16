//! Fast-Path Install of bundled dependencies (`bundleDependencies` / `inBundle`), end to end:
//! real npm with `hook.cjs`, a local tarball registry, local Git repositories, and an isolated
//! Package Store. Every install is compared with vanilla npm byte for byte.

#[cfg(test)]
mod common;

#[cfg(test)]
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

#[cfg(test)]
#[cfg(unix)]
use common::*;
#[cfg(test)]
#[cfg(unix)]
use serde_json::{Value, json};
#[cfg(test)]
#[cfg(unix)]
use tempfile::TempDir;

#[cfg(test)]
#[cfg(unix)]
fn npm_warnings(out: &Output) -> Vec<String> {
    stderr_str(out)
        .lines()
        .filter(|line| line.starts_with("npm warn"))
        .map(str::to_owned)
        .collect()
}

/// Asserts `actual` matches the vanilla project: identical `node_modules` tree (contents, modes,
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

/// Reads lines written by lifecycle scripts, sorted within each phase-independent run.
#[cfg(test)]
#[cfg(unix)]
fn read_sorted_log(path: &Path) -> Vec<String> {
    let mut lines: Vec<String> = fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

#[cfg(test)]
#[cfg(unix)]
fn script_append_line(marker: &str) -> String {
    format!("node -e \"require('node:fs').appendFileSync(process.env.BUNDLE_LOG, '{marker}\\n')\"")
}

#[cfg(test)]
#[cfg(unix)]
fn start_bundled_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();

        // Non-bundled `shared-dep@1.0.0` (nested inside bundler-pkg) and `shared-dep@2.0.0` (root).
        let mut shared_versions = serde_json::Map::new();
        for (ver, bin_name) in [("1.0.0", "shared-v1"), ("2.0.0", "shared-v2")] {
            let manifest = json!({
                "name": "shared-dep",
                "version": ver,
                "license": "MIT",
                "bin": { bin_name: "bin/cli.js" },
            });
            let pkg_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
            let cli_bytes = format!("#!/usr/bin/env node\nconsole.log('shared-{ver}');\n");
            let index_bytes = format!("module.exports = '{ver}';\n");
            let (tgz, integrity) = build_tgz(&[
                ("package.json", &pkg_bytes, 0o644),
                ("index.js", index_bytes.as_bytes(), 0o644),
                ("bin/cli.js", cli_bytes.as_bytes(), 0o644),
            ]);
            let tarball = format!("/shared-dep/-/shared-dep-{ver}.tgz");
            let mut version_meta = manifest;
            version_meta["dist"] = json!({
                "tarball": format!("{base}{tarball}"),
                "integrity": integrity.to_sri(),
            });
            shared_versions.insert(ver.to_owned(), version_meta);
            routes.insert(tarball, tgz);
        }
        routes.insert(
            "/shared-dep".to_owned(),
            serde_json::to_vec(&json!({
                "name": "shared-dep",
                "dist-tags": { "latest": "2.0.0" },
                "versions": shared_versions,
            }))
            .unwrap(),
        );

        // `bundler-pkg@1.0.0`: bundles `inner-a` (with nested `deep-leaf`, bin, preinstall &
        // postinstall) and scoped `@demo/inner-b` (with bin), and also has a non-bundled nested
        // dependency `shared-dep@1.0.0`.
        let bundler_manifest = json!({
            "name": "bundler-pkg",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": {
                "inner-a": "1.0.0",
                "@demo/inner-b": "1.0.0",
                "shared-dep": "1.0.0",
            },
            "bundleDependencies": ["inner-a", "@demo/inner-b"],
            "scripts": {
                "postinstall": script_append_line("bundler-postinstall"),
            },
        });
        let inner_a_manifest = json!({
            "name": "inner-a",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "deep-leaf": "1.0.0" },
            "bin": { "bcli": "bin/cli.js" },
            "scripts": {
                "preinstall": script_append_line("inner-a-preinstall"),
                "postinstall": script_append_line("inner-a-postinstall"),
            },
        });
        let deep_leaf_manifest = json!({
            "name": "deep-leaf",
            "version": "1.0.0",
            "license": "MIT",
        });
        let scoped_b_manifest = json!({
            "name": "@demo/inner-b",
            "version": "1.0.0",
            "license": "MIT",
            "bin": { "scoped-bcli": "cli.js" },
        });

        let bundler_pkg_bytes = serde_json::to_vec_pretty(&bundler_manifest).unwrap();
        let inner_a_bytes = serde_json::to_vec_pretty(&inner_a_manifest).unwrap();
        let deep_leaf_bytes = serde_json::to_vec_pretty(&deep_leaf_manifest).unwrap();
        let scoped_b_bytes = serde_json::to_vec_pretty(&scoped_b_manifest).unwrap();
        let (bundler_tgz, bundler_integrity) = build_tgz(&[
            ("package.json", &bundler_pkg_bytes, 0o644),
            ("index.js", b"module.exports = require('inner-a');\n", 0o644),
            ("node_modules/inner-a/package.json", &inner_a_bytes, 0o644),
            (
                "node_modules/inner-a/index.js",
                b"module.exports = require('deep-leaf');\n",
                0o644,
            ),
            (
                "node_modules/inner-a/bin/cli.js",
                b"#!/usr/bin/env node\nconsole.log('bcli');\n",
                0o644,
            ),
            (
                "node_modules/inner-a/node_modules/deep-leaf/package.json",
                &deep_leaf_bytes,
                0o644,
            ),
            (
                "node_modules/inner-a/node_modules/deep-leaf/index.js",
                b"module.exports = 'deep';\n",
                0o644,
            ),
            (
                "node_modules/@demo/inner-b/package.json",
                &scoped_b_bytes,
                0o644,
            ),
            (
                "node_modules/@demo/inner-b/cli.js",
                b"#!/usr/bin/env node\nconsole.log('scoped-bcli');\n",
                0o644,
            ),
        ]);
        let bundler_tarball = "/bundler-pkg/-/bundler-pkg-1.0.0.tgz";
        let mut bundler_meta = bundler_manifest;
        bundler_meta["hasInstallScript"] = json!(true);
        bundler_meta["dist"] = json!({
            "tarball": format!("{base}{bundler_tarball}"),
            "integrity": bundler_integrity.to_sri(),
        });
        routes.insert(bundler_tarball.to_owned(), bundler_tgz);
        routes.insert(
            "/bundler-pkg".to_owned(),
            serde_json::to_vec(&json!({
                "name": "bundler-pkg",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": bundler_meta },
            }))
            .unwrap(),
        );

        routes
    })
}

#[cfg(test)]
#[cfg(unix)]
fn make_project(root: &Path, registry: &LocalTarballRegistry, pkg_json: &Value) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("package.json"),
        serde_json::to_string_pretty(pkg_json).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join(".npmrc"),
        format!("registry={}\n", registry.url("/")),
    )
    .unwrap();
    root.to_path_buf()
}

#[cfg(test)]
#[cfg(unix)]
#[test]
fn registry_bundled_deps_fast_path_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let npm_major = npm_major_version().unwrap_or(11);
    let registry = start_bundled_registry();
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let vanilla_cache = work.path().join("vanilla-cache");
    let hooked_cache = work.path().join("hooked-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let base_pkg = json!({
        "name": "bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "shared-dep": "2.0.0",
        },
    });

    // Generate a real npm lockfile using vanilla `npm install --ignore-scripts`.
    let seed = make_project(&work.path().join("seed"), &registry, &base_pkg);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed vanilla npm install");

    let lock_raw = fs::read_to_string(seed.join("package-lock.json")).unwrap();
    assert!(
        lock_raw.contains("\"inBundle\": true"),
        "expected inBundle in generated lockfile:\n{lock_raw}"
    );

    let copy_seed_into = |name: &str, pkg: &Value| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, pkg);
        fs::write(dir.join("package-lock.json"), &lock_raw).unwrap();
        dir
    };

    // 1. Default `npm ci` (with prefetch into cold store, then warm Fast-Path):
    //    verifies bundled `.bin` links, non-bundled nested dep coexistence, lifecycle scripts,
    //    Hidden Lockfile, and unreviewed warnings across npm 10/11/12.
    let v_default = copy_seed_into("v-default", &base_pkg);
    let h_default = copy_seed_into("h-default", &base_pkg);
    let v_log = work.path().join("v-default.log");
    let h_log = work.path().join("h-default.log");

    let v_out = isolated_npm_cmd(&v_default, &scratch, &vanilla_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla ci");

    let h_out = hooked_npm_cmd(&h_default, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "hooked ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done"),
        "expected Fast-Path done on bundled project:\n{h_err}"
    );
    assert!(
        !h_err.contains("hook extract hook installed"),
        "bundled project must not fall back to Extract Hook:\n{h_err}"
    );

    assert_eq!(
        npm_summary(&h_out),
        npm_summary(&v_out),
        "Fast-Path `added N packages` count must match vanilla npm"
    );

    assert_project_matches(&v_default, &h_default);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out));
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/bcli")
            .symlink_metadata()
            .is_ok(),
        "bundled child bin must be linked"
    );
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/scoped-bcli")
            .symlink_metadata()
            .is_ok(),
        "scoped bundled child bin must be linked"
    );
    assert!(
        h_default
            .join("node_modules/bundler-pkg/node_modules/.bin/shared-v1")
            .symlink_metadata()
            .is_ok(),
        "non-bundled nested dep bin alongside bundled deps must be linked"
    );
    assert!(
        h_default
            .join(
                "node_modules/bundler-pkg/node_modules/inner-a/node_modules/deep-leaf/package.json"
            )
            .is_file(),
        "deeply nested bundled grandchild must be present"
    );

    // 2. Second `npm install` on the already-materialized tree hits Fast-Path `noop`.
    let noop_log = work.path().join("h-noop.log");
    let noop_out = hooked_npm_cmd(&h_default, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", &noop_log)
        .output()
        .unwrap();
    assert_ok(&noop_out, "hooked install noop");
    let noop_err = stderr_str(&noop_out);
    assert!(
        noop_err.contains("fast-path status=noop"),
        "second install should be Fast-Path noop:\n{noop_err}"
    );
    assert!(read_sorted_log(&noop_log).is_empty());

    // 3. `npm --no-rebuild-bundle ci` (pre-command flag): skips bundled `.bin` links and bundled
    //    lifecycle scripts while keeping non-bundled nested `.bin` links and bundler scripts.
    let v_no_rb = copy_seed_into("v-no-rb", &base_pkg);
    let h_no_rb = copy_seed_into("h-no-rb", &base_pkg);
    let v_no_rb_log = work.path().join("v-no-rb.log");
    let h_no_rb_log = work.path().join("h-no-rb.log");

    let v_no_rb_out = isolated_npm_cmd(&v_no_rb, &scratch, &vanilla_cache)
        .args(["--no-rebuild-bundle", "ci"])
        .env("BUNDLE_LOG", &v_no_rb_log)
        .output()
        .unwrap();
    assert_ok(&v_no_rb_out, "vanilla --no-rebuild-bundle ci");

    let h_no_rb_out = hooked_npm_cmd(&h_no_rb, &scratch, &hooked_cache, &store, &hook, true)
        .args(["--no-rebuild-bundle", "ci"])
        .env("BUNDLE_LOG", &h_no_rb_log)
        .output()
        .unwrap();
    assert_ok(&h_no_rb_out, "hooked --no-rebuild-bundle ci");
    let h_no_rb_err = stderr_str(&h_no_rb_out);
    assert!(
        h_no_rb_err.contains("fast-path status=done"),
        "expected Fast-Path done with --no-rebuild-bundle:\n{h_no_rb_err}"
    );
    assert_project_matches(&v_no_rb, &h_no_rb);
    assert_eq!(read_sorted_log(&h_no_rb_log), read_sorted_log(&v_no_rb_log));
    assert!(
        h_no_rb
            .join("node_modules/bundler-pkg/node_modules/.bin/bcli")
            .symlink_metadata()
            .is_err(),
        "--no-rebuild-bundle must skip bundled child bin"
    );
    assert!(
        h_no_rb
            .join("node_modules/bundler-pkg/node_modules/.bin/shared-v1")
            .symlink_metadata()
            .is_ok(),
        "--no-rebuild-bundle must still link non-bundled nested dep bin"
    );

    // 4. Script Policy (`allowScripts`) on npm 11 and 12:
    //    - npm 11 denies `bundler-pkg`, still runs `inner-a` (`inBundle` returns `null` -> not denied).
    //    - npm 12 denies `bundler-pkg` and skips `inner-a` (`inBundle` cannot be allowlisted),
    //      while `--dangerously-allow-all-scripts` runs both.
    if npm_major >= 11 {
        let mut deny_pkg = base_pkg.clone();
        deny_pkg["allowScripts"] = json!({
            "bundler-pkg": false,
            "inner-a": false,
        });
        let v_deny = copy_seed_into("v-deny", &deny_pkg);
        let h_deny = copy_seed_into("h-deny", &deny_pkg);
        let v_deny_log = work.path().join("v-deny.log");
        let h_deny_log = work.path().join("h-deny.log");

        let v_deny_out = isolated_npm_cmd(&v_deny, &scratch, &vanilla_cache)
            .arg("ci")
            .env("BUNDLE_LOG", &v_deny_log)
            .output()
            .unwrap();
        assert_ok(&v_deny_out, "vanilla ci allowScripts deny");

        let h_deny_out = hooked_npm_cmd(&h_deny, &scratch, &hooked_cache, &store, &hook, true)
            .arg("ci")
            .env("BUNDLE_LOG", &h_deny_log)
            .output()
            .unwrap();
        assert_ok(&h_deny_out, "hooked ci allowScripts deny");
        assert!(
            stderr_str(&h_deny_out).contains("fast-path status=done"),
            "{}",
            stderr_str(&h_deny_out)
        );
        assert_project_matches(&v_deny, &h_deny);
        assert_eq!(read_sorted_log(&h_deny_log), read_sorted_log(&v_deny_log));
        assert_eq!(npm_warnings(&h_deny_out), npm_warnings(&v_deny_out));

        if npm_major >= 12 {
            let v_all = copy_seed_into("v-all", &deny_pkg);
            let h_all = copy_seed_into("h-all", &deny_pkg);
            let v_all_log = work.path().join("v-all.log");
            let h_all_log = work.path().join("h-all.log");

            let v_all_out = isolated_npm_cmd(&v_all, &scratch, &vanilla_cache)
                .args(["ci", "--dangerously-allow-all-scripts"])
                .env("BUNDLE_LOG", &v_all_log)
                .output()
                .unwrap();
            assert_ok(&v_all_out, "vanilla ci --dangerously-allow-all-scripts");

            let h_all_out = hooked_npm_cmd(&h_all, &scratch, &hooked_cache, &store, &hook, true)
                .args(["ci", "--dangerously-allow-all-scripts"])
                .env("BUNDLE_LOG", &h_all_log)
                .output()
                .unwrap();
            assert_ok(&h_all_out, "hooked ci --dangerously-allow-all-scripts");
            assert!(stderr_str(&h_all_out).contains("fast-path status=done"));
            assert_project_matches(&v_all, &h_all);
            assert_eq!(read_sorted_log(&h_all_log), read_sorted_log(&v_all_log));
        }
    }
}

/// A lockfile can declare a bundler's `bundleDependencies` without listing the packages inside
/// its tarball (`npm install --package-lock-only` writes one when its cache path goes through a
/// symlink). `npm ci` takes them from the bundler's Store Entry, as npm takes them from the
/// tarball, and matches vanilla npm. `npm install` still falls back, so npm adds them to
/// `package-lock.json`, and the next `npm install` is a no-op.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn lockfile_omitting_bundled_packages_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let registry = start_bundled_registry();
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let vanilla_cache = work.path().join("vanilla-cache");
    let hooked_cache = work.path().join("hooked-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let pkg = json!({
        "name": "omitted-bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "shared-dep": "2.0.0",
        },
    });
    let seed = make_project(&work.path().join("seed"), &registry, &pkg);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed vanilla npm install");

    // Drop every `inBundle` entry; the bundler keeps `bundleDependencies`, and its non-bundled
    // nested `shared-dep@1.0.0` stays.
    let mut lock: Value =
        serde_json::from_str(&fs::read_to_string(seed.join("package-lock.json")).unwrap()).unwrap();
    let packages = lock["packages"].as_object_mut().unwrap();
    let before = packages.len();
    packages.retain(|_, entry| entry.get("inBundle") != Some(&json!(true)));
    assert_eq!(
        before - packages.len(),
        3,
        "expected 3 bundled entries in the seed lockfile"
    );
    assert!(packages["node_modules/bundler-pkg"]["bundleDependencies"].is_array());
    assert!(packages.contains_key("node_modules/bundler-pkg/node_modules/shared-dep"));
    let omitted_lock = format!("{}\n", serde_json::to_string_pretty(&lock).unwrap());
    let project = |name: &str| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, &pkg);
        fs::write(dir.join("package-lock.json"), &omitted_lock).unwrap();
        dir
    };

    let vanilla = project("v-ci");
    let hooked = project("h-ci");
    let v_log = work.path().join("v-ci.log");
    let h_log = work.path().join("h-ci.log");
    let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla ci");
    let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "hooked ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done")
            && h_err.contains("bundled packages missing from the lockfile: added 3"),
        "expected a Fast-Path Install with the omitted bundled packages:\n{h_err}"
    );
    // npm leaves `package-lock.json` alone and records the bundle in the Hidden Lockfile.
    assert_eq!(
        fs::read_to_string(hooked.join("package-lock.json")).unwrap(),
        omitted_lock
    );
    assert!(
        fs::read_to_string(hooked.join("node_modules/.package-lock.json"))
            .unwrap()
            .contains("\"inBundle\": true")
    );
    assert_project_matches(&vanilla, &hooked);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out));
    assert_eq!(npm_summary(&h_out), npm_summary(&v_out));

    // `npm install` over that tree falls back: npm writes the bundled entries into
    // `package-lock.json`, as vanilla npm does, and the next `npm install` is a no-op.
    let v_install = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("v-install.log"))
        .output()
        .unwrap();
    assert_ok(&v_install, "vanilla install");
    let h_install = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("h-install.log"))
        .output()
        .unwrap();
    assert_ok(&h_install, "hooked install");
    let h_err = stderr_str(&h_install);
    assert!(
        h_err.contains("fast-path status=fallback"),
        "`npm install` must leave the lockfile to npm:\n{h_err}"
    );
    assert!(
        fs::read_to_string(hooked.join("package-lock.json"))
            .unwrap()
            .contains("\"inBundle\": true"),
        "npm should add the bundled entries to package-lock.json"
    );
    assert_project_matches(&vanilla, &hooked);
    let noop = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("h-noop.log"))
        .output()
        .unwrap();
    assert_ok(&noop, "hooked install noop");
    assert!(
        stderr_str(&noop).contains("fast-path status=noop"),
        "{}",
        stderr_str(&noop)
    );
}

#[cfg(test)]
#[cfg(unix)]
fn create_git_bundler_repo(dir: &Path) -> String {
    fs::create_dir_all(dir.join("node_modules/git-inner/bin")).unwrap();
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "git-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "git-inner": "1.0.0" },
            "bundleDependencies": ["git-inner"],
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("index.js"),
        "module.exports = require('git-inner');\n",
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "git-inner",
            "version": "1.0.0",
            "license": "MIT",
            "bin": { "git-inner-cli": "bin/cli.js" },
            "scripts": {
                "postinstall": script_append_line("git-inner-postinstall"),
            },
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/index.js"),
        "module.exports = 'from-git-bundle';\n",
    )
    .unwrap();
    fs::write(
        dir.join("node_modules/git-inner/bin/cli.js"),
        "#!/usr/bin/env node\nconsole.log('git-inner');\n",
    )
    .unwrap();

    git(dir, &["init", "-q"]);
    git(dir, &["add", "-f", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
    git(dir, &["rev-parse", "HEAD"])
}

#[cfg(test)]
#[cfg(unix)]
#[test]
fn git_bundler_fast_path_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() || !git_available() {
        return;
    }
    let work = TempDir::new().unwrap();
    // Canonicalize so macOS `/var -> /private/var` doesn't make npm's
    // cacache git-clone dir look like a symlink to Arborist's loadActual
    // when DirFetcher packs bundled deps via npm-packlist.
    let work_root = fs::canonicalize(work.path()).unwrap();
    let scratch = work_root.join("scratch");
    let home = work_root.join("home");
    let store = work_root.join("store");
    let cache = work_root.join("cache");
    let v_cache = work_root.join("v-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let repo = work_root.join("repo-git-bundler");
    let sha = create_git_bundler_repo(&repo);
    let git_spec = format!("git+file://{}#{sha}", repo.display());

    let pkg_json = json!({
        "name": "git-bundle-app",
        "version": "1.0.0",
        "dependencies": {
            "git-bundler": git_spec,
        },
    });
    let npmrc = "allow-git=all\n";

    // Seed lockfile with vanilla npm.
    let seed = work_root.join("seed");
    fs::create_dir_all(&seed).unwrap();
    fs::write(
        seed.join("package.json"),
        serde_json::to_string_pretty(&pkg_json).unwrap(),
    )
    .unwrap();
    fs::write(seed.join(".npmrc"), npmrc).unwrap();
    let seed_out = isolated_npm_cmd(&seed, &scratch, &v_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_ok(&seed_out, "seed git bundler");
    let lock_raw = fs::read_to_string(seed.join("package-lock.json")).unwrap();
    assert!(
        lock_raw.contains("\"inBundle\": true"),
        "expected inBundle for git bundler child:\n{lock_raw}"
    );

    let make_copy = |name: &str| -> PathBuf {
        let dir = work_root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg_json).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("package-lock.json"), &lock_raw).unwrap();
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        dir
    };

    // A cold install prepares the Git bundler on the Fast-Path and matches vanilla `npm ci`.
    let v_proj = make_copy("vanilla");
    let v_log = work_root.join("v-git.log");
    let v_out = isolated_npm_cmd(&v_proj, &scratch, &v_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla git bundler ci");
    let cold = make_copy("cold");
    let cold_log = work_root.join("cold.log");
    let cold_out = hooked_npm_cmd(&cold, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &cold_log)
        .output()
        .unwrap();
    assert_ok(&cold_out, "cold git bundler ci");
    let cold_err = stderr_str(&cold_out);
    assert!(
        cold_err.contains("hook git prepared clone node_modules/git-bundler")
            && cold_err.contains("fast-path status=done")
            && !cold_err.contains("hook extract hook installed"),
        "expected the Fast-Path to prepare the Git bundler:\n{cold_err}"
    );
    assert_project_matches(&v_proj, &cold);
    assert_eq!(read_sorted_log(&cold_log), read_sorted_log(&v_log));

    // A warm install in a fresh directory serves the recorded Git bundler from the store.
    let h_proj = make_copy("fast-path");
    let h_log = work_root.join("h-git.log");
    let h_out = hooked_npm_cmd(&h_proj, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_ok(&h_out, "warm git bundler ci");
    let h_err = stderr_str(&h_out);
    assert!(
        h_err.contains("fast-path status=done")
            && !h_err.contains("hook git prepared clone")
            && !h_err.contains("hook extract hook installed"),
        "expected a Fast-Path hit for the recorded Git bundler:\n{h_err}"
    );
    assert_project_matches(&v_proj, &h_proj);
    assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log));
    assert!(
        h_proj
            .join("node_modules/git-bundler/node_modules/.bin/git-inner-cli")
            .symlink_metadata()
            .is_ok(),
        "Git bundler child bin must be linked"
    );
}
