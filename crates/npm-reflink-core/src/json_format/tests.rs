use std::cmp::Ordering;

use super::*;
use crate::hidden_lockfile::{SW_KEY_ORDER, en_locale_cmp, stringify_nice};

fn matches(format: &JsonFormat, text: &str) -> bool {
    format.matches_text(text)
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

#[test]
fn non_ascii_keys_sort_by_en_collation_regardless_of_source_order() {
    let write = |value: serde_json::Value| {
        stringify_nice(&value, SW_KEY_ORDER, &JsonFormat::default()).unwrap()
    };
    let names = |text: &str| -> Vec<String> {
        text.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    };
    let value = || serde_json::json!({ "a": 1, "c": 1, "z": 1, "\u{e9}": 1, "0": 1 });
    assert_eq!(names(&write(value())), ["0", "a", "c", "\u{e9}", "z"]);
    assert_eq!(
        en_locale_cmp("packages/\u{e9}", "packages/z"),
        Ordering::Less
    );
    assert_eq!(
        en_locale_cmp("packages/z", "packages/\u{e9}"),
        Ordering::Greater
    );
    assert_eq!(en_locale_cmp("e\u{0301}", "z"), Ordering::Less);
    assert_eq!(en_locale_cmp("e\u{0301}", "\u{e9}"), Ordering::Equal);
    assert_eq!(en_locale_cmp("a\u{0301}", "A"), Ordering::Greater);
    assert_eq!(en_locale_cmp("ab", "a\u{0301}a"), Ordering::Greater);
    assert_eq!(en_locale_cmp("a\0c", "ab"), Ordering::Greater);
    assert_eq!(en_locale_cmp("\u{1f600}", "a"), Ordering::Less);
    assert_eq!(en_locale_cmp("\u{00df}", "st"), Ordering::Less);
    assert_eq!(en_locale_cmp("\u{00df}", "ss"), Ordering::Greater);
}

#[test]
fn en_locale_cmp_matches_icu_collator_on_mixed_ascii_and_unicode() {
    let collator = icu_collator::Collator::try_new(
        icu_collator::CollatorPreferences::default(),
        icu_collator::options::CollatorOptions::default(),
    )
    .unwrap();
    let mut samples: Vec<String> = (0x20u8..=0x7eu8)
        .map(|byte| (byte as char).to_string())
        .collect();
    samples.extend(
        [
            "",
            "\0",
            "\t",
            "\n",
            "\x1f",
            "\x7f",
            "a",
            "A",
            "aA",
            "Aa",
            "ab",
            "aB",
            "Ab",
            "AB",
            "a\0b",
            "a\x7fb",
            "a\u{00ad}b",
            "a\u{0301}",
            "A\u{0301}",
            "a\u{0300}",
            "a\u{0301}a",
            "a\u{0301}A",
            "a\u{0301}b",
            "A\u{0301}b",
            "ab\u{0301}",
            "aB\u{0301}",
            "Ab\u{0301}",
            "aB\u{0300}",
            "e",
            "E",
            "\u{e9}",
            "\u{c9}",
            "e\u{0301}",
            "E\u{0301}",
            "\u{e9}a",
            "\u{e9}A",
            "packages/\u{e9}",
            "packages/e",
            "packages/e\u{0301}",
            "packages/\u{c9}",
            "packages/z",
            "packages/\u{e9}/node_modules/host/node_modules/inner",
            "ss",
            "\u{00df}",
            "st",
            "ae",
            "\u{00e6}",
            "\u{03b1}",
            "\u{044f}",
            "\u{3042}",
            "\u{6f22}",
            "\u{1f600}",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    for a in &samples {
        for b in &samples {
            assert_eq!(
                en_locale_cmp(a, b),
                collator.compare(a, b),
                "mismatch for ({a:?}, {b:?})"
            );
        }
    }
}

#[test]
fn an_escaped_lockfile_is_judged_and_saved_like_its_unescaped_twin() {
    let write = |source: &str| {
        let value = serde_json::from_str(source).unwrap();
        stringify_nice(&value, SW_KEY_ORDER, &JsonFormat::default()).unwrap()
    };
    let document = |names: &[&str]| {
        let member = |name: &&str| format!("    {}: \"v/v\"", serde_json::to_string(name).unwrap());
        let members: Vec<_> = names.iter().map(member).collect();
        format!(
            "{{\n  \"name\": \"app\",\n  \"packages\": {{\n{}\n  }}\n}}\n",
            members.join(",\n")
        )
    };
    for (in_npm_order, from, to) in [
        (["a", "node_modules/x", "z"], "s/x", r"s\/x"),
        (["a", "b", "c"], "\"a\"", r#""\u0061""#),
        (["a", "b", "c"], "v/v", r"v\/v"),
        (["b-b", "b\"b", "b/b"], r#"b\"b"#, r"b\u0022b"),
        (["b/b", "b\\b", "b1"], r"b\\b", r"b\u005cb"),
        (["a", "x/\u{e9}", "x/z"], "x/", r"x\/"),
        (["a", "x/\u{e9}", "x/z"], "\u{e9}", r"\u00e9"),
        (["a", "x/\u{e9}", "x/z"], "v/v", r"v\/v"),
        (["\u{1f600}", "a", "z"], "\u{1f600}", r"\ud83d\ude00"),
    ] {
        let mut reversed = in_npm_order;
        reversed.reverse();
        let by_npm = document(&in_npm_order);
        for (names, is_by_npm) in [(in_npm_order, true), (reversed, false)] {
            let lines = document(&names);
            let one_line = lines.replace('\n', "");
            for (twin, is_rewritten) in [(lines, !is_by_npm), (one_line, true)] {
                let escaped = twin.replace(from, to);
                assert_ne!(escaped, twin, "{from}");
                let format = JsonFormat::default();
                assert_eq!(format.matches_text(&twin), !is_rewritten, "{twin}");
                assert!(!format.matches_text(&escaped), "{escaped}");
                assert_eq!(write(&escaped), by_npm, "{escaped}");
            }
        }
    }
}

#[test]
fn compact_format_matches_and_serializes_one_line_sorted_json() {
    let compact = JsonFormat::compact();
    assert!(compact.is_compact());
    assert!(!JsonFormat::default().is_compact());

    assert!(matches(&compact, "{}"));
    assert!(matches(
        &compact,
        r#"{"name":"a","version":"1.0.0","lockfileVersion":3,"requires":true,"arr":[1,true,null,{},[]],"packages":{"":{},"node_modules/a":{"version":"1.0.0"}}}"#
    ));
    assert!(!matches(&compact, "{\n  \"name\": \"a\"\n}\n"));
    assert!(!matches(&compact, "{\"name\":\"a\"}\n"));
    assert!(!matches(&compact, "{\"name\": \"a\"}"));
    assert!(!matches(
        &compact,
        "{\"name\":\"a\", \"version\":\"1.0.0\"}"
    ));
    assert!(!matches(&compact, "\u{feff}{\"name\":\"a\"}"));
    assert!(!matches(&compact, "{\"version\":\"1.0.0\",\"name\":\"a\"}"));
    assert!(!matches(&compact, "{\"a\":{},\"b\":1}"));
    assert!(!matches(&compact, "{\"arr\":[1, 2]}"));
    assert!(!matches(&compact, "{\"a\":{ }}"));
    assert!(!matches(&compact, "{\"a\":[ ]}"));
    assert!(!matches(&compact, "{\"a\":1,}"));

    let value = serde_json::json!({
        "packages": {
            "node_modules/b": { "version": "2.0.0", "engines": { "b": "2", "a": "1" } },
            "": { "name": "app", "version": "1.0.0" }
        },
        "requires": true,
        "lockfileVersion": 3,
        "version": "1.0.0",
        "name": "app",
        "zzz": 1,
        "aaa": { "b": 1, "a": 2 }
    });
    let written = stringify_nice(&value, SW_KEY_ORDER, &compact).unwrap();
    assert!(!written.contains('\n'), "{written}");
    assert!(matches(&compact, &written), "{written}");
    assert_eq!(
        written,
        r#"{"name":"app","version":"1.0.0","lockfileVersion":3,"requires":true,"zzz":1,"packages":{"":{"name":"app","version":"1.0.0"},"node_modules/b":{"version":"2.0.0","engines":{"a":"1","b":"2"}}},"aaa":{"a":2,"b":1}}"#
    );
}
