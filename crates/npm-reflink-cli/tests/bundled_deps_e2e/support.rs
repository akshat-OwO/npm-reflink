use super::*;

pub(super) fn npm_warnings(out: &Output) -> Vec<String> {
    stderr_str(out)
        .lines()
        .filter(|line| line.starts_with("npm warn"))
        .map(str::to_owned)
        .collect()
}

pub(super) fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&actual.join("node_modules")),
    );
    let hidden =
        |project: &Path| fs::read(project.join("node_modules/.package-lock.json")).unwrap();
    assert_hidden_lockfiles_match_npm(
        &hidden(vanilla),
        &hidden(actual),
        &actual.display().to_string(),
    );
    for file in ["package.json", "package-lock.json"] {
        assert_eq!(
            fs::read_to_string(actual.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file} differs from vanilla npm in `{}`",
            actual.display()
        );
    }
}

pub(super) fn read_sorted_log(path: &Path) -> Vec<String> {
    let mut lines: Vec<String> = fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

pub(super) fn script_append_line(marker: &str) -> String {
    format!("node -e \"require('node:fs').appendFileSync(process.env.BUNDLE_LOG, '{marker}\\n')\"")
}

pub(super) fn start_bundled_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        routes.insert(
            "/-/npm/v1/security/advisories/bulk".to_owned(),
            b"{}".to_vec(),
        );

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

        let mut versions: BTreeMap<&str, serde_json::Map<String, Value>> = BTreeMap::new();
        for (spec, fields, copy) in [
            ("inner-a@1.0.0", json!({}), None),
            ("lone@1.0.0", json!({}), None),
            (
                "hollow-pkg@1.0.0",
                json!({
                    "dependencies": { "lone": "1.0.0" },
                    "optionalDependencies": { "plat-leaf": "1.0.0" },
                    "bundleDependencies": ["lone", "plat-leaf"],
                }),
                None,
            ),
            (
                "plat-leaf@1.0.0",
                json!({ "os": ["npm-reflink-nowhere"] }),
                None,
            ),
            (
                "plat-app@1.0.0",
                json!({
                    "os": ["npm-reflink-nowhere"],
                    "dependencies": { "inner-a": "1.0.0", "lone": "1.0.0" },
                }),
                None,
            ),
            (
                "nested-app@1.0.0",
                json!({
                    "dependencies": { "nested-inner": "1.0.0", "nested-leaf": "2.0.0" },
                    "optionalDependencies": { "nested-plat": "1.0.0" },
                    "bundleDependencies": ["nested-inner"],
                }),
                Some((
                    "nested-inner",
                    json!({ "optionalDependencies": { "nested-plat": "1.0.0" } }),
                )),
            ),
            (
                "nested-plat@1.0.0",
                json!({
                    "os": ["npm-reflink-nowhere"],
                    "dependencies": { "nested-leaf": "1.0.0" },
                }),
                None,
            ),
            ("nested-plat@2.0.0", json!({}), None),
            (
                "nested-leaf@1.0.0",
                json!({
                    "dependencies": { "nested-bud": "1.0.0" },
                    "bundleDependencies": ["nested-bud"],
                }),
                Some(("nested-bud", json!({}))),
            ),
            ("nested-leaf@2.0.0", json!({}), None),
            (
                "nested-inner@1.0.0",
                json!({ "optionalDependencies": { "nested-plat": "1.0.0" } }),
                None,
            ),
            ("nested-bud@1.0.0", json!({}), None),
        ] {
            let manifest = |spec: &str, fields: &Value| {
                let (name, version) = spec.split_once('@').unwrap();
                let mut manifest = json!({ "name": name, "version": version, "license": "MIT" });
                for (key, value) in fields.as_object().unwrap() {
                    manifest[key] = value.clone();
                }
                manifest
            };
            let (name, version) = spec.split_once('@').unwrap();
            let mut published = manifest(spec, &fields);
            let own = serde_json::to_vec_pretty(&published).unwrap();
            let copy = copy.map(|(name, fields)| {
                let copied = manifest(&format!("{name}@1.0.0"), &fields);
                (
                    format!("node_modules/{name}/package.json"),
                    serde_json::to_vec_pretty(&copied).unwrap(),
                )
            });
            let mut files = vec![("package.json", own.as_slice(), 0o644)];
            files.extend(
                copy.iter()
                    .map(|(path, bytes)| (path.as_str(), bytes.as_slice(), 0o644)),
            );
            let (tgz, integrity) = build_tgz(&files);
            let tarball = format!("/{name}/-/{name}-{version}.tgz");
            published["dist"] = json!({
                "tarball": format!("{base}{tarball}"),
                "integrity": integrity.to_sri(),
            });
            routes.insert(tarball, tgz);
            versions
                .entry(name)
                .or_default()
                .insert(version.to_owned(), published);
        }
        for (name, versions) in versions {
            let latest = versions.keys().next_back().unwrap().clone();
            routes.insert(
                format!("/{name}"),
                serde_json::to_vec(&json!({
                    "name": name,
                    "dist-tags": { "latest": latest },
                    "versions": versions,
                }))
                .unwrap(),
            );
        }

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

pub(super) fn make_project(
    root: &Path,
    registry: &LocalTarballRegistry,
    pkg_json: &Value,
) -> PathBuf {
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
