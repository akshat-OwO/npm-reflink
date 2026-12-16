use std::path::Path;

use super::{Divergence, Lang, first_divergence, lex, significant};

fn diverge(lang: Lang, a: &str, b: &str) -> Option<Divergence> {
    let (at, bt) = (lex(lang, a).unwrap(), lex(lang, b).unwrap());
    first_divergence(a, &at, b, &bt)
}

#[test]
fn comments_and_whitespace_do_not_count() {
    assert_eq!(diverge(Lang::Rust, "a /* x */ b // y", "a\n\n   b"), None);
    assert_eq!(diverge(Lang::Js, "f(/* x */)", "f()"), None);
}

#[test]
fn merged_or_changed_tokens_diverge() {
    let merged = diverge(Lang::Rust, "a /**/ b", "ab").unwrap();
    assert_eq!(merged.left, Some((1, "a".to_owned())));
    assert_eq!(merged.right, Some((1, "ab".to_owned())));
    let shorter = diverge(Lang::Js, "x;\ny", "x;").unwrap();
    assert_eq!(shorter.left, Some((2, "y".to_owned())));
    assert_eq!(shorter.right, None);
    assert_eq!(shorter.to_string(), "line 2 `y` vs end of file");
}

#[test]
fn literal_contents_matter() {
    assert!(diverge(Lang::Js, "'// a'", "'// b'").is_some());
    assert!(diverge(Lang::Rust, "r#\"/* a */\"#", "r#\"\"#").is_some());
}

#[test]
fn significant_counts_non_comment_tokens() {
    assert_eq!(significant(&lex(Lang::Rust, "a // b\nc").unwrap()), 2);
}

#[test]
fn languages_follow_extensions() {
    let cases = [
        ("a.rs", Some(Lang::Rust)),
        ("a.cjs", Some(Lang::Js)),
        ("a.js", Some(Lang::Js)),
        ("a.mjs", None),
        ("main.order", None),
    ];
    for (path, want) in cases {
        assert_eq!(Lang::of(Path::new(path)), want, "{path}");
    }
}
