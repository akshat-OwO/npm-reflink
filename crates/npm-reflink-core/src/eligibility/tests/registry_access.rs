use super::*;

const REACT: &str = "https://registry.npmjs.org/react/-/react-19.0.0.tgz";

fn access(npmrc: &str, env: &[(&str, &str)], argv: &[&str]) -> Result<RegistryAccess, String> {
    access_of_npm("11.6.0", npmrc, env, argv)
}

fn access_of_npm(
    npm: &str,
    npmrc: &str,
    env: &[(&str, &str)],
    argv: &[&str],
) -> Result<RegistryAccess, String> {
    let env: BTreeMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let config = NpmConfig::from_sources(None, None, Some(npmrc), &env, test_platform())
        .with_npm_version(npm)
        .with_node_version("24.1.0");
    let cli = parse_cli_flags(argv).unwrap();
    let effective = flatten_config(&config, &cli, InstallCommand::Ci).unwrap();
    RegistryAccess::new("ci", &config, &cli, effective, &env)
}

fn header(access: &RegistryAccess, name: &str, url: &str, header: &str) -> Option<String> {
    access
        .tarball_request(name, url, "sha512-x")
        .unwrap()
        .headers
        .into_iter()
        .find(|(sent, _)| *sent == header)
        .map(|(_, value)| value)
}

#[test]
fn sends_the_credentials_npm_would() {
    let scoped = "https://npm.corp.test:8443/repo/@corp/ui/-/ui-1.0.0.tgz";
    for (case, npmrc, name, url, expected) in [
        ("no credentials", "", "react", REACT, None),
        (
            "token for the host",
            "//registry.npmjs.org/:_authToken=tok",
            "react",
            REACT,
            Some("Bearer tok"),
        ),
        (
            "token without the trailing slash",
            "//registry.npmjs.org:_authToken=tok",
            "react",
            REACT,
            Some("Bearer tok"),
        ),
        (
            "token from the environment",
            "//registry.npmjs.org/:_authToken=${TOKEN}",
            "react",
            REACT,
            Some("Bearer from-env"),
        ),
        (
            "longest path first",
            "@corp:registry=https://npm.corp.test:8443/repo/\n\
             //npm.corp.test:8443/:_authToken=host\n\
             //npm.corp.test:8443/repo/:_auth=cGF0aA==",
            "@corp/ui",
            scoped,
            Some("Basic cGF0aA=="),
        ),
        (
            "token kept from other ports",
            "@corp:registry=https://npm.corp.test:8443/repo/\n//npm.corp.test/:_authToken=other",
            "@corp/ui",
            scoped,
            None,
        ),
        (
            "user name and password",
            "//registry.npmjs.org/:username=me\n//registry.npmjs.org/:_password=c2VjcmV0",
            "react",
            REACT,
            Some("Basic bWU6c2VjcmV0"),
        ),
        (
            "credentials below the registry's path on the same host",
            "@corp:registry=https://npm.corp.test/npm/private/\n\
             //npm.corp.test/npm/private/:_authToken=deep\nreplace-registry-host=never",
            "@corp/ui",
            "https://npm.corp.test/npm/private/@corp/ui/-/ui-1.0.0.tgz",
            Some("Bearer deep"),
        ),
        (
            "a null token",
            "//registry.npmjs.org/:_authToken=null",
            "react",
            REACT,
            None,
        ),
    ] {
        let access = access(npmrc, &[("TOKEN", "from-env")], &[])
            .unwrap_or_else(|why| panic!("{case}: {why}"));
        assert_eq!(
            header(&access, name, url, "authorization").as_deref(),
            expected,
            "{case}"
        );
    }
}

#[test]
fn keeps_credentials_on_the_host_they_are_for() {
    let mirror = "https://mirror.test/react/download/react-19.0.0.tgz";
    let both = "//registry.npmjs.org/:_authToken=npmjs\n//mirror.test/:_authToken=mirror";
    for (case, npmrc, url, expected) in [
        (
            "the registry's token",
            "//registry.npmjs.org/:_authToken=npmjs",
            mirror,
            None,
        ),
        (
            "the token of a registry at a path",
            "registry=https://npm.corp.test/repo/\n//npm.corp.test/repo/:_authToken=corp",
            mirror,
            None,
        ),
        (
            "the token of a registry at another path of the same host",
            "registry=https://mirror.test/repo-a/\n//mirror.test/repo-a/:_authToken=repo-a",
            "https://mirror.test/repo-b/react/-/react-19.0.0.tgz",
            Some("Bearer repo-a"),
        ),
        (
            "the token of a registry over https, at its port over http",
            "registry=https://mirror.test/repo-a/\n//mirror.test/repo-a/:_authToken=repo-a",
            "http://mirror.test:443/repo-b/react/-/react-19.0.0.tgz",
            None,
        ),
        (
            "the token of a registry over http, at its port over https",
            "registry=http://mirror.test/repo-a/\n//mirror.test/repo-a/:_authToken=repo-a",
            "https://mirror.test:80/repo-b/react/-/react-19.0.0.tgz",
            None,
        ),
        (
            "the token of a registry over https, at the default port over http",
            "registry=https://mirror.test/repo-a/\n//mirror.test/repo-a/:_authToken=repo-a",
            "http://mirror.test/repo-b/react/-/react-19.0.0.tgz",
            Some("Bearer repo-a"),
        ),
        (
            "the token of the same host at another port",
            "registry=https://mirror.test:8443/\n//mirror.test:8443/:_authToken=port",
            mirror,
            None,
        ),
        (
            "the token of a host it is a suffix of",
            "//my.mirror.test/:_authToken=sub\n//mirror.test.evil/:_authToken=evil",
            mirror,
            None,
        ),
        ("one token each", both, mirror, Some("Bearer mirror")),
        ("one token each", both, REACT, Some("Bearer npmjs")),
        (
            "the mirror's token after npm moves the URL",
            "registry=https://npm.corp.test/\nreplace-registry-host=always\n\
             //mirror.test/:_authToken=mirror",
            mirror,
            None,
        ),
        (
            "the registry's token after npm moves the URL",
            "registry=https://npm.corp.test/\nreplace-registry-host=always\n\
             //npm.corp.test/:_authToken=corp\n//mirror.test/:_authToken=mirror",
            mirror,
            Some("Bearer corp"),
        ),
    ] {
        let access = access(npmrc, &[], &[]).unwrap_or_else(|why| panic!("{case}: {why}"));
        assert_eq!(
            header(&access, "react", url, "authorization").as_deref(),
            expected,
            "{case}: {url}"
        );
    }
}

#[test]
fn leaves_settings_it_cannot_follow_to_npm() {
    let proxy = ("HTTPS_PROXY", "http://proxy.test:3128");
    let long = "\n//registry.npmjs.org/:";
    for (case, npmrc, env, argv, expected) in [
        ("defaults", "", vec![], vec![], true),
        ("--offline", "", vec![], vec!["--offline"], false),
        ("offline", "offline=true", vec![], vec![], false),
        (
            "--no-offline",
            "offline=true",
            vec![],
            vec!["--no-offline"],
            true,
        ),
        (
            "--prefer-offline",
            "",
            vec![],
            vec!["--prefer-offline"],
            true,
        ),
        (
            "strict-ssl=false",
            "strict-ssl=false",
            vec![],
            vec![],
            false,
        ),
        ("strict-ssl=true", "strict-ssl=true", vec![], vec![], true),
        ("ca", "ca=PEM", vec![], vec![], false),
        ("cafile", "cafile=/ca.pem", vec![], vec![], false),
        ("ca=null", "ca=null", vec![], vec![], true),
        (
            "env ca=null is a string in npm",
            "",
            vec![("npm_config_ca", "null")],
            vec![],
            false,
        ),
        (
            "env cafile=null is a path in npm",
            "",
            vec![("npm_config_cafile", "null")],
            vec![],
            false,
        ),
        (
            "env noproxy=false overrides NO_PROXY",
            "",
            vec![
                proxy,
                ("NO_PROXY", "registry.npmjs.org"),
                ("npm_config_noproxy", "false"),
            ],
            vec![],
            false,
        ),
        ("-authtoken", "-authtoken=secret", vec![], vec![], false),
        (
            "registry URL with credentials",
            "registry=https://me:pw@registry.npmjs.org/",
            vec![],
            vec![],
            false,
        ),
        (
            "client certificate",
            &format!("cert=PEM{long}certfile=/c.pem"),
            vec![],
            vec![],
            false,
        ),
        (
            "client certificate of a registry",
            &format!("{long}certfile=/c.pem"),
            vec![],
            vec![],
            false,
        ),
        ("otp", "otp=123456", vec![], vec![], false),
        ("legacy _auth", "_auth=abc", vec![], vec![], false),
        ("proxy", "proxy=http://proxy.test/", vec![], vec![], false),
        (
            "extra CA",
            "",
            vec![("NODE_EXTRA_CA_CERTS", "/ca.pem")],
            vec![],
            false,
        ),
        (
            "OpenSSL variables Node ignores",
            "",
            vec![("SSL_CERT_DIR", "/etc/ssl/certs")],
            vec![],
            true,
        ),
        ("maxsockets=0", "maxsockets=0", vec![], vec![], false),
        ("maxsockets=64", "maxsockets=64", vec![], vec![], true),
        ("maxsockets=65", "maxsockets=65", vec![], vec![], false),
        ("maxsockets=100", "maxsockets=100", vec![], vec![], false),
        ("proxy variable", "", vec![proxy], vec![], false),
        (
            "proxy bypassed",
            "",
            vec![proxy, ("NO_PROXY", "a.test, npmjs.org")],
            vec![],
            true,
        ),
        (
            "proxy bypassed elsewhere",
            "",
            vec![proxy, ("NO_PROXY", "js.org")],
            vec![],
            false,
        ),
        (
            "proxy bypassed by npm",
            "noproxy=registry.npmjs.org",
            vec![proxy],
            vec![],
            true,
        ),
    ] {
        let allowed = access(npmrc, &env, &argv)
            .and_then(|access| {
                access
                    .tarball_request("react", REACT, "sha512-x")
                    .map_err(str::to_owned)
            })
            .is_ok();
        assert_eq!(allowed, expected, "{case}");
    }
}

#[test]
fn asks_as_the_running_npm() {
    let npmrc = "maxsockets=4\nfetch-timeout=1500\nscope=corp";
    let env = [("GITHUB_ACTIONS", "true")];
    let reg = access(npmrc, &env, &[]).unwrap();
    assert_eq!(reg.settings().max_sockets, 4);
    assert_eq!(reg.settings().timeout.as_millis(), 1500);
    for (name, expected) in [
        (
            "user-agent",
            "npm/11.6.0 node/v24.1.0 darwin arm64 workspaces/false ci/github-actions",
        ),
        ("npm-scope", "@corp"),
        ("npm-command", "ci"),
        ("npm-auth-type", "web"),
        ("pacote-pkg-id", &format!("remote:react@{REACT}")),
    ] {
        assert_eq!(
            header(&reg, "react", REACT, name).as_deref(),
            Some(expected),
            "{name}"
        );
    }
    let custom = access(
        "user-agent=custom/{NPM-VERSION}/{Node-Version}\n\
         registry=https://mirror.test/\n\
         replace-registry-host=always\n\
         //mirror.test/:_authToken=top-secret-token",
        &[],
        &[],
    )
    .unwrap();
    let req = custom.tarball_request("react", REACT, "sha512-x").unwrap();
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| *k == "user-agent" && v == "custom/11.6.0/v24.1.0")
    );
    assert!(req.headers.iter().any(|(k, v)| *k == "pacote-pkg-id"
        && v == "remote:react@https://mirror.test/react/-/react-19.0.0.tgz"));
    let debug = format!("{req:?}");
    assert!(!debug.contains("top-secret-token"), "{debug}");
    assert!(debug.contains("[REDACTED]"), "{debug}");
    assert!(
        custom
            .tarball_request(
                "react",
                "https://me:pw@mirror.test/react/-/react-19.0.0.tgz",
                "sha512-x",
            )
            .is_err()
    );
}

#[test]
fn names_the_ci_service_as_the_running_npm() {
    let github = ("GITHUB_ACTIONS", "true");
    let server = |url| ("GITHUB_SERVER_URL", url);
    let runner = |kind| ("RUNNER_ENVIRONMENT", kind);
    let hosted = [
        github,
        server("https://github.com"),
        runner("github-hosted"),
    ];
    for (npm, env, expected) in [
        ("11.17.0", vec![], Some("")),
        ("11.17.0", vec![("CI", "true")], Some("")),
        ("10.9.11", hosted.to_vec(), Some("ci/github-actions")),
        ("11.16.0", hosted.to_vec(), Some("ci/github-actions")),
        (
            "11.17.0",
            hosted.to_vec(),
            Some("ci/github-actions/dotcom-hosted"),
        ),
        (
            "12.2.3",
            hosted.to_vec(),
            Some("ci/github-actions/dotcom-hosted"),
        ),
        (
            "12.2.3",
            vec![
                github,
                server(" https://GitHub.com/ "),
                runner("self-hosted"),
            ],
            Some("ci/github-actions/dotcom-selfhosted"),
        ),
        (
            "12.2.3",
            vec![github, server("https://github.com")],
            Some("ci/github-actions/dotcom"),
        ),
        (
            "12.2.3",
            vec![
                github,
                server("https://corp.ghe.com"),
                runner("github-hosted"),
            ],
            Some("ci/github-actions/ghecom"),
        ),
        (
            "12.2.3",
            vec![github, server("https://git.corp.test:8443")],
            Some("ci/github-actions/ghes"),
        ),
        (
            "12.2.3",
            vec![github, server("github.com")],
            Some("ci/github-actions"),
        ),
        ("12.2.3", vec![github, server("ssh://github.com")], None),
        (
            "12.2.3",
            [&hosted[..], &[("CI", "false")]].concat(),
            Some(""),
        ),
        ("12.2.3", vec![("JENKINS_URL", "x")], Some("")),
        (
            "12.2.3",
            vec![("JENKINS_URL", "x"), ("BUILD_ID", "1")],
            Some("ci/jenkins"),
        ),
        (
            "12.2.3",
            vec![("BUILDKITE", "true"), ("VERCEL", "1")],
            Some("ci/vercel"),
        ),
        ("12.2.3", vec![("CI_NAME", "codeship")], Some("ci/codeship")),
        (
            "12.2.3",
            vec![("NODE", "/app/.heroku/node/bin/node")],
            Some("ci/heroku"),
        ),
        ("10.9.2", vec![("CF_PAGES", "1")], Some("")),
        (
            "10.9.3",
            vec![("CF_PAGES", "1")],
            Some("ci/cloudflare-pages"),
        ),
        ("11.2.0", vec![("CF_PAGES", "1")], Some("")),
        (
            "11.3.0",
            vec![("CF_PAGES", "1")],
            Some("ci/cloudflare-pages"),
        ),
        ("10.9.4", vec![("WORKERS_CI", "1")], Some("")),
        (
            "10.9.5",
            vec![("WORKERS_CI", "1")],
            Some("ci/cloudflare-workers"),
        ),
        ("11.4.0", vec![("WORKERS_CI", "1")], Some("")),
        (
            "11.5.0",
            vec![("WORKERS_CI", "1")],
            Some("ci/cloudflare-workers"),
        ),
        ("10.9.5", vec![("ALPIC_HOST", "x")], Some("ci/alpic")),
        ("11.8.0", vec![("ALPIC_HOST", "x")], Some("")),
        ("11.9.0", vec![("ALPIC_HOST", "x")], Some("ci/alpic")),
    ] {
        let sent = access_of_npm(npm, "user-agent=x {ci}", &env, &[])
            .ok()
            .and_then(|reg| header(&reg, "react", REACT, "user-agent"));
        let wanted = expected.map(|ci| format!("x {ci}").trim().to_owned());
        assert_eq!(sent, wanted, "npm {npm}, {env:?}");
    }
}
