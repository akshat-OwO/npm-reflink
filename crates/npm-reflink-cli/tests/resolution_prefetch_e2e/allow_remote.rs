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

fn active_npm_rewrites_for_allow_remote() -> bool {
    active_npm_reify_js_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .is_some_and(|source| {
            source.contains("new URL(this.#registryResolved(node.resolved))")
                && source.contains("new URL(this.options.replaceRegistryHost)")
        })
}

#[test]
fn allow_remote_exemption_matches_arborist_after_registry_rewrites() {
    if !assert_npm_available() {
        return;
    }
    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let compare_arborist = active_npm_rewrites_for_allow_remote();
    const SCRIPT: &str = r#"
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { registryExemption, rewriteRegistryResolved } = require(process.argv[1]);
const npmDir = process.argv[2];
const compareArborist = process.argv[3] === '1';
const { pickRegistry } = require(require.resolve('npm-registry-fetch', { paths: [npmDir] }));
const r1 = 'https://r1.example/';
const r2 = 'https://r2.example/scoped/';
const scoped = 'https://r2.example/scoped/@s/x/-/x-1.0.0.tgz';
const cases = {
  defaultRegistry: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  nonRegistryEdge: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', false, { registry: r1 }],
  nonRegistryEdgeRewritten: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', false, { registry: r1 }],
  scopedRegistry: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2 }],
  scopedNoTrailingSlash: ['@s/x', scoped, true, { registry: r1, '@s:registry': 'https://r2.example/scoped' }],
  scopedPathPrefixBoundary: ['@s/x', 'https://r2.example/scoped-other/@s/x/-/x-1.0.0.tgz', true, { registry: r1, '@s:registry': 'https://r2.example/scoped' }],
  scopedRewrittenAlways: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'always' }],
  scopedRewrittenByUrl: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'https://r2.example/scoped' }],
  scopedSameOriginRootAlways: ['@s/x', 'https://r1.example/scoped/@s/x/-/x-1.0.0.tgz', true, { registry: r1, '@s:registry': 'https://r1.example/scoped/', replaceRegistryHost: 'always' }],
  scopedSameOriginSubpathAlways: ['@s/x', 'https://r1.example/scoped/@s/x/-/x-1.0.0.tgz', true, { registry: 'https://r1.example/main/', '@s:registry': 'https://r1.example/scoped/', replaceRegistryHost: 'always' }],
  scopedFromNpmjsOtherMirror: ['@s/x', 'https://registry.npmjs.org/@s/x/-/x-1.0.0.tgz', true, { registry: r1, '@s:registry': r2 }],
  scopedFromNpmjsSameRegistry: ['@s/x', 'https://registry.npmjs.org/@s/x/-/x-1.0.0.tgz', true, { registry: r1, '@s:registry': r1 }],
  scopedNever: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'never' }],
  npmjsPinBehindMirror: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  npmjsPinBehindMirrorExplicit: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'npmjs' }],
  npmjsPinBehindSubpathMirror: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  npmjsPinBehindSubpathNoSlash: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm' }],
  npmjsPinAlreadyHasRegPath: ['foo', 'https://registry.npmjs.org/npm/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  npmjsPinPortAndProtocolRewritten: ['foo', 'http://registry.npmjs.org:8443/foo/-/foo-1.0.0.tgz', true, { registry: 'http://127.0.0.1:48922/' }],
  npmjsPinNever: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'never' }],
  npmjsDefault: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: 'https://registry.npmjs.org/' }],
  customHostMatch: ['foo', 'https://old.example/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'old.example' }],
  customHostNonMatch: ['foo', 'https://other.example/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'old.example' }],
  uppercaseRrhHost: ['foo', 'https://old.example/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'OLD.EXAMPLE' }],
  hostWithPortInRrh: ['foo', 'https://old.example:8080/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'old.example:8080' }],
  customUrlPrefixMatch: ['foo', 'https://old.example/old/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://old.example/old/' }],
  customUrlPrefixBoundary: ['foo', 'https://old.example/old-other/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://old.example/old/' }],
  fullUrlRootMatch: ['foo', 'https://old.example/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://old.example/' }],
  fullUrlExactMatchPath: ['foo', 'https://old.example/old', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://old.example/old' }],
  sameHostSwapPath: ['foo', 'https://r1.example/other/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://r1.example/other' }],
  alwaysDifferentHost: ['foo', 'https://other.example/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'always' }],
  portMismatchUnrewritten: ['foo', 'https://r1.example:8443/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  protocolMismatchUnrewritten: ['foo', 'http://r1.example/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  outsideRegistryPath: ['foo', 'https://r1.example/other/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  registryPathPrefixBoundary: ['foo', 'https://r1.example/npm-other/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  dotSegmentEscape: ['foo', 'https://r1.example/npm/../other/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  encodedDotSegmentEscape: ['foo', 'https://old.example/old/%2e%2e/escape/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'https://old.example/old/' }],
  insideRegistryPath: ['foo', 'https://r1.example/npm/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'never' }],
};
const stricterCases = {
  neverWithNeverHost: ['foo', 'https://never/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'never' }],
  nonHttpProtocol: ['foo', 'ftp://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
};
(async () => {
  const out = {};
  const arborist = {};
  const specs = {};
  const arboristSpecs = {};
  let probe = null;
  if (compareArborist) {
    const pacote = require(require.resolve('pacote', { paths: [npmDir] }));
    const Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
    let seen = null;
    pacote.extract = async (spec, dest, opts) => {
      seen = { exempt: opts.allowRemote === 'all', spec };
      const err = new Error('stop');
      err.code = 'ESTOPPROBE';
      throw err;
    };
    probe = async (name, resolved, edges, opts) => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'arb-'));
      try {
        const depSpec = edges ? '1.0.0' : resolved;
        fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify({
          name: 'probe', version: '1.0.0', dependencies: { [name]: depSpec },
        }));
        fs.writeFileSync(path.join(dir, 'package-lock.json'), JSON.stringify({
          name: 'probe', version: '1.0.0', lockfileVersion: 3, requires: true,
          packages: {
            '': { name: 'probe', version: '1.0.0', dependencies: { [name]: depSpec } },
            [`node_modules/${name}`]: { version: '1.0.0', resolved },
          },
        }));
        seen = null;
        const arb = new Arborist({ path: dir, allowRemote: 'none', audit: false, fund: false, ...opts });
        await arb.loadVirtual();
        arb.idealTree = arb.virtualTree;
        try {
          await arb.reify();
        } catch (err) {
          if (err.code !== 'ESTOPPROBE') throw err;
        }
        return seen;
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    };
  }
  for (const [label, [name, resolved, edges, opts]] of Object.entries(cases)) {
    out[label] = registryExemption(name, resolved, edges, opts, pickRegistry);
    specs[label] = `${name}@${rewriteRegistryResolved(resolved, opts)}`;
    if (probe) {
      const res = await probe(name, resolved, edges, opts);
      arborist[label] = res.exempt;
      arboristSpecs[label] = res.spec;
    }
  }
  const stricter = {};
  for (const [label, [name, resolved, edges, opts]] of Object.entries(stricterCases)) {
    stricter[label] = registryExemption(name, resolved, edges, opts, pickRegistry);
  }
  const noRewrite = {
    npmjsPinBehindMirror: registryExemption(
      'foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1 }, pickRegistry, false,
    ),
    defaultRegistry: registryExemption(
      'foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', true, { registry: r1 }, pickRegistry, false,
    ),
  };
  process.stdout.write(JSON.stringify({ out, arborist, specs, arboristSpecs, stricter, noRewrite }));
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;
    let hook = hook_bundle_path();
    let scratch = TempDir::new().unwrap();
    let out = Command::new(node)
        .args(["-e", SCRIPT, hook])
        .arg(&npm_dir)
        .arg(if compare_arborist { "1" } else { "0" })
        .env("TMPDIR", scratch.path())
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected = json!({
        "defaultRegistry": true,
        "nonRegistryEdge": false,
        "nonRegistryEdgeRewritten": false,
        "scopedRegistry": true,
        "scopedNoTrailingSlash": true,
        "scopedPathPrefixBoundary": false,
        "scopedRewrittenAlways": false,
        "scopedRewrittenByUrl": false,
        "scopedSameOriginRootAlways": true,
        "scopedSameOriginSubpathAlways": false,
        "scopedFromNpmjsOtherMirror": false,
        "scopedFromNpmjsSameRegistry": true,
        "scopedNever": true,
        "npmjsPinBehindMirror": true,
        "npmjsPinBehindMirrorExplicit": true,
        "npmjsPinBehindSubpathMirror": true,
        "npmjsPinBehindSubpathNoSlash": true,
        "npmjsPinAlreadyHasRegPath": true,
        "npmjsPinPortAndProtocolRewritten": true,
        "npmjsPinNever": false,
        "npmjsDefault": true,
        "customHostMatch": true,
        "customHostNonMatch": false,
        "uppercaseRrhHost": false,
        "hostWithPortInRrh": false,
        "customUrlPrefixMatch": true,
        "customUrlPrefixBoundary": false,
        "fullUrlRootMatch": true,
        "fullUrlExactMatchPath": false,
        "sameHostSwapPath": true,
        "alwaysDifferentHost": true,
        "portMismatchUnrewritten": false,
        "protocolMismatchUnrewritten": false,
        "outsideRegistryPath": false,
        "registryPathPrefixBoundary": false,
        "dotSegmentEscape": false,
        "encodedDotSegmentEscape": false,
        "insideRegistryPath": true,
    });
    assert_eq!(report["out"], expected);
    if compare_arborist {
        assert_eq!(report["arborist"], expected);
        assert_eq!(report["specs"], report["arboristSpecs"]);
    }
    assert_eq!(
        report["stricter"],
        json!({
            "neverWithNeverHost": false,
            "nonHttpProtocol": false,
        })
    );
    assert_eq!(
        report["noRewrite"],
        json!({
            "npmjsPinBehindMirror": false,
            "defaultRegistry": true,
        })
    );
}

fn appears_in_time(file: &Path) -> bool {
    for _ in 0..200 {
        if file.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn mirror_cold_install_prefetches_registry_npmjs_lockfile_tarballs() {
    if !assert_npm_available()
        || !active_npm_defines_allow_remote()
        || !active_npm_rewrites_for_allow_remote()
    {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(&scratch.path().join("home"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let (pkg_a_tgz, pkg_a_sri) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"pkg-a","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'pkg-a@1.0.0';\n", 0o644),
    ]);
    let (pkg_b_tgz, pkg_b_sri) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"pkg-b","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'pkg-b@1.0.0';\n", 0o644),
    ]);
    let a_sri = pkg_a_sri.to_sri();
    let b_sri = pkg_b_sri.to_sri();
    let release = scratch.path().join("release-pkg-a");
    let held_until = release.clone();
    let releases = Arc::new(Mutex::new(Vec::new()));
    let recorded_releases = Arc::clone(&releases);
    let registry = LocalTarballRegistry::serve(move |base| {
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for prefix in ["", "/npm"] {
            for (name, tgz, sri) in [("pkg-a", &pkg_a_tgz, &a_sri), ("pkg-b", &pkg_b_tgz, &b_sri)] {
                let tgz_path = format!("{prefix}/{name}/-/{name}-1.0.0.tgz");
                let packument = json!({
                    "name": name,
                    "dist-tags": { "latest": "1.0.0" },
                    "versions": {
                        "1.0.0": {
                            "name": name,
                            "version": "1.0.0",
                            "license": "MIT",
                            "dist": {
                                "tarball": format!("{base}{tgz_path}"),
                                "integrity": sri,
                            },
                        },
                    },
                });
                routes.insert(
                    format!("{prefix}/{name}"),
                    serde_json::to_vec(&packument).unwrap(),
                );
                routes.insert(tgz_path, tgz.clone());
            }
        }
        move |path: &str, _head: &str| {
            seen.lock().unwrap().push(path.to_owned());
            if path.ends_with("/pkg-a-1.0.0.tgz") {
                let was_released = appears_in_time(&held_until);
                recorded_releases.lock().unwrap().push(was_released);
            }
            routes.get(path).map(|body| RegistryReply {
                headers: Vec::new(),
                body: body.clone(),
            })
        }
    });

    let (extra_npmrc, planned_without_pkg_a) =
        if npm_major_version().is_some_and(|major| major >= 12) {
            ("", STAGING_WHILE_DOWNLOADING)
        } else {
            (
                "allow-remote=none\n",
                "post-resolve fast-path: planning again after",
            )
        };
    let npm_args = ["install", "--ignore-scripts", "--no-audit", "--no-fund"];

    for (label, prefix) in [("root-mirror", ""), ("subpath-mirror", "/npm")] {
        let setup = |dir: &Path| {
            fs::create_dir_all(dir).unwrap();
            fs::write(
                dir.join(".npmrc"),
                format!("registry={}{prefix}/\n{extra_npmrc}", registry.url("")),
            )
            .unwrap();
            fs::write(
                dir.join("package.json"),
                serde_json::to_string_pretty(&json!({
                    "name": "mirror-repro",
                    "version": "1.0.0",
                    "dependencies": { "pkg-a": "1.0.0", "pkg-b": "1.0.0" },
                }))
                .unwrap(),
            )
            .unwrap();
            fs::write(
                dir.join("package-lock.json"),
                serde_json::to_string_pretty(&json!({
                    "name": "mirror-repro",
                    "version": "1.0.0",
                    "lockfileVersion": 3,
                    "requires": true,
                    "packages": {
                        "": {
                            "name": "mirror-repro",
                            "version": "1.0.0",
                            "dependencies": { "pkg-a": "1.0.0", "pkg-b": "1.0.0" },
                        },
                        "node_modules/pkg-a": {
                            "version": "1.0.0",
                            "resolved": "https://registry.npmjs.org/pkg-a/-/pkg-a-1.0.0.tgz",
                            "integrity": pkg_a_sri.to_sri(),
                        },
                    },
                }))
                .unwrap(),
            )
            .unwrap();
        };

        let vanilla = scratch.path().join(format!("{label}-vanilla"));
        setup(&vanilla);
        fs::write(&release, b"").unwrap();
        let vanilla_out = output_within(
            isolated_npm_cmd(
                &vanilla,
                scratch.path(),
                &scratch.path().join(format!("{label}-vcache")),
            )
            .args(npm_args),
            60,
        );
        assert_ok(&vanilla_out, &format!("vanilla {label}"));
        requests.lock().unwrap().clear();
        releases.lock().unwrap().clear();
        fs::remove_file(&release).unwrap();

        let hooked = scratch.path().join(format!("{label}-hooked"));
        setup(&hooked);
        let mut cmd = hooked_npm_cmd(
            &hooked,
            scratch.path(),
            &scratch.path().join(format!("{label}-hcache")),
            &scratch.path().join(format!("{label}-store")),
            &hook,
            true,
        );
        cmd.env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_NATIVE_FETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH_DRAIN")
            .args(npm_args);
        let out = output_releasing(&mut cmd, 60, Some((planned_without_pkg_a, &release)));
        assert_ok(&out, &format!("hooked {label}"));
        let err = stderr_str(&out);
        let seen_reqs = std::mem::take(&mut *requests.lock().unwrap());
        assert_eq!(
            *releases.lock().unwrap(),
            [true],
            "{label}: pkg-a was sent before the plan without it:\n{err}"
        );
        assert!(!err.contains("EALLOWREMOTE"), "{label}:\n{err}");
        assert!(
            err.contains("post-resolve fast-path: status=done"),
            "{label}:\n{err}"
        );
        let expected_a = format!("{prefix}/pkg-a/-/pkg-a-1.0.0.tgz");
        let expected_b = format!("{prefix}/pkg-b/-/pkg-b-1.0.0.tgz");
        assert!(
            seen_reqs.contains(&expected_a) && seen_reqs.contains(&expected_b),
            "{label}: {seen_reqs:?}\n{err}"
        );
        assert_project_parity(&vanilla, &hooked, &[], label);
    }
}

#[test]
fn a_url_override_is_refused_before_any_request_as_with_npm() {
    if !assert_npm_available()
        || !active_npm_defines_allow_remote()
        || !active_npm_rewrites_for_allow_remote()
    {
        return;
    }
    let fx = Fixture::new();
    let shared = tarball_path("shared", "1.1.0");
    let behind_mirror = format!("https://registry.npmjs.org{shared}");
    let on_registry = format!("{}{shared}", fx.registry.url(""));
    let allow =
        |command: &'static str, remote: &'static str| [command, remote, "--no-audit", "--no-fund"];
    for (label, overrides, refused) in [
        ("flat", json!({ "shared@1": behind_mirror }), true),
        ("direct-url", json!({ "shared@1": on_registry }), true),
        (
            "nested",
            json!({ "app-a": { "shared": behind_mirror } }),
            true,
        ),
        (
            "with-rules",
            json!({ "app-a": { "shared": { ".": behind_mirror } } }),
            true,
        ),
        (
            "unused",
            json!({ "absent": { "shared": behind_mirror } }),
            false,
        ),
    ] {
        let locked = fx.project_with(&format!("{label}-locked"), "overrides", &overrides);
        fx.vanilla(&locked, &allow("install", "--allow-remote=all"));
        let hooked = fx.project_with(&format!("{label}-hooked"), "overrides", &overrides);
        fs::copy(
            locked.join("package-lock.json"),
            hooked.join("package-lock.json"),
        )
        .unwrap();
        for command in ["ci", "install"] {
            let args = allow(command, "--allow-remote=none");
            if command == "install" {
                for project in [&locked, &hooked] {
                    fs::remove_file(project.join("package-lock.json")).unwrap();
                }
            }
            let _ = fs::remove_dir_all(locked.join("node_modules"));
            let _ = fs::remove_dir_all(hooked.join("node_modules"));
            fx.take_requests();
            let cache = fx.cache(&format!("{label}-{command}-vanilla"));
            let vanilla = isolated_npm_cmd(&locked, fx.scratch.path(), &cache)
                .args(args)
                .output()
                .unwrap();
            let vanilla_asked = fx.take_requests().contains(&shared);
            assert_eq!(!vanilla.status.success(), refused, "{label} {command}");
            assert_eq!(!vanilla_asked, refused, "{label} {command}");

            let out = fx
                .hooked_cmd(
                    &hooked,
                    &fx.cache(&format!("{label}-{command}-hooked")),
                    &args,
                )
                .env(
                    "NPM_REFLINK_DIR",
                    fx.scratch.path().join(format!("{label}-{command}-store")),
                )
                .env("NPM_REFLINK_FAST_PATH", "0")
                .env("NPM_REFLINK_RESOLVE_PREFETCH_DRAIN", "1")
                .output()
                .unwrap();
            let err = stderr_str(&out);
            let asked = fx.take_requests().contains(&shared);
            assert_eq!(
                out.status.code(),
                vanilla.status.code(),
                "{label} {command}: {err}"
            );
            assert_eq!(asked, vanilla_asked, "{label} {command}: {err}");
            assert_eq!(
                err.contains("EALLOWREMOTE"),
                refused,
                "{label} {command}: {err}"
            );
        }
    }
}
