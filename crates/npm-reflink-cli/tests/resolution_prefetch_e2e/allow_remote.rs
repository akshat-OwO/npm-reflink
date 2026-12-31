use super::*;

#[test]
fn allow_remote_none_prefetches_only_what_npm_may_fetch() {
    if !assert_npm_available() || npm_major_version().is_some_and(|major| major <= 10) {
        return;
    }
    let fx = Fixture::new();
    let remote = format!("{}{}", fx.registry.url(""), tarball_path("extra", "1.0.0"));
    let remote_deps = json!({ "remote-dep": remote });
    let ci = |project: &Path, label: &str| {
        fx.hooked_cmd(
            project,
            &fx.cache(label),
            &["ci", "--allow-remote=none", "--no-audit", "--no-fund"],
        )
        .env("NPM_REFLINK_FAST_PATH", "0")
        .output()
        .unwrap()
    };

    let locked = fx.project("locked");
    fx.vanilla(
        &locked,
        &["install", "--allow-remote=all", "--no-audit", "--no-fund"],
    );
    fx.take_requests();
    let out = ci(&locked, "registry-only");
    assert_ok(&out, "hooked npm ci --allow-remote=none");
    let err = stderr_str(&out);
    let requests = fx.take_requests();
    assert_plat_helper(&locked, &requests, &err);
    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!(misses, 0, "{err}");
    assert!(hits > 0 && prefetched == hits, "{err}");

    if !active_npm_defines_allow_remote() {
        return;
    }
    let with_remote = fx.project_with("with-remote", "dependencies", &remote_deps);
    fx.vanilla(
        &with_remote,
        &["install", "--allow-remote=all", "--no-audit", "--no-fund"],
    );
    fx.take_requests();
    let vanilla_ci = isolated_npm_cmd(&with_remote, fx.scratch.path(), &fx.cache("vanilla-ci"))
        .args(["ci", "--allow-remote=none", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        !vanilla_ci.status.success(),
        "vanilla npm ci should refuse the URL dependency"
    );
    assert!(
        stderr_str(&vanilla_ci).contains("EALLOWREMOTE"),
        "{}",
        stderr_str(&vanilla_ci)
    );
    assert!(!fx.take_requests().contains(&tarball_path("extra", "1.0.0")));

    let hooked = fx.project_with("hooked-remote", "dependencies", &remote_deps);
    fs::copy(
        with_remote.join("package-lock.json"),
        hooked.join("package-lock.json"),
    )
    .unwrap();
    let out = ci(&hooked, "with-remote");
    let err = stderr_str(&out);
    assert_eq!(out.status.code(), vanilla_ci.status.code(), "{err}");
    assert!(err.contains("EALLOWREMOTE"), "{err}");
    let requests = fx.take_requests();
    assert!(
        !requests.contains(&tarball_path("extra", "1.0.0")),
        "{requests:?}\n{err}"
    );
}

#[test]
fn allow_remote_exemption_matches_arborist_after_registry_rewrites() {
    if !assert_npm_available() {
        return;
    }
    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    const SCRIPT: &str = r#"
const { registryExemption } = require(process.argv[1]);
const { pickRegistry } = require(require.resolve('npm-registry-fetch', { paths: [process.argv[2]] }));
const r1 = 'https://r1.example/';
const r2 = 'https://r2.example/scoped/';
const scoped = 'https://r2.example/scoped/@s/x/-/x-1.0.0.tgz';
const cases = {
  defaultRegistry: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  nonRegistryEdge: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', false, { registry: r1 }],
  scopedRegistry: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2 }],
  scopedRewrittenAlways: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'always' }],
  scopedRewrittenByUrl: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'https://r2.example/scoped' }],
  scopedNever: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'never' }],
  npmjsPinBehindMirror: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  npmjsPinNever: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'never' }],
  npmjsDefault: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: 'https://registry.npmjs.org/' }],
  outsideRegistryPath: ['foo', 'https://r1.example/other/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  insideRegistryPath: ['foo', 'https://r1.example/npm/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'never' }],
};
const out = {};
for (const [label, [name, resolved, edges, opts]] of Object.entries(cases)) {
  out[label] = registryExemption(name, resolved, edges, opts, pickRegistry);
}
process.stdout.write(JSON.stringify(out));
"#;
    let hook = hook_bundle_path();
    let out = Command::new(node)
        .args(["-e", SCRIPT, hook])
        .arg(&npm_dir)
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report,
        json!({
            "defaultRegistry": true,
            "nonRegistryEdge": false,
            "scopedRegistry": true,
            "scopedRewrittenAlways": false,
            "scopedRewrittenByUrl": false,
            "scopedNever": true,
            "npmjsPinBehindMirror": false,
            "npmjsPinNever": false,
            "npmjsDefault": true,
            "outsideRegistryPath": false,
            "insideRegistryPath": true,
        })
    );
}
