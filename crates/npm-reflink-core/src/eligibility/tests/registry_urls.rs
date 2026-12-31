use super::*;

#[test]
fn normalize_url_path_matches_the_segment_walk() {
    fn walk(raw: &str) -> String {
        let trimmed = raw.strip_prefix(['/', '\\']).unwrap_or(raw);
        let mut segments: Vec<&str> = Vec::new();
        let mut iter = trimmed.split(['/', '\\']).peekable();
        while let Some(seg) = iter.next() {
            let is_last = iter.peek().is_none();
            if is_double_dot_segment(seg) {
                segments.pop();
                if is_last {
                    segments.push("");
                }
            } else if is_single_dot_segment(seg) {
                if is_last {
                    segments.push("");
                }
            } else {
                segments.push(seg);
            }
        }
        if segments.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", segments.join("/"))
        }
    }
    let alphabet = ['/', '\\', '.', 'a', '%', '2', 'e'];
    let mut paths = vec![String::new()];
    let mut frontier = vec![String::new()];
    for _ in 0..5 {
        frontier = frontier
            .iter()
            .flat_map(|p| alphabet.iter().map(move |c| format!("{p}{c}")))
            .collect();
        paths.extend(frontier.iter().cloned());
    }
    paths.push("/lodash/-/lodash-4.17.21.tgz".to_owned());
    paths.push("/@scope%2fpkg/-/pkg-1.0.0.tgz".to_owned());
    paths.push("/npm/.bin/../semver/-/semver-7.6.3.tgz".to_owned());
    for path in &paths {
        assert_eq!(normalize_url_path(path), walk(path), "{path:?}");
    }
}

#[test]
fn tarball_fetch_urls_follow_replace_registry_host_like_npm() {
    const NPMJS: &str = "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz";
    const OTHER: &str = "http://old.example.com:8080/pkg/-/pkg-1.0.0.tgz";
    const MIRROR: &str = "https://mirror.example.com/";
    const MIRROR_PKG: &str = "https://mirror.example.com/pkg/-/pkg-1.0.0.tgz";
    let fetch = |resolved: &str, registry: &str, rrh: &str, major: u32| {
        npm_tarball_fetch_url(resolved, registry, rrh, Some(major))
    };
    const SIGNED: &str = "http://old.example.com:8080/pkg/download/pkg-1.0.0.tgz?cache=0&sync=1";
    let all_majors: [(&str, &str, &str, Option<&str>); 19] = [
        (NPMJS, "https://registry.npmjs.org/", "npmjs", Some(NPMJS)),
        (NPMJS, MIRROR, "npmjs", Some(MIRROR_PKG)),
        (NPMJS, MIRROR, "never", Some(NPMJS)),
        (OTHER, MIRROR, "npmjs", Some(OTHER)),
        (OTHER, MIRROR, "always", Some(MIRROR_PKG)),
        (OTHER, MIRROR, "old.example.com", Some(MIRROR_PKG)),
        (
            "https://user:pw@registry.npmjs.org/pkg/-/pkg-1.0.0.tgz",
            "https://mirror.example.com/npm/",
            "npmjs",
            Some("https://mirror.example.com/npm/pkg/-/pkg-1.0.0.tgz"),
        ),
        (
            "http://127.0.0.1:5000/swap-pkg/-/swap-pkg-1.0.0.tgz",
            "http://127.0.0.1:6000/",
            "127.0.0.1",
            Some("http://127.0.0.1:6000/swap-pkg/-/swap-pkg-1.0.0.tgz"),
        ),
        (
            NPMJS,
            "https://mirror.example.com:8443/npm",
            "always",
            Some("https://mirror.example.com:8443/npm/pkg/-/pkg-1.0.0.tgz"),
        ),
        (
            "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz?x=1",
            "https://registry.npmjs.org/",
            "npmjs",
            None,
        ),
        (SIGNED, MIRROR, "npmjs", Some(SIGNED)),
        (SIGNED, MIRROR, "never", Some(SIGNED)),
        (SIGNED, MIRROR, "always", None),
        (SIGNED, MIRROR, "old.example.com", None),
        (SIGNED, MIRROR, "old.example.com:8080", None),
        (
            "http://old.example.com/pkg-1.0.0.tgz?name='pkg'",
            MIRROR,
            "npmjs",
            None,
        ),
        (
            "https://127.1/pkg/-/pkg-1.0.0.tgz",
            "https://127.1/",
            "never",
            None,
        ),
        (
            "https://old.example.com/a/../..//evil.example:8443/pkg/-/pkg-1.0.0.tgz",
            MIRROR,
            "always",
            None,
        ),
        (
            "https://registry.npmjs.org//evil.example/pkg/-/pkg-1.0.0.tgz",
            MIRROR,
            "npmjs",
            Some("https://mirror.example.com//evil.example/pkg/-/pkg-1.0.0.tgz"),
        ),
    ];
    for major in [10, 11, 12] {
        for (resolved, registry, rrh, want) in all_majors {
            assert_eq!(
                fetch(resolved, registry, rrh, major).as_deref(),
                want,
                "npm {major} {resolved} ({rrh})"
            );
        }
    }
    let prefixed = "https://registry.npmjs.org/npm/-/npm-1.0.0.tgz";
    assert_eq!(
        fetch(prefixed, "https://mirror.example.com/npm/", "npmjs", 10).as_deref(),
        Some("https://mirror.example.com/npm/npm/-/npm-1.0.0.tgz")
    );
    assert_eq!(
        fetch(prefixed, "https://mirror.example.com/npm/", "npmjs", 11).as_deref(),
        Some("https://mirror.example.com/npm/-/npm-1.0.0.tgz")
    );
    let selector = "https://registry.npmjs.org/";
    assert_eq!(fetch(NPMJS, MIRROR, selector, 10).as_deref(), Some(NPMJS));
    assert_eq!(
        fetch(NPMJS, MIRROR, selector, 12).as_deref(),
        Some(MIRROR_PKG)
    );
}

#[test]
fn parsed_http_url_normalizes_paths_and_requires_slash_terminated_registry_prefix() {
    let reg_sub = ParsedHttpUrl::parse("https://registry.npmjs.org/npm/").unwrap();
    let escaped =
        ParsedHttpUrl::parse("https://registry.npmjs.org/npm/../semver/-/semver-7.6.3.tgz")
            .unwrap();
    assert_eq!(escaped.path, "/semver/-/semver-7.6.3.tgz");
    assert!(!escaped.matches_registry(&reg_sub));

    let pct_escaped =
        ParsedHttpUrl::parse("https://registry.npmjs.org/npm/%2e%2e/semver/-/semver-7.6.3.tgz")
            .unwrap();
    assert_eq!(pct_escaped.path, "/semver/-/semver-7.6.3.tgz");
    assert!(!pct_escaped.matches_registry(&reg_sub));

    let backslash_escaped =
        ParsedHttpUrl::parse(r"https://registry.npmjs.org/npm\..\semver/-/semver-7.6.3.tgz")
            .unwrap();
    assert_eq!(backslash_escaped.path, "/semver/-/semver-7.6.3.tgz");
    assert!(!backslash_escaped.matches_registry(&reg_sub));

    let reg_exact =
        ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz/").unwrap();
    let pin = ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz").unwrap();
    assert!(!pin.matches_registry(&reg_exact));

    let reg_no_slash =
        ParsedHttpUrl::parse("https://registry.npmjs.org/semver/-/semver-7.6.3.tgz").unwrap();
    assert!(!pin.matches_registry(&reg_no_slash));

    let valid_sub =
        ParsedHttpUrl::parse("https://registry.npmjs.org/npm/semver/-/semver-7.6.3.tgz").unwrap();
    assert!(valid_sub.matches_registry(&reg_sub));
}
