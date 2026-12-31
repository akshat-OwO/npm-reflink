use std::{
    io::{BufRead as _, BufReader},
    os::unix::fs::PermissionsExt as _,
    process::{Child, Stdio},
};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DnType, IsCa, Issuer, KeyPair, date_time_ymd,
};

use super::*;

const TLS_PROXY: &str = r"
const fs = require('node:fs');
const net = require('node:net');
const [cert, key, port] = process.argv.slice(1);
const options = { cert: fs.readFileSync(cert), key: fs.readFileSync(key) };
const server = require('node:tls').createServer(options, (client) => {
  const registry = net.connect(Number(port), '127.0.0.1');
  client.pipe(registry).pipe(client);
  client.on('error', () => registry.destroy());
  registry.on('error', () => client.destroy());
});
server.on('tlsClientError', () => {});
server.listen(0, '127.0.0.1', () => console.log(server.address().port));
";

const RECORDS: &str = "v2/node-trusted";

pub(super) struct TlsProxy {
    child: Child,
    pub(super) port: u16,
}

impl Drop for TlsProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct Served {
    chain: Vec<Certificate>,
    key: KeyPair,
    root: Option<Certificate>,
}

fn leaf(host: &str) -> CertificateParams {
    CertificateParams::new(vec![host.to_owned()]).unwrap()
}

fn issued(leaf: &CertificateParams, issuer_name: &[(DnType, &str)], presents_root: bool) -> Served {
    let root_key = KeyPair::generate().unwrap();
    let mut root = CertificateParams::default();
    root.distinguished_name = rcgen::DistinguishedName::new();
    for (kind, value) in issuer_name {
        root.distinguished_name.push(kind.clone(), *value);
    }
    root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root_certificate = root.self_signed(&root_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate = leaf.signed_by(&key, &Issuer::new(root, root_key)).unwrap();
    let mut chain = vec![certificate];
    if presents_root {
        chain.push(root_certificate.clone());
    }
    Served {
        chain,
        key,
        root: Some(root_certificate),
    }
}

pub(super) fn self_signed() -> Served {
    let key = KeyPair::generate().unwrap();
    Served {
        chain: vec![leaf("127.0.0.1").self_signed(&key).unwrap()],
        key,
        root: None,
    }
}

pub(super) fn serve_tls(f: &Fixture, label: &str, served: &Served) -> TlsProxy {
    let dir = f.dir(&format!("{label}-tls"));
    let chain: String = served.chain.iter().map(Certificate::pem).collect();
    fs::write(dir.join("cert.pem"), chain).unwrap();
    fs::write(dir.join("key.pem"), served.key.serialize_pem()).unwrap();
    let url = f.registry.url("");
    let port = url.rsplit(':').next().unwrap().trim_end_matches('/');
    let mut child = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args(["-e", TLS_PROXY])
        .args([dir.join("cert.pem"), dir.join("key.pem")])
        .arg(port)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    TlsProxy {
        child,
        port: line.trim().parse().unwrap(),
    }
}

fn https_project(f: &Fixture, label: &str, proxy: &TlsProxy) -> PathBuf {
    let project = f.project(label);
    let http = f.registry.url("");
    let http = http.trim_end_matches('/');
    let https = format!("https://127.0.0.1:{}", proxy.port);
    let bare = |url: &str| url.split_once(':').unwrap().1.to_owned();
    for file in [".npmrc", "package-lock.json"] {
        let text = fs::read_to_string(project.join(file)).unwrap();
        let text = text
            .replace(http, &https)
            .replace(&bare(http), &bare(&https));
        fs::write(project.join(file), text).unwrap();
    }
    project
}

pub(super) fn npm_errors(out: &std::process::Output) -> Vec<String> {
    stderr_str(out)
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .map(str::to_owned)
        .collect()
}

fn binary_without_extra_roots(f: &Fixture) -> PathBuf {
    let script = f.dir("bin").join("npm-reflink");
    let real = env!("CARGO_BIN_EXE_npm-reflink");
    fs::write(
        &script,
        format!("#!/bin/sh\nunset NODE_EXTRA_CA_CERTS\nexec '{real}' \"$@\"\n"),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn node_was_built_with_only_its_own_roots() -> bool {
    let defines = "process.config.target_defaults.defines.join(' ')";
    let out = Command::new("node").args(["-p", defines]).output().unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    !String::from_utf8_lossy(&out.stdout).contains("NODE_OPENSSL_CERT_STORE")
}

#[test]
fn a_certificate_node_rejects_ends_as_in_npm() {
    if !assert_npm_available() {
        return;
    }
    let known_root = [
        (DnType::CountryName, "US"),
        (DnType::OrganizationName, "Internet Security Research Group"),
        (DnType::CommonName, "ISRG Root X1"),
    ];
    let own_root = [(DnType::CommonName, "Own Root")];
    let mut expired = leaf("127.0.0.1");
    expired.not_before = date_time_ymd(2020, 1, 1);
    expired.not_after = date_time_ymd(2021, 1, 1);
    let good = leaf("127.0.0.1");
    let elsewhere = leaf("elsewhere.test");
    let at_once = node_was_built_with_only_its_own_roots().then_some("untrusted certificate");
    let f = Fixture::new(vec![Pkg::plain("alpha-pkg")], &[]);
    let without_extra_roots = binary_without_extra_roots(&f);
    for (case, served, node_trusts_root, code, reason) in [
        (
            "self-signed",
            self_signed(),
            false,
            Some("DEPTH_ZERO_SELF_SIGNED_CERT"),
            at_once,
        ),
        (
            "unknown-root",
            issued(&good, &own_root, true),
            false,
            Some("SELF_SIGNED_CERT_IN_CHAIN"),
            at_once,
        ),
        (
            "missing-root",
            issued(&good, &own_root, false),
            false,
            Some("UNABLE_TO_VERIFY_LEAF_SIGNATURE"),
            at_once,
        ),
        (
            "named-like-a-known-root",
            issued(&good, &known_root, false),
            false,
            None,
            None,
        ),
        (
            "expired-under-a-known-name",
            issued(&expired, &known_root, false),
            false,
            None,
            None,
        ),
        (
            "expired",
            issued(&expired, &own_root, false),
            true,
            Some("CERT_HAS_EXPIRED"),
            None,
        ),
        (
            "wrong-host",
            issued(&elsewhere, &own_root, false),
            true,
            Some("ERR_TLS_CERT_ALTNAME_INVALID"),
            None,
        ),
    ] {
        let proxy = serve_tls(&f, case, &served);
        let extra = f.dir("roots").join(format!("{case}.pem"));
        if let Some(root) = &served.root {
            fs::write(&extra, root.pem()).unwrap();
        }
        let trust = |cmd: &mut Command| {
            cmd.env_remove("NODE_EXTRA_CA_CERTS")
                .env_remove("NODE_USE_SYSTEM_CA")
                .env("npm_config_fetch_retries", "0");
            if node_trusts_root {
                cmd.env("NODE_EXTRA_CA_CERTS", &extra);
            }
        };
        let vanilla = https_project(&f, &format!("{case}-npm"), &proxy);
        let mut cmd = f.npm(&vanilla, &f.dir(&format!("{case}-npm-cache")), CI);
        trust(&mut cmd);
        let v = cmd.output().unwrap();

        let project = https_project(&f, case, &proxy);
        let cache = f.dir(&format!("{case}-cache"));
        let store = f.dir(&format!("{case}-store"));
        let mut cmd = f.hooked(&project, &cache, &store, CI, NATIVE);
        trust(&mut cmd);
        cmd.env("NPM_REFLINK_BIN", &without_extra_roots);
        let h = cmd.output().unwrap();

        let log = stderr_str(&h);
        assert!(!v.status.success(), "{case}: {}", stderr_str(&v));
        assert_eq!(h.status.code(), v.status.code(), "{case}: {log}");
        assert_eq!(npm_errors(&h), npm_errors(&v), "{case}: {log}");
        let printed = npm_errors(&v)[0].clone();
        let shown = printed.trim_start_matches("npm error code ");
        assert_eq!(code.unwrap_or(shown), shown, "{case}");
        let reason = reason.unwrap_or(shown);
        assert!(
            log.contains(&format!("fallback: prefetch failed ({reason})")),
            "{case}: {log}"
        );
        assert!(!project.join("node_modules").exists(), "{case}");
        assert!(!store.join(RECORDS).exists(), "{case}");
        assert_eq!(f.take_requests(), Vec::<String>::new(), "{case}");
    }
}

#[test]
fn a_certificate_only_node_trusts_still_installs() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let served = issued(
        &leaf("127.0.0.1"),
        &[(DnType::CommonName, "Own Root")],
        false,
    );
    let proxy = serve_tls(&f, "trusted", &served);
    let extra = f.dir("roots").join("trusted.pem");
    fs::write(&extra, served.root.unwrap().pem()).unwrap();
    let without_extra_roots = binary_without_extra_roots(&f);
    for (case, bin, asks) in [
        (
            "rejected by our downloader",
            Some(&without_extra_roots),
            true,
        ),
        ("left to npm's downloader", None, false),
    ] {
        let project = https_project(&f, case, &proxy);
        let cache = f.dir(&format!("{case}-cache"));
        let store = f.dir(&format!("{case}-store"));
        let mut cmd = f.hooked(&project, &cache, &store, CI, NATIVE);
        cmd.env("NODE_EXTRA_CA_CERTS", &extra);
        if let Some(bin) = bin {
            cmd.env("NPM_REFLINK_BIN", bin);
        }
        let out = cmd.output().unwrap();
        assert_ok(&out, case);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{case}: {log}");
        assert!(!log.contains("hook fallback"), "{case}: {log}");
        assert_eq!(
            log.contains("invalid peer certificate"),
            asks,
            "{case}: {log}"
        );
        assert_eq!(
            tarball_requests(&f.take_requests()).len(),
            f.packages.len(),
            "{case}"
        );
    }
}

#[test]
fn only_the_first_install_from_a_server_node_trusts_tries_natively() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let served = issued(
        &leaf("127.0.0.1"),
        &[(DnType::CommonName, "Own Root")],
        false,
    );
    let proxy = serve_tls(&f, "remembered", &served);
    let extra = f.dir("roots").join("remembered.pem");
    fs::write(&extra, served.root.unwrap().pem()).unwrap();
    let bin = binary_without_extra_roots(&f);
    let install = |case: &str, record: Option<(&str, &str)>, https: bool| {
        let project = if https {
            https_project(&f, case, &proxy)
        } else {
            f.project(case)
        };
        let cache = f.dir(&format!("{case}-cache"));
        let store = f.dir(&format!("{case}-store"));
        if let Some((name, contents)) = record {
            fs::create_dir_all(store.join(RECORDS)).unwrap();
            fs::write(store.join(RECORDS).join(name), contents).unwrap();
        }
        let out = f
            .hooked(&project, &cache, &store, CI, NATIVE)
            .env("NODE_EXTRA_CA_CERTS", &extra)
            .env("NPM_REFLINK_BIN", &bin)
            .output()
            .unwrap();
        assert_ok(&out, case);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{case}: {log}");
        (store.join(RECORDS), log)
    };
    let tried = "invalid peer certificate";
    let (records, log) = install("first", None, true);
    assert!(log.contains(tried), "{log}");
    let written: Vec<_> = fs::read_dir(&records).unwrap().flatten().collect();
    let [record] = written.as_slice() else {
        panic!("{written:?}");
    };
    let name = record.file_name().into_string().unwrap();
    let fresh = fs::read_to_string(record.path()).unwrap();
    let recorded: u64 = fresh.trim_end().parse().unwrap();

    let (_, log) = install("second", Some((&name, &fresh)), true);
    assert!(!log.contains(tried), "{log}");
    assert!(log.contains("only Node trusts the certificate"), "{log}");

    let expired = (recorded - 31 * 24 * 60 * 60).to_string();
    for (case, contents) in [("expired", expired.as_str()), ("damaged", "?")] {
        let (records, log) = install(case, Some((&name, contents)), true);
        assert!(log.contains(tried), "{case}: {log}");
        let renewed = fs::read_to_string(records.join(&name)).unwrap();
        assert!(
            renewed.trim_end().parse::<u64>().unwrap() >= recorded,
            "{case}"
        );
    }

    let (_, log) = install("other-registry", Some((&name, &fresh)), false);
    let native = format!("native fetch: {} packages", f.packages.len());
    assert!(log.contains(&native), "{log}");
}

#[test]
fn a_record_that_cannot_be_written_changes_nothing() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let served = issued(
        &leaf("127.0.0.1"),
        &[(DnType::CommonName, "Own Root")],
        false,
    );
    let proxy = serve_tls(&f, "unwritable", &served);
    let extra = f.dir("roots").join("unwritable.pem");
    fs::write(&extra, served.root.unwrap().pem()).unwrap();
    let store = f.dir("unwritable-store");
    fs::create_dir_all(store.join("v2")).unwrap();
    fs::write(store.join(RECORDS), "in the way").unwrap();
    let project = https_project(&f, "unwritable", &proxy);
    let out = f
        .hooked(&project, &f.dir("unwritable-cache"), &store, CI, NATIVE)
        .env("NODE_EXTRA_CA_CERTS", &extra)
        .env("NPM_REFLINK_BIN", binary_without_extra_roots(&f))
        .env_remove("NPM_REFLINK_DEBUG")
        .output()
        .unwrap();
    assert_ok(&out, "unwritable");
    let shown = stderr_str(&out);
    assert!(!shown.contains("record"), "{shown}");
    assert!(project.join("node_modules/.package-lock.json").is_file());
}

const TRUST_CASES: &str = r"
const assert = require('node:assert/strict');
const tls = require('node:tls');
const { X509Certificate } = require('node:crypto');
const { trustsOnlyBuiltInRoots, mayHaveIssued } = require(process.argv[1]);
const config = { target_defaults: { defines: ['NODE_OPENSSL_CONF_NAME=nodejs_conf'] } };
const plain = { env: {}, execArgv: [], config };
const withEnv = (env) => ({ ...plain, env });
const system = { target_defaults: { defines: ['NODE_OPENSSL_CERT_STORE'] } };
for (const [case_, expected] of [
  [plain, true],
  [withEnv({ NODE_OPTIONS: '--max-old-space-size=4096' }), true],
  [withEnv({ NODE_EXTRA_CA_CERTS: '/ca.pem' }), false],
  [withEnv({ NODE_USE_SYSTEM_CA: '1' }), false],
  [withEnv({ SSL_CERT_FILE: '/ca.pem' }), true],
  [withEnv({ SSL_CERT_FILE: '/ca.pem', NODE_OPTIONS: '--use-openssl-ca' }), false],
  [withEnv({ SSL_CERT_DIR: '/certs', NODE_OPTIONS: '--use-system-ca' }), false],
  [withEnv({ NODE_OPTIONS: '--use_openssl_ca' }), false],
  [{ ...plain, execArgv: ['--use-openssl-ca'] }, false],
  [{ ...plain, execArgv: ['--use-system-ca'] }, false],
  [{ ...plain, config: system }, false],
  [{ ...plain, config: {} }, false],
]) {
  assert.equal(trustsOnlyBuiltInRoots(case_), expected, JSON.stringify(case_));
}
const roots = tls.rootCertificates;
const der = (pem) => new X509Certificate(pem).raw.toString('base64');
for (const pem of roots) {
  assert.equal(mayHaveIssued(roots, [der(pem)]), true, pem);
}
const [first, ...others] = roots;
const strangers = others.filter(
  (pem) => new X509Certificate(pem).subject !== new X509Certificate(first).issuer,
);
assert.equal(mayHaveIssued(strangers, [der(first)]), false);
assert.equal(mayHaveIssued(strangers, [der(first), der(strangers[0])]), true);
for (const unreadable of [[], ['AAAA'], [''], [der(first).slice(0, 200)]]) {
  assert.equal(mayHaveIssued(strangers, unreadable), true, unreadable[0]);
}
assert.equal(mayHaveIssued([], [der(first)]), true);
assert.equal(mayHaveIssued(['not a certificate'], [der(first)]), true);
";

#[test]
fn only_built_in_roots_decide_without_asking() {
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args(["-e", TRUST_CASES, hook_bundle_path()])
        .output()
        .unwrap();
    assert_ok(&out, "trust cases");
}
