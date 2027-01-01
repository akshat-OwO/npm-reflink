use std::cmp::Ordering;

use super::*;
use crate::hidden_lockfile::en_locale_cmp;

fn matches(format: &JsonFormat, text: &str) -> bool {
    format.mismatch(text).is_none()
}

#[test]
fn matches_text_checks_opening_indent_and_trailing_newline() {
    let sp2 = JsonFormat::default();
    let tab = JsonFormat::detect("{\n\t\"a\": 1\n}\n");
    let crlf = JsonFormat::detect("{\r\n  \"a\": 1\r\n}\r\n");
    let double_nl = JsonFormat::detect("{\n\n  \"a\": 1\n\n}\n\n");

    assert!(matches(&sp2, "{\n  \"name\": \"a\"\n}\n"));
    assert!(!matches(&sp2, "{\n    \"name\": \"a\"\n}\n"));
    assert!(!matches(&sp2, "{\n\t\"name\": \"a\"\n}\n"));
    assert!(!matches(&sp2, "{\r\n  \"name\": \"a\"\r\n}\r\n"));
    assert!(!matches(&sp2, "{\"name\":\"a\"}"));
    assert!(!matches(&sp2, "\u{feff}{\n  \"name\": \"a\"\n}\n"));
    assert!(!matches(&sp2, "{\n  \"name\": \"a\"\n}"));
    assert!(!matches(&sp2, "{\n  \"name\": \"a\"\n}\r\n"));
    assert!(!matches(&sp2, "{\n  \"name\": \"a\"\n}\n\n"));

    assert!(matches(&tab, "{\n\t\"name\": \"a\"\n}\n"));
    assert!(!matches(&tab, "{\n  \"name\": \"a\"\n}\n"));

    assert!(matches(&crlf, "{\r\n  \"name\": \"a\"\r\n}\r\n"));
    assert!(!matches(&crlf, "{\n  \"name\": \"a\"\n}\n"));

    assert!(matches(&double_nl, "{\n\n  \"name\": \"a\"\n\n}\n\n"));
    assert!(!matches(&double_nl, "{\n  \"name\": \"a\"\n}\n"));

    assert!(matches(
        &sp2,
        "{\n  \"name\": \"a\",\n  \"packages\": {\n    \"\": {}\n  }\n}\n"
    ));
    assert!(!matches(
        &sp2,
        "{\n  \"name\": \"a\",\n  \"packages\": {\n\t\"\": {}\n  }\n}\n"
    ));
    assert!(!matches(
        &sp2,
        "{\n  \"name\": \"a\",\n  \"packages\": {\n      \"\": {}\n  }\n}\n"
    ));
    assert!(!matches(
        &sp2,
        "{\n  \"name\": \"a\",\r\n  \"packages\": {\n    \"\": {}\n  }\n}\n"
    ));
    assert!(!matches(
        &crlf,
        "{\r\n  \"name\": \"a\",\n  \"packages\": {\r\n    \"\": {}\r\n  }\r\n}\r\n"
    ));
}

#[test]
fn lockfile_header_fields_follow_npm_order() {
    let format = JsonFormat::default();
    assert!(matches(
        &format,
        "{\n  \"lockfileVersion\": 3,\n  \"requires\": true\n}\n"
    ));
    assert!(!matches(
        &format,
        "{\n  \"requires\": true,\n  \"lockfileVersion\": 3\n}\n"
    ));
    assert!(!matches(
        &format,
        "{\n  \"requires\" : true,\n  \"lockfileVersion\": 3\n}\n"
    ));
    assert!(!matches(
        &format,
        "{\n  \"requires\": true,\n  \"lockfileVersion\"\t: 3\n}\n"
    ));
}

#[test]
fn en_locale_cmp_matches_intl_collator_en_for_package_names() {
    assert_eq!(en_locale_cmp("foo_bar", "foo-bar"), Ordering::Less);
    assert_eq!(en_locale_cmp("foo-bar", "foo_bar"), Ordering::Greater);
    assert_eq!(
        en_locale_cmp("node_modules/foo_bar", "node_modules/foo-bar"),
        Ordering::Less
    );

    let expected_order = [
        "_", "-", ",", ";", "!", ".", "'", "(", ")", "@", "*", "/", "&", "+", "=", "~", "$", "0",
        "9", "a", "A", "b", "B", "z", "Z",
    ];
    for pair in expected_order.windows(2) {
        assert_eq!(
            en_locale_cmp(pair[0], pair[1]),
            Ordering::Less,
            "expected {:?} < {:?} in en collation",
            pair[0],
            pair[1]
        );
    }

    assert_eq!(en_locale_cmp("aA", "Aa"), Ordering::Less);
    assert_eq!(en_locale_cmp("aB", "Ab"), Ordering::Less);
    assert_eq!(en_locale_cmp("A_b", "a-b"), Ordering::Less);
    assert_eq!(
        en_locale_cmp("node_modules/@a/foo", "node_modules/a"),
        Ordering::Less
    );
}
