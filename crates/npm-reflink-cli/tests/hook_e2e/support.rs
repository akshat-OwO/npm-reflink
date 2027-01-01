use super::*;

#[cfg(test)]
pub(super) fn create_warm_fixtures_shared_registry(
    projects: &[(&Path, serde_json::Value)],
    cache_dir: &Path,
) -> LocalTarballRegistry {
    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha-pkg","version":"1.0.0","license":"MIT","dependencies":{"beta-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'alpha';\n", 0o644),
    ]);
    let (beta_tgz, beta_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"beta-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'beta';\n", 0o644),
    ]);
    let (tool_tgz, tool_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"@demo/tool","version":"2.0.0","license":"MIT","bin":{"demo-tool":"bin/cli.js"}}"#,
            0o644,
        ),
        (
            "bin/cli.js",
            b"#!/usr/bin/env node\nconsole.log('demo-tool');\n",
            0o755,
        ),
    ]);

    write_cacache_blob(cache_dir, &alpha_int, &alpha_tgz);
    write_cacache_blob(cache_dir, &beta_int, &beta_tgz);
    write_cacache_blob(cache_dir, &tool_int, &tool_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/alpha-pkg/-/alpha-pkg-1.0.0.tgz".to_owned(), alpha_tgz);
    routes.insert("/beta-pkg/-/beta-pkg-1.0.0.tgz".to_owned(), beta_tgz);
    routes.insert("/@demo/tool/-/tool-2.0.0.tgz".to_owned(), tool_tgz);
    let registry = LocalTarballRegistry::start(routes);

    for (project_dir, root_scripts) in projects {
        fs::create_dir_all(project_dir).unwrap();
        fs::write(
            project_dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();

        let mut pkg = serde_json::json!({
            "name": "hook-fixture",
            "version": "1.0.0",
            "dependencies": {
                "alpha-pkg": "^1.0.0",
                "@demo/tool": "^2.0.0"
            }
        });
        if !root_scripts.is_null() {
            pkg["scripts"] = root_scripts.clone();
        }
        write_json_file(&project_dir.join("package.json"), &pkg);

        let lock = serde_json::json!({
            "name": "hook-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "hook-fixture",
                    "version": "1.0.0",
                    "dependencies": {
                        "alpha-pkg": "^1.0.0",
                        "@demo/tool": "^2.0.0"
                    }
                },
                "node_modules/@demo/tool": {
                    "version": "2.0.0",
                    "resolved": registry.url("/@demo/tool/-/tool-2.0.0.tgz"),
                    "integrity": tool_int.to_sri(),
                    "license": "MIT",
                    "funding": { "url": "https://999.999.999.999" },
                    "bin": {
                        "demo-tool": "bin/cli.js"
                    }
                },
                "node_modules/alpha-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url("/alpha-pkg/-/alpha-pkg-1.0.0.tgz"),
                    "integrity": alpha_int.to_sri(),
                    "license": "MIT",
                    "funding": { "url": "https://example.com/alpha" },
                    "dependencies": {
                        "beta-pkg": "^1.0.0"
                    }
                },
                "node_modules/beta-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url("/beta-pkg/-/beta-pkg-1.0.0.tgz"),
                    "integrity": beta_int.to_sri(),
                    "license": "MIT",
                    "funding": { "url": "https://%65xample.com/beta" }
                }
            }
        });
        fs::write(
            project_dir.join("package-lock.json"),
            format!("{}\n", serde_json::to_string_pretty(&lock).unwrap()),
        )
        .unwrap();
    }

    registry
}

#[cfg(test)]
pub(super) fn create_warm_fixture(
    project_dir: &Path,
    cache_dir: &Path,
    root_scripts: serde_json::Value,
) -> LocalTarballRegistry {
    create_warm_fixtures_shared_registry(&[(project_dir, root_scripts)], cache_dir)
}

#[cfg(test)]
#[cfg(unix)]
pub(super) fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub(super) fn skip_without_npm_lifecycle_api(test: &str) -> bool {
    if active_npm_has_lifecycle_api() {
        return false;
    }
    eprintln!("skipping {test}: active npm lacks the lifecycle API, so the hook falls back");
    true
}

pub(super) fn run_with_npm_dir(script: &str) {
    if !assert_npm_available() {
        return;
    }
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        assert!(
            !require_npm_parity(),
            "could not resolve the active npm directory"
        );
        return;
    };
    let out = Command::new("node")
        .args(["-e", script])
        .arg(hook_bundle_path())
        .arg(&npm_dir)
        .output()
        .expect("run node");
    assert!(out.status.success(), "node failed: {}", stderr_str(&out),);
}
