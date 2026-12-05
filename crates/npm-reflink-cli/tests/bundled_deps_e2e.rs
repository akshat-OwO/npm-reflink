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
    process::{Command, Output},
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
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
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

#[cfg(test)]
#[cfg(unix)]
fn npm_warnings(out: &Output) -> Vec<String> {
    stderr(out)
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
    assert_success("seed vanilla npm install", &seed_out);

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

    // 0. `npm-reflink plan --all-reasons --json` reports eligible with zero reasons (no
    //    false-positive MissingIntegrity on `inBundle: true` entries without integrity/resolved).
    let fake_npm = work.path().join("fake-npm");
    fs::create_dir_all(&fake_npm).unwrap();
    fs::write(
        fake_npm.join("package.json"),
        r#"{"name":"npm","version":"11.20.0"}"#,
    )
    .unwrap();
    let plan_out = Command::new(bin_path())
        .args(["plan", "--all-reasons", "--json", "--cwd"])
        .arg(&h_default)
        .arg("--node")
        .arg(fake_npm.join("bin/node"))
        .arg("--npm-dir")
        .arg(&fake_npm)
        .args(["--", "ci"])
        .env("HOME", &scratch)
        .env("npm_config_userconfig", scratch.join("none.npmrc"))
        .env("npm_config_globalconfig", scratch.join("none-global.npmrc"))
        .env_remove("NODE_ENV")
        .output()
        .unwrap();
    assert_success("plan --all-reasons --json on bundled project", &plan_out);
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).unwrap();
    assert_eq!(
        plan_json,
        json!({ "status": "eligible", "reasons": [] }),
        "expected eligible plan without false-positive reasons:\n{plan_json}"
    );

    let v_out = isolated_npm_cmd(&v_default, &scratch, &vanilla_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_success("vanilla ci", &v_out);

    let h_out = hooked_npm_cmd(&h_default, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_success("hooked ci", &h_out);
    let h_err = stderr(&h_out);
    assert!(
        h_err.contains("fast-path status=done"),
        "expected Fast-Path done on bundled project:\n{h_err}"
    );
    assert!(
        !h_err.contains("hook extract hook installed"),
        "bundled project must not fall back to Extract Hook:\n{h_err}"
    );

    let added_prefix = |out: &std::process::Output| -> String {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("added "))
            .unwrap_or_default()
            .split(" in ")
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(
        added_prefix(&h_out),
        added_prefix(&v_out),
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
    assert_success("hooked install noop", &noop_out);
    let noop_err = stderr(&noop_out);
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
    assert_success("vanilla --no-rebuild-bundle ci", &v_no_rb_out);

    let h_no_rb_out = hooked_npm_cmd(&h_no_rb, &scratch, &hooked_cache, &store, &hook, true)
        .args(["--no-rebuild-bundle", "ci"])
        .env("BUNDLE_LOG", &h_no_rb_log)
        .output()
        .unwrap();
    assert_success("hooked --no-rebuild-bundle ci", &h_no_rb_out);
    let h_no_rb_err = stderr(&h_no_rb_out);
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

    // 4. `npm ci --ignore-scripts`: skips all scripts, keeps bundled `.bin` links.
    let v_ign = copy_seed_into("v-ign", &base_pkg);
    let h_ign = copy_seed_into("h-ign", &base_pkg);
    let v_ign_log = work.path().join("v-ign.log");
    let h_ign_log = work.path().join("h-ign.log");

    let v_ign_out = isolated_npm_cmd(&v_ign, &scratch, &vanilla_cache)
        .args(["ci", "--ignore-scripts"])
        .env("BUNDLE_LOG", &v_ign_log)
        .output()
        .unwrap();
    assert_success("vanilla ci --ignore-scripts", &v_ign_out);

    let h_ign_out = hooked_npm_cmd(&h_ign, &scratch, &hooked_cache, &store, &hook, true)
        .args(["ci", "--ignore-scripts"])
        .env("BUNDLE_LOG", &h_ign_log)
        .output()
        .unwrap();
    assert_success("hooked ci --ignore-scripts", &h_ign_out);
    assert!(stderr(&h_ign_out).contains("fast-path status=done"));
    assert_project_matches(&v_ign, &h_ign);
    assert!(read_sorted_log(&h_ign_log).is_empty());
    assert!(read_sorted_log(&v_ign_log).is_empty());

    // 5. Script Policy (`allowScripts`) on npm 11 and 12:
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
        assert_success("vanilla ci allowScripts deny", &v_deny_out);

        let h_deny_out = hooked_npm_cmd(&h_deny, &scratch, &hooked_cache, &store, &hook, true)
            .arg("ci")
            .env("BUNDLE_LOG", &h_deny_log)
            .output()
            .unwrap();
        assert_success("hooked ci allowScripts deny", &h_deny_out);
        assert!(
            stderr(&h_deny_out).contains("fast-path status=done"),
            "{}",
            stderr(&h_deny_out)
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
            assert_success("vanilla ci --dangerously-allow-all-scripts", &v_all_out);

            let h_all_out = hooked_npm_cmd(&h_all, &scratch, &hooked_cache, &store, &hook, true)
                .args(["ci", "--dangerously-allow-all-scripts"])
                .env("BUNDLE_LOG", &h_all_log)
                .output()
                .unwrap();
            assert_success("hooked ci --dangerously-allow-all-scripts", &h_all_out);
            assert!(stderr(&h_all_out).contains("fast-path status=done"));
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
    assert_success("seed vanilla npm install", &seed_out);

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
    let added = |out: &Output| -> String {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("added "))
            .and_then(|l| l.split(" in ").next())
            .unwrap_or_default()
            .to_owned()
    };

    for (label, args) in [
        ("ci", vec!["ci"]),
        ("no-rebuild-bundle", vec!["--no-rebuild-bundle", "ci"]),
    ] {
        let vanilla = project(&format!("v-{label}"));
        let hooked = project(&format!("h-{label}"));
        let v_log = work.path().join(format!("v-{label}.log"));
        let h_log = work.path().join(format!("h-{label}.log"));
        let v_out = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
            .args(&args)
            .env("BUNDLE_LOG", &v_log)
            .output()
            .unwrap();
        assert_success(&format!("vanilla {label}"), &v_out);
        let h_out = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
            .args(&args)
            .env("BUNDLE_LOG", &h_log)
            .output()
            .unwrap();
        assert_success(&format!("hooked {label}"), &h_out);
        let h_err = stderr(&h_out);
        assert!(
            h_err.contains("fast-path status=done")
                && h_err.contains("bundled packages missing from the lockfile: added 3"),
            "expected a Fast-Path Install with the omitted bundled packages ({label}):\n{h_err}"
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
        assert_eq!(read_sorted_log(&h_log), read_sorted_log(&v_log), "{label}");
        assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out), "{label}");
        assert_eq!(added(&h_out), added(&v_out), "{label}");
    }

    // One bundler's children listed and another's omitted (an alias of the same package): each
    // bundled package is planned once, so its scripts run as often as with vanilla npm.
    let mixed_pkg = json!({
        "name": "mixed-bundle-demo",
        "version": "1.0.0",
        "dependencies": {
            "bundler-pkg": "1.0.0",
            "bundler-alias": "npm:bundler-pkg@1.0.0",
            "shared-dep": "2.0.0",
        },
    });
    let mixed_seed = make_project(&work.path().join("seed-mixed"), &registry, &mixed_pkg);
    let mixed_seed_out = isolated_npm_cmd(&mixed_seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("seed mixed vanilla npm install", &mixed_seed_out);
    let mut mixed_lock: Value =
        serde_json::from_str(&fs::read_to_string(mixed_seed.join("package-lock.json")).unwrap())
            .unwrap();
    let mixed_packages = mixed_lock["packages"].as_object_mut().unwrap();
    let before = mixed_packages.len();
    mixed_packages.retain(|loc, entry| {
        !(loc.starts_with("node_modules/bundler-alias/")
            && entry.get("inBundle") == Some(&json!(true)))
    });
    assert_eq!(before - mixed_packages.len(), 3);
    assert!(mixed_packages.contains_key("node_modules/bundler-pkg/node_modules/inner-a"));
    let mixed_lock = format!("{}\n", serde_json::to_string_pretty(&mixed_lock).unwrap());
    let mixed_project = |name: &str| -> PathBuf {
        let dir = make_project(&work.path().join(name), &registry, &mixed_pkg);
        fs::write(dir.join("package-lock.json"), &mixed_lock).unwrap();
        dir
    };
    let v_mixed = mixed_project("v-mixed");
    let h_mixed = mixed_project("h-mixed");
    let v_mixed_log = work.path().join("v-mixed.log");
    let h_mixed_log = work.path().join("h-mixed.log");
    // npm 12 skips dependency scripts unless allowed, and the count below needs them to run.
    let mut mixed_args = vec!["ci"];
    if npm_major_version().unwrap_or(11) >= 12 {
        mixed_args.push("--dangerously-allow-all-scripts");
    }
    let v_mixed_out = isolated_npm_cmd(&v_mixed, &scratch, &vanilla_cache)
        .args(&mixed_args)
        .env("BUNDLE_LOG", &v_mixed_log)
        .output()
        .unwrap();
    assert_success("vanilla mixed ci", &v_mixed_out);
    let h_mixed_out = hooked_npm_cmd(&h_mixed, &scratch, &hooked_cache, &store, &hook, true)
        .args(&mixed_args)
        .env("BUNDLE_LOG", &h_mixed_log)
        .output()
        .unwrap();
    assert_success("hooked mixed ci", &h_mixed_out);
    let h_mixed_err = stderr(&h_mixed_out);
    assert!(
        h_mixed_err.contains("fast-path status=done")
            && h_mixed_err.contains("bundled packages missing from the lockfile: added 3"),
        "expected a Fast-Path Install adding only the alias's bundled packages:\n{h_mixed_err}"
    );
    assert_project_matches(&v_mixed, &h_mixed);
    let h_mixed_lines = read_sorted_log(&h_mixed_log);
    assert_eq!(
        h_mixed_lines
            .iter()
            .filter(|line| *line == "inner-a-postinstall")
            .count(),
        2,
        "one `inner-a` postinstall per bundler copy"
    );
    assert_eq!(h_mixed_lines, read_sorted_log(&v_mixed_log));
    assert_eq!(added(&h_mixed_out), added(&v_mixed_out));

    // `npm install` over that tree falls back: npm writes the bundled entries into
    // `package-lock.json`, as vanilla npm does, and the next `npm install` is a no-op.
    let vanilla = work.path().join("v-ci");
    let hooked = work.path().join("h-ci");
    let v_install = isolated_npm_cmd(&vanilla, &scratch, &vanilla_cache)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("v-install.log"))
        .output()
        .unwrap();
    assert_success("vanilla install", &v_install);
    let h_install = hooked_npm_cmd(&hooked, &scratch, &hooked_cache, &store, &hook, true)
        .arg("install")
        .env("BUNDLE_LOG", work.path().join("h-install.log"))
        .output()
        .unwrap();
    assert_success("hooked install", &h_install);
    let h_err = stderr(&h_install);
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
    assert_success("hooked install noop", &noop);
    assert!(
        stderr(&noop).contains("fast-path status=noop"),
        "{}",
        stderr(&noop)
    );
}

#[cfg(test)]
#[cfg(unix)]
fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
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

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert_success(&format!("git {}", args.join(" ")), &out);
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    run_git(&["init", "-q"]);
    run_git(&["add", "-f", "."]);
    run_git(&["commit", "-q", "-m", "init"]);
    run_git(&["rev-parse", "HEAD"])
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
    assert_success("seed git bundler", &seed_out);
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

    // With the prefetch on, a cold install prepares the Git bundler on the Fast-Path, in a
    // store of its own, and matches vanilla `npm ci`.
    let v_cold = make_copy("vanilla-cold");
    let v_cold_log = work_root.join("v-cold.log");
    let v_cold_out = isolated_npm_cmd(&v_cold, &scratch, &v_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_cold_log)
        .output()
        .unwrap();
    assert_success("vanilla cold git bundler ci", &v_cold_out);
    let cold = make_copy("cold");
    let cold_log = work_root.join("cold.log");
    let cold_out = hooked_npm_cmd(
        &cold,
        &scratch,
        &work_root.join("cold-cache"),
        &work_root.join("cold-store"),
        &hook,
        true,
    )
    .arg("ci")
    .env("BUNDLE_LOG", &cold_log)
    .output()
    .unwrap();
    assert_success("cold git bundler ci", &cold_out);
    let cold_err = stderr(&cold_out);
    assert!(
        cold_err.contains("hook git prepared clone node_modules/git-bundler")
            && cold_err.contains("fast-path status=done")
            && !cold_err.contains("hook extract hook installed"),
        "expected the Fast-Path to prepare the Git bundler:\n{cold_err}"
    );
    assert_project_matches(&v_cold, &cold);
    assert_eq!(read_sorted_log(&cold_log), read_sorted_log(&v_cold_log));

    // With `NPM_REFLINK_PREFETCH=0`, the first hooked install misses the Git Memo and records
    // the prepared Git bundler via the Extract Hook.
    let warm = make_copy("warm");
    let warm_log = work_root.join("warm.log");
    let warm_out = hooked_npm_cmd(&warm, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &warm_log)
        .env("NPM_REFLINK_PREFETCH", "0")
        .output()
        .unwrap();
    assert_success("warm git bundler ci", &warm_out);
    let warm_err = stderr(&warm_out);
    assert!(
        warm_err.contains("hook git miss (not-recorded)") && warm_err.contains("\"recorded\":true"),
        "expected Extract Hook to record Git bundler:\n{warm_err}"
    );

    // Second hooked install in a fresh directory takes the Fast-Path and matches vanilla `npm ci`.
    let v_proj = make_copy("vanilla");
    let h_proj = make_copy("fast-path");
    let v_log = work_root.join("v-git.log");
    let h_log = work_root.join("h-git.log");

    let v_out = isolated_npm_cmd(&v_proj, &scratch, &v_cache)
        .arg("ci")
        .env("BUNDLE_LOG", &v_log)
        .output()
        .unwrap();
    assert_success("vanilla git bundler ci", &v_out);

    let h_out = hooked_npm_cmd(&h_proj, &scratch, &cache, &store, &hook, true)
        .arg("ci")
        .env("BUNDLE_LOG", &h_log)
        .output()
        .unwrap();
    assert_success("fast-path git bundler ci", &h_out);
    let h_err = stderr(&h_out);
    assert!(
        h_err.contains("fast-path status=done"),
        "expected Fast-Path done for cached Git bundler:\n{h_err}"
    );
    assert!(
        !h_err.contains("hook extract hook installed"),
        "cached Git bundler must not fall back:\n{h_err}"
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

#[cfg(test)]
#[cfg(unix)]
#[test]
fn bundled_deps_fall_back_on_store_mismatch_and_nested_shrinkwrap() {
    if !assert_npm_available() {
        return;
    }
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let cache = work.path().join("cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    // Build two tarballs:
    // 1. `missing-child-bundler@1.0.0`: declares `bundleDependencies: ["ghost"]` but tarball omits
    //    `node_modules/ghost`, while lockfile expects `inBundle: true` `ghost`.
    // 2. `shrinkwrap-bundler@1.0.0`: bundles `inner-sw` which contains `npm-shrinkwrap.json`.
    let registry = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();

        let ghost_manifest = json!({
            "name": "ghost",
            "version": "1.0.0",
            "license": "MIT",
        });
        let ghost_bytes = serde_json::to_vec_pretty(&ghost_manifest).unwrap();
        let (ghost_tgz, ghost_int) = build_tgz(&[("package.json", &ghost_bytes, 0o644)]);
        let ghost_path = "/ghost/-/ghost-1.0.0.tgz";
        let mut ghost_meta = ghost_manifest;
        ghost_meta["dist"] = json!({
            "tarball": format!("{base}{ghost_path}"),
            "integrity": ghost_int.to_sri(),
        });
        routes.insert(ghost_path.to_owned(), ghost_tgz);
        routes.insert(
            "/ghost".to_owned(),
            serde_json::to_vec(&json!({
                "name": "ghost",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": ghost_meta },
            }))
            .unwrap(),
        );

        let missing_manifest = json!({
            "name": "missing-child-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "ghost": "1.0.0" },
            "bundleDependencies": ["ghost"],
        });
        let missing_bytes = serde_json::to_vec_pretty(&missing_manifest).unwrap();
        let (missing_tgz, missing_int) = build_tgz(&[("package.json", &missing_bytes, 0o644)]);
        let missing_path = "/missing-child-bundler/-/missing-child-bundler-1.0.0.tgz";
        let mut missing_meta = missing_manifest;
        missing_meta["dist"] = json!({
            "tarball": format!("{base}{missing_path}"),
            "integrity": missing_int.to_sri(),
        });
        routes.insert(missing_path.to_owned(), missing_tgz);
        routes.insert(
            "/missing-child-bundler".to_owned(),
            serde_json::to_vec(&json!({
                "name": "missing-child-bundler",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": missing_meta },
            }))
            .unwrap(),
        );

        let sw_manifest = json!({
            "name": "shrinkwrap-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "inner-sw": "1.0.0" },
            "bundleDependencies": ["inner-sw"],
        });
        let sw_bytes = serde_json::to_vec_pretty(&sw_manifest).unwrap();
        let inner_sw_pkg = br#"{"name":"inner-sw","version":"1.0.0"}"#;
        let inner_sw_lock = br#"{"name":"inner-sw","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"inner-sw","version":"1.0.0"}}}"#;
        let (sw_tgz, sw_int) = build_tgz(&[
            ("package.json", &sw_bytes, 0o644),
            ("node_modules/inner-sw/package.json", inner_sw_pkg, 0o644),
            (
                "node_modules/inner-sw/npm-shrinkwrap.json",
                inner_sw_lock,
                0o644,
            ),
        ]);
        let sw_path = "/shrinkwrap-bundler/-/shrinkwrap-bundler-1.0.0.tgz";
        let mut sw_meta = sw_manifest;
        sw_meta["dist"] = json!({
            "tarball": format!("{base}{sw_path}"),
            "integrity": sw_int.to_sri(),
        });
        routes.insert(sw_path.to_owned(), sw_tgz);
        routes.insert(
            "/shrinkwrap-bundler".to_owned(),
            serde_json::to_vec(&json!({
                "name": "shrinkwrap-bundler",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": sw_meta },
            }))
            .unwrap(),
        );

        routes
    });

    // Case 1: Lockfile expects `inBundle: true` child that is missing from bundler tarball.
    // Populate Store Entry first via `npm install --ignore-scripts` (extract hook), then run
    // Fast-Path with a lockfile claiming `ghost` is `inBundle: true` inside the bundler.
    let p_missing = make_project(
        &work.path().join("p-missing"),
        &registry,
        &json!({
            "name": "missing-case",
            "version": "1.0.0",
            "dependencies": { "missing-child-bundler": "1.0.0" },
        }),
    );
    let seed = isolated_npm_cmd(&p_missing, &scratch, &cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("seed missing-child-bundler", &seed);
    let mut lock: Value =
        serde_json::from_str(&fs::read_to_string(p_missing.join("package-lock.json")).unwrap())
            .unwrap();
    // Claim `ghost` is bundled inside `missing-child-bundler` (not hoisted) so Fast-Path verifies
    // the bundler Store Entry and detects the missing bundled directory.
    let pkgs = lock["packages"].as_object_mut().unwrap();
    pkgs.remove("node_modules/ghost");
    pkgs.insert(
        "node_modules/missing-child-bundler/node_modules/ghost".to_owned(),
        json!({
            "version": "1.0.0",
            "inBundle": true,
        }),
    );
    fs::write(
        p_missing.join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    let out = hooked_npm_cmd(&p_missing, &scratch, &cache, &store, &hook, true)
        .args(["ci", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("fallback on missing bundled child", &out);
    let err = stderr(&out);
    assert!(
        err.contains("bundled-mismatch"),
        "expected bundled-mismatch fallback:\n{err}"
    );
    assert!(
        err.contains("hook extract hook installed"),
        "expected fallback to Extract Hook:\n{err}"
    );

    // Case 2: Bundled package inside Store Entry contains `npm-shrinkwrap.json` (not flagged in
    // lockfile) -> Store Entry verification catches it and falls back cleanly to npm.
    let p_sw = make_project(
        &work.path().join("p-sw"),
        &registry,
        &json!({
            "name": "sw-case",
            "version": "1.0.0",
            "dependencies": { "shrinkwrap-bundler": "1.0.0" },
        }),
    );
    let seed_sw = isolated_npm_cmd(&p_sw, &scratch, &cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("seed shrinkwrap-bundler", &seed_sw);
    let mut sw_lock: Value =
        serde_json::from_str(&fs::read_to_string(p_sw.join("package-lock.json")).unwrap()).unwrap();
    // Clear `hasShrinkwrap` if npm recorded it so we specifically exercise Store Entry detection.
    if let Some(child) = sw_lock["packages"]
        .get_mut("node_modules/shrinkwrap-bundler/node_modules/inner-sw")
        .and_then(Value::as_object_mut)
    {
        child.remove("hasShrinkwrap");
    }
    fs::write(
        p_sw.join("package-lock.json"),
        serde_json::to_string_pretty(&sw_lock).unwrap(),
    )
    .unwrap();
    let sw_out = hooked_npm_cmd(&p_sw, &scratch, &cache, &store, &hook, true)
        .args(["ci", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("fallback on nested shrinkwrap inside bundle", &sw_out);
    let sw_err = stderr(&sw_out);
    assert!(
        sw_err.contains("bundled-mismatch") && sw_err.contains("npm-shrinkwrap.json"),
        "expected bundled-mismatch fallback for nested shrinkwrap:\n{sw_err}"
    );

    // Case 3: Bundled child dependency range in `package-lock.json` drifts from the unpacked
    // tarball manifest (`1.0.0` -> `^1.0.0`). Fast-Path must fall back with `bundled-mismatch` so
    // `node_modules/.package-lock.json` records the unpacked manifest's range like vanilla npm.
    let drift_registry = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        let drift_manifest = json!({
            "name": "drift-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": { "inner-drift": "1.0.0" },
            "bundleDependencies": ["inner-drift"],
        });
        let drift_bytes = serde_json::to_vec_pretty(&drift_manifest).unwrap();
        let inner_bytes = serde_json::to_vec_pretty(&json!({
            "name": "inner-drift",
            "version": "1.0.0",
            "dependencies": { "leaf-drift": "1.0.0" },
        }))
        .unwrap();
        let leaf_bytes = serde_json::to_vec_pretty(&json!({
            "name": "leaf-drift",
            "version": "1.0.0",
        }))
        .unwrap();
        let (drift_tgz, drift_int) = build_tgz(&[
            ("package.json", &drift_bytes, 0o644),
            ("node_modules/inner-drift/package.json", &inner_bytes, 0o644),
            (
                "node_modules/inner-drift/node_modules/leaf-drift/package.json",
                &leaf_bytes,
                0o644,
            ),
        ]);
        let drift_path = "/drift-bundler/-/drift-bundler-1.0.0.tgz";
        let mut drift_meta = drift_manifest;
        drift_meta["dist"] = json!({
            "tarball": format!("{base}{drift_path}"),
            "integrity": drift_int.to_sri(),
        });
        routes.insert(drift_path.to_owned(), drift_tgz);
        routes.insert(
            "/drift-bundler".to_owned(),
            serde_json::to_vec(&json!({
                "name": "drift-bundler",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": drift_meta },
            }))
            .unwrap(),
        );
        routes
    });
    let p_drift_seed = make_project(
        &work.path().join("p-drift-seed"),
        &drift_registry,
        &json!({
            "name": "drift-case",
            "version": "1.0.0",
            "dependencies": { "drift-bundler": "1.0.0" },
        }),
    );
    let seed_drift = isolated_npm_cmd(&p_drift_seed, &scratch, &cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("seed drift-bundler", &seed_drift);
    let mut drift_lock: Value =
        serde_json::from_str(&fs::read_to_string(p_drift_seed.join("package-lock.json")).unwrap())
            .unwrap();
    drift_lock["packages"]["node_modules/drift-bundler/node_modules/inner-drift"]["dependencies"]
        ["leaf-drift"] = json!("^1.0.0");
    let drift_lock_str = serde_json::to_string_pretty(&drift_lock).unwrap();

    let p_drift_v = make_project(
        &work.path().join("p-drift-v"),
        &drift_registry,
        &json!({
            "name": "drift-case",
            "version": "1.0.0",
            "dependencies": { "drift-bundler": "1.0.0" },
        }),
    );
    fs::write(p_drift_v.join("package-lock.json"), &drift_lock_str).unwrap();
    let p_drift_h = make_project(
        &work.path().join("p-drift-h"),
        &drift_registry,
        &json!({
            "name": "drift-case",
            "version": "1.0.0",
            "dependencies": { "drift-bundler": "1.0.0" },
        }),
    );
    fs::write(p_drift_h.join("package-lock.json"), &drift_lock_str).unwrap();

    let drift_v_out = isolated_npm_cmd(&p_drift_v, &scratch, &cache)
        .args(["ci", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("vanilla ci on drifted bundled metadata", &drift_v_out);
    let drift_h_out = hooked_npm_cmd(&p_drift_h, &scratch, &cache, &store, &hook, true)
        .args(["ci", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("hooked ci on drifted bundled metadata", &drift_h_out);
    let drift_err = stderr(&drift_h_out);
    assert!(
        drift_err.contains("bundled-mismatch"),
        "expected bundled-mismatch fallback on bundled metadata drift:\n{drift_err}"
    );
    assert_project_matches(&p_drift_v, &p_drift_h);
}

#[cfg(test)]
#[cfg(unix)]
#[test]
fn optional_bundled_script_failure_matches_vanilla_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }

    let npm_major = npm_major_version().unwrap_or(11);
    let work = TempDir::new().unwrap();
    let scratch = work.path().join("scratch");
    let home = work.path().join("home");
    let store = work.path().join("store");
    let vanilla_cache = work.path().join("v-cache");
    let hooked_cache = work.path().join("h-cache");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&home).unwrap();
    let hook = write_isolated_hook(&home);

    let registry = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        for name in ["req-a", "req-b", "req-c"] {
            let manifest = json!({ "name": name, "version": "1.0.0", "license": "MIT" });
            let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
            let (tgz, integrity) = build_tgz(&[
                ("package.json", &bytes, 0o644),
                ("index.js", b"module.exports = true;\n", 0o644),
            ]);
            let tgz_path = format!("/{name}/-/{name}-1.0.0.tgz");
            let mut meta = manifest;
            meta["dist"] = json!({
                "tarball": format!("{base}{tgz_path}"),
                "integrity": integrity.to_sri(),
            });
            routes.insert(tgz_path, tgz);
            routes.insert(
                format!("/{name}"),
                serde_json::to_vec(&json!({
                    "name": name,
                    "dist-tags": { "latest": "1.0.0" },
                    "versions": { "1.0.0": meta },
                }))
                .unwrap(),
            );
        }

        // Optional bundler carrying TWO bundled children: `bad-child` (failing `postinstall`) and
        // `good-child` (healthy sibling with a bin). When `bad-child`'s `postinstall` fails, npm
        // prunes the entire optional bundler and both bundled children, while `added N packages`
        // only subtracts the 1 counted bundler (leaving `added 3 packages` for req-a/b/c).
        let opt_manifest = json!({
            "name": "opt-bundler",
            "version": "1.0.0",
            "license": "MIT",
            "dependencies": {
                "bad-child": "1.0.0",
                "good-child": "1.0.0",
            },
            "bundleDependencies": ["bad-child", "good-child"],
        });
        let opt_bytes = serde_json::to_vec_pretty(&opt_manifest).unwrap();
        let bad_bytes = serde_json::to_vec_pretty(&json!({
            "name": "bad-child",
            "version": "1.0.0",
            "scripts": {
                "postinstall": "node -e \"process.exit(1)\"",
            },
        }))
        .unwrap();
        let good_bytes = serde_json::to_vec_pretty(&json!({
            "name": "good-child",
            "version": "1.0.0",
            "bin": { "good-child-bin": "bin/cli.js" },
        }))
        .unwrap();
        let (opt_tgz, opt_int) = build_tgz(&[
            ("package.json", &opt_bytes, 0o644),
            ("node_modules/bad-child/package.json", &bad_bytes, 0o644),
            ("node_modules/good-child/package.json", &good_bytes, 0o644),
            (
                "node_modules/good-child/bin/cli.js",
                b"#!/usr/bin/env node\nconsole.log('good');\n",
                0o755,
            ),
        ]);
        let opt_path = "/opt-bundler/-/opt-bundler-1.0.0.tgz";
        let mut opt_meta = opt_manifest;
        opt_meta["dist"] = json!({
            "tarball": format!("{base}{opt_path}"),
            "integrity": opt_int.to_sri(),
        });
        routes.insert(opt_path.to_owned(), opt_tgz);
        routes.insert(
            "/opt-bundler".to_owned(),
            serde_json::to_vec(&json!({
                "name": "opt-bundler",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": opt_meta },
            }))
            .unwrap(),
        );
        routes
    });

    let pkg_json = json!({
        "name": "opt-bundle-app",
        "version": "1.0.0",
        "dependencies": {
            "req-a": "1.0.0",
            "req-b": "1.0.0",
            "req-c": "1.0.0",
        },
        "optionalDependencies": {
            "opt-bundler": "1.0.0",
        },
    });

    let seed = make_project(&work.path().join("seed"), &registry, &pkg_json);
    let seed_out = isolated_npm_cmd(&seed, &scratch, &vanilla_cache)
        .args(["install", "--ignore-scripts"])
        .output()
        .unwrap();
    assert_success("seed optional bundler", &seed_out);
    let lock_raw = fs::read_to_string(seed.join("package-lock.json")).unwrap();

    let v_proj = make_project(&work.path().join("v-opt"), &registry, &pkg_json);
    fs::write(v_proj.join("package-lock.json"), &lock_raw).unwrap();
    let h_proj = make_project(&work.path().join("h-opt"), &registry, &pkg_json);
    fs::write(h_proj.join("package-lock.json"), &lock_raw).unwrap();

    // On npm 12+, bundled scripts are skipped unless `--dangerously-allow-all-scripts` is passed.
    let mut extra_args: Vec<&str> = Vec::new();
    if npm_major >= 12 {
        extra_args.push("--dangerously-allow-all-scripts");
    }

    let v_out = isolated_npm_cmd(&v_proj, &scratch, &vanilla_cache)
        .arg("ci")
        .args(&extra_args)
        .output()
        .unwrap();
    assert_success("vanilla ci with failing optional bundled script", &v_out);

    let h_out = hooked_npm_cmd(&h_proj, &scratch, &hooked_cache, &store, &hook, true)
        .arg("ci")
        .args(&extra_args)
        .output()
        .unwrap();
    assert_success("hooked ci with failing optional bundled script", &h_out);
    let h_err = stderr(&h_out);
    assert!(
        h_err.contains("fast-path status=done"),
        "expected Fast-Path done on optional bundled script failure:\n{h_err}"
    );

    assert_project_matches(&v_proj, &h_proj);
    assert!(
        !h_proj.join("node_modules/opt-bundler").exists(),
        "failed optional bundler must be pruned"
    );
    assert!(
        !h_proj.join("node_modules/.bin/good-child-bin").exists(),
        "sibling bundled bin inside pruned optional bundler must be removed"
    );

    let added_prefix = |out: &std::process::Output| -> String {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("added "))
            .unwrap_or_default()
            .split(" in ")
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(
        added_prefix(&h_out),
        added_prefix(&v_out),
        "optional bundled script failure must not undercount `added N packages`"
    );
    assert_eq!(added_prefix(&h_out), "added 3 packages");
}
