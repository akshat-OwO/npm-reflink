use super::{saved_git_url::url_npm_saves, *};

#[test]
fn git_edges_match_the_repository_as_npm_does() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/git-edges.json"
    )))
    .unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 30);
    for case in cases {
        let spec = case["spec"].as_str().unwrap();
        let resolved = case["resolved"].as_str().unwrap();
        let npm = case["npm"].as_bool().unwrap();
        let fast_path = case["fastPath"].as_bool().unwrap();
        assert!(!fast_path || npm, "fixture: {case}");
        assert_eq!(
            check_git_edge(spec, resolved, Some("1.0.0")).is_ok(),
            fast_path,
            "{spec} -> {resolved}: {:?} vs {:?}",
            git_repository(spec),
            git_repository(resolved)
        );
    }
}

#[test]
fn locked_git_urls_are_saved_as_npm_writes_them() {
    const SSH: &str = "git+ssh://git@github.com/o/r.git";
    const HTTPS: &str = "git+https://github.com/o/r.git";
    for (locked, before_npm_12, npm_12) in [
        (SSH, SSH, SSH),
        (HTTPS, SSH, HTTPS),
        ("git+https://github.com/o/r", SSH, HTTPS),
        ("git+https://github.com/o/r/", SSH, HTTPS),
        ("git+https://www.github.com/o/r.git", SSH, HTTPS),
        ("git://github.com/o/r.git", SSH, SSH),
        ("git+ssh://github.com/o/r.git", SSH, SSH),
        ("git+ssh://git@github.com:o/r.git", SSH, SSH),
        ("git+ssh://tok@github.com/o/r.git", SSH, SSH),
        (
            "git+https://u:p@github.com/o/r",
            "git+https://u:p@github.com/o/r.git",
            "git+https://u:p@github.com/o/r.git",
        ),
        (
            "git+https://u:@github.com/o/r.git",
            "git+https://u@github.com/o/r.git",
            "git+https://u@github.com/o/r.git",
        ),
        (
            "git://tok@github.com/o/r.git",
            "git+https://tok@github.com/o/r.git",
            "git+https://tok@github.com/o/r.git",
        ),
        (
            "git+https://gitlab.com/g/s/r",
            "git+ssh://git@gitlab.com/g/s/r.git",
            "git+https://gitlab.com/g/s/r.git",
        ),
        (
            "git+https://bitbucket.org/o/r.git",
            "git+ssh://git@bitbucket.org/o/r.git",
            "git+https://bitbucket.org/o/r.git",
        ),
        (
            "git+https://gist.github.com/o/abc",
            "git+ssh://git@gist.github.com/abc.git",
            "git+https://gist.github.com/abc.git",
        ),
        (
            "git+https://tok@gist.github.com/abc.git",
            "git+https://gist.github.com/abc.git",
            "git+https://gist.github.com/abc.git",
        ),
    ] {
        for committish in [
            "0123456789abcdef0123456789abcdef01234567",
            "path:x/y::0123456789abcdef0123456789abcdef01234567",
        ] {
            let locked = format!("{locked}#{committish}");
            for (major, saved) in [(10, before_npm_12), (11, before_npm_12), (12, npm_12)] {
                assert_eq!(
                    url_npm_saves(&locked, Some(major)),
                    Some(format!("{saved}#{committish}")),
                    "npm {major}: {locked}"
                );
            }
            assert_eq!(url_npm_saves(&locked, None), None);
        }
    }
    for kept in [
        "git+ssh://git@example.com/o/r.git#main",
        "git+https://example.com/o/r#main",
        "git+file:///tmp/r#main",
        "git+https://git.sr.ht/~o/r#main",
        "git+https://u%40x@github.com/o/r.git#main",
        "git+https://github.com/o/r.git#a%20b",
    ] {
        assert_eq!(url_npm_saves(kept, Some(11)), None, "{kept}");
    }
}
