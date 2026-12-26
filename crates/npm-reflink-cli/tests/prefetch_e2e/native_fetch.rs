use super::*;

#[test]
fn plain_npm_installs_offline_from_a_cache_the_native_fetch_filled() {
    if !assert_npm_available() {
        return;
    }
    let mut packages = basic_packages();
    let mut noise = vec![0u8; 3 << 20];
    let mut state = 0x9e37_79b9_u32;
    for byte in &mut noise {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state.to_le_bytes()[0];
    }
    packages.push(Pkg::new(
        "large-pkg",
        &[
            (
                "package.json",
                br#"{"name":"large-pkg","version":"1.0.0","license":"MIT"}"#,
                0o644,
            ),
            ("data.bin", &noise, 0o644),
        ],
    ));
    packages.push(Pkg::plain("moved-pkg"));
    packages.push(Pkg::plain("private-pkg"));
    let f = Fixture::new(
        packages,
        &[("moved-pkg", Serve::Moved), ("private-pkg", Serve::Private)],
    );
    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, NATIVE)
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    let fetched = format!("native fetch: {} packages in ", f.packages.len());
    assert!(log.contains(&fetched), "{log}");
    assert!(!log.contains("hook prefetch: "), "{log}");
    assert_eq!(
        tarball_requests(&f.take_requests()).len(),
        f.packages.len() + 1,
        "one request for each package and one for the redirect"
    );

    let offline = f.project("offline");
    let mut args = CI.to_vec();
    args.push("--offline");
    assert_ok(
        &f.npm(&offline, &cache, &args).output().unwrap(),
        "plain npm ci --offline",
    );
    assert_eq!(f.take_requests(), Vec::<String>::new());
    assert_trees_match_npm(
        &snapshot_tree(&offline.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(offline.join("package-lock.json")).unwrap()
    );

    let verify = f
        .npm(&offline, &cache, &["cache", "verify"])
        .output()
        .unwrap();
    assert_ok(&verify, "npm cache verify");
    let report = String::from_utf8_lossy(&verify.stdout).into_owned();
    let verified = format!("Content verified: {} ", f.packages.len());
    assert!(report.contains(&verified), "{report}");
    assert!(!report.contains("Corrupted"), "{report}");
    assert!(!report.contains("garbage-collected"), "{report}");
}

fn cached_answers(cache: &Path) -> Vec<serde_json::Value> {
    let mut folders = vec![cache.join("_cacache/index-v5")];
    let mut answers = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            for line in fs::read_to_string(path).unwrap().lines() {
                let Some((_, json)) = line.split_once('\t') else {
                    continue;
                };
                let mut answer: serde_json::Value = serde_json::from_str(json).unwrap();
                answer.as_object_mut().unwrap().remove("time");
                answer["metadata"].as_object_mut().unwrap().remove("time");
                answers.push(answer);
            }
        }
    }
    answers.sort_by_key(|answer| answer["key"].to_string());
    answers
}

#[test]
fn npms_cache_holds_what_npm_would_keep_of_each_answer() {
    if !assert_npm_available() {
        return;
    }
    let served: [(&str, Serve); 6] = [
        ("never-kept", Serve::With(&[("Cache-Control", "no-store")])),
        (
            "never-kept-private",
            Serve::With(&[("Cache-Control", "private, no-store"), ("ETag", "\"e\"")]),
        ),
        ("kept-private", Serve::With(&[("Cache-Control", "private")])),
        (
            "varies-by-login",
            Serve::With(&[("Vary", "Authorization, npm-command")]),
        ),
        (
            "varies-by-client",
            Serve::With(&[("Vary", "User-Agent, Connection, Accept, Accept-Encoding")]),
        ),
        ("varies-by-all", Serve::With(&[("Vary", "*")])),
    ];
    let packages = served.iter().map(|(name, _)| Pkg::plain(name)).collect();
    let f = Fixture::new(packages, &served);
    let vanilla_cache = f.dir("vanilla-cache");
    let runner = [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.com"),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
    ];
    assert_ok(
        &f.npm(&f.project("vanilla"), &vanilla_cache, CI)
            .envs(runner)
            .output()
            .unwrap(),
        "vanilla npm ci",
    );
    let cache = f.dir("cache");
    let out = f
        .hooked(&f.project("hooked"), &cache, &f.dir("store"), CI, NATIVE)
        .envs(runner)
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("native fetch: 6 packages in "), "{log}");
    let kept = cached_answers(&vanilla_cache);
    assert_eq!(kept.len(), 4);
    assert_eq!(cached_answers(&cache), kept);
}

#[test]
fn an_offline_install_asks_the_registry_for_nothing() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let mut args = CI.to_vec();
    args.push("--offline");
    let vanilla = f.project("vanilla");
    let v = f
        .npm(&vanilla, &f.dir("vanilla-cache"), &args)
        .output()
        .unwrap();
    assert!(stderr_str(&v).contains("ENOTCACHED"), "{}", stderr_str(&v));

    let project = f.project("hooked");
    let h = f
        .hooked(&project, &f.dir("cache"), &f.dir("store"), &args, NATIVE)
        .output()
        .unwrap();
    let log = stderr_str(&h);
    assert_eq!(h.status.code(), v.status.code(), "{log}");
    assert!(
        log.contains("npm downloads 3 packages (`offline` is set)"),
        "{log}"
    );
    assert!(log.contains("ENOTCACHED"), "{log}");
    assert_eq!(f.take_requests(), Vec::<String>::new());
    assert_eq!(
        project.join("node_modules").exists(),
        vanilla.join("node_modules").exists()
    );
}

const OPTION_CASES: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  nodeOptionWords,
  changesFetches,
  loadsOnly,
  readsOpensslCertificates,
} = require(process.argv[1]);
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'native-fetch-opt-'));
try {
  const realDir = path.join(tmp, 'real');
  const linkDir = path.join(tmp, 'link');
  fs.mkdirSync(realDir);
  const realHook = path.join(realDir, 'hook.cjs');
  fs.writeFileSync(realHook, '');
  fs.symlinkSync(realDir, linkDir);
  const linkHook = path.join(linkDir, 'hook.cjs');
  const own = ['/home/u/.npm-reflink/hook.cjs', '/a "b"/hook.cjs', fs.realpathSync(realHook), undefined];
  for (const [options, changes] of [
    ['', false],
    ['--require /home/u/.npm-reflink/hook.cjs', false],
    [`--require ${linkHook}`, false],
    [`--require=${linkHook}`, false],
    ['--require=/home/u/.npm-reflink/hook.cjs -r /home/u/.npm-reflink/hook.cjs', false],
    [String.raw`--require "/a \"b\"/hook.cjs"`, false],
    ['--max-old-space-size=4096 --no-warnings', false],
    ['--max_old_space_size=4096', false],
    ['--require /home/u/proxy.cjs', true],
    ['--require', true],
    ['--import ./proxy.mjs', true],
    ['--use-system-ca', true],
    ['--dns-result-order=ipv4first', true],
    ['--no-warnings --use-openssl-ca', true],
  ]) {
    assert.equal(changesFetches(nodeOptionWords(options), own), changes, options);
  }
} finally {
  fs.rmSync(tmp, { recursive: true, force: true });
}
for (const [options, only] of [
  ['--require /h/hook.cjs', true],
  ['--require=/h/hook.cjs', true],
  ['--require "/h/hook.cjs"', true],
  ['--require="/h/hook.cjs"', true],
  ['--require /h/hook.cjs --use-system-ca', false],
  ['--require /h/hook.cjsx', false],
  ['--require /h/other.cjs', false],
  [undefined, false],
]) {
  assert.equal(loadsOnly('/h/hook.cjs', options), only, options);
}
const shared = { node_shared_openssl: true };
const dir = { SSL_CERT_DIR: '/etc/ssl/certs' };
for (const [env, build, reads] of [
  [dir, shared, true],
  [{ SSL_CERT_FILE: '/ca.pem' }, shared, true],
  [{}, shared, false],
  [dir, { node_shared_openssl: false }, false],
  [dir, undefined, false],
]) {
  assert.equal(readsOpensslCertificates(env, build), reads, JSON.stringify([env, build]));
}
"#;

#[test]
fn node_options_that_can_change_a_download_leave_it_to_npm() {
    let scratch = TempDir::new().unwrap();
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .env("TMPDIR", scratch.path())
        .args(["-e", OPTION_CASES, hook_bundle_path()])
        .output()
        .unwrap();
    assert_ok(&out, "Node options");
}
