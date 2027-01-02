use std::cmp::Ordering;

use super::*;
use crate::hidden_lockfile::{SW_KEY_ORDER, en_locale_cmp, stringify_nice_like};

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

#[test]
fn keys_without_a_known_order_stay_where_the_source_has_them() {
    let write = |source: &str, value: serde_json::Value| {
        stringify_nice_like(source, &value, SW_KEY_ORDER, &JsonFormat::default()).unwrap()
    };
    let names = |text: &str| -> Vec<String> {
        text.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    };
    let value = || serde_json::json!({ "a": 1, "c": 1, "z": 1, "\u{e9}": 1, "0": 1 });
    for (source, expected) in [
        ("", ["0", "a", "c", "z", "\u{e9}"]),
        (
            r#"{"0":1,"a":1,"c":1,"é":1,"z":1}"#,
            ["0", "a", "c", "\u{e9}", "z"],
        ),
        (
            r#"{"0":1,"a":1,"c":1,"\u00e9":1,"z":1}"#,
            ["0", "a", "c", "\u{e9}", "z"],
        ),
        (r#"{"é":1,"z":1}"#, ["0", "a", "c", "\u{e9}", "z"]),
        (r#"{"a":1,"é":1}"#, ["0", "a", "c", "z", "\u{e9}"]),
        (r#"{"z":1,"é":1,"a":1}"#, ["0", "a", "c", "z", "\u{e9}"]),
    ] {
        assert_eq!(names(&write(source, value())), expected, "{source}");
    }
    let nested = write(
        r#"{"x":{"é":1,"z":"it\u0027s"}}"#,
        serde_json::json!({ "x": value(), "y": value() }),
    );
    let expected = [
        "x", "0", "a", "c", "\u{e9}", "z", "y", "0", "a", "c", "z", "\u{e9}",
    ];
    assert_eq!(names(&nested), expected);
}

#[test]
fn an_escaped_lockfile_is_judged_and_saved_like_its_unescaped_twin() {
    let write = |source: &str| {
        let value = serde_json::from_str(source).unwrap();
        stringify_nice_like(source, &value, SW_KEY_ORDER, &JsonFormat::default()).unwrap()
    };
    let document = |names: &[&str]| {
        let member = |name: &&str| format!("    {}: \"v/v\"", serde_json::to_string(name).unwrap());
        let members: Vec<_> = names.iter().map(member).collect();
        format!(
            "{{\n  \"name\": \"app\",\n  \"packages\": {{\n{}\n  }}\n}}\n",
            members.join(",\n")
        )
    };
    let uncertain = Some(TextMismatch::OrderAmongUnusualKeys);
    for (in_npm_order, from, to, when_reversed) in [
        (["a", "node_modules/x", "z"], "s/x", r"s\/x", None),
        (["a", "b", "c"], "\"a\"", r#""\u0061""#, None),
        (["a", "b", "c"], "v/v", r"v\/v", None),
        (["b-b", "b\"b", "b/b"], r#"b\"b"#, r"b\u0022b", None),
        (["b/b", "b\\b", "b1"], r"b\\b", r"b\u005cb", None),
        (["a", "x/\u{e9}", "x/z"], "x/", r"x\/", uncertain),
        (["a", "x/\u{e9}", "x/z"], "\u{e9}", r"\u00e9", uncertain),
        (["a", "x/\u{e9}", "x/z"], "v/v", r"v\/v", uncertain),
        (
            ["\u{1f600}", "a", "z"],
            "\u{1f600}",
            r"\ud83d\ude00",
            uncertain,
        ),
    ] {
        let mut reversed = in_npm_order;
        reversed.reverse();
        let by_npm = document(&in_npm_order);
        for (names, expected) in [(in_npm_order, None), (reversed, when_reversed)] {
            let lines = document(&names);
            let one_line = lines.replace('\n', "");
            let is_by_npm = names == in_npm_order;
            for (twin, is_rewritten) in [(lines, !is_by_npm), (one_line, true)] {
                let escaped = twin.replace(from, to);
                assert_ne!(escaped, twin, "{from}");
                let rewritten = expected.or(Some(TextMismatch::Rewritable));
                let format = JsonFormat::default();
                let twin_mismatch = rewritten.filter(|_| is_rewritten);
                assert_eq!(format.mismatch(&twin), twin_mismatch, "{twin}");
                assert_eq!(format.mismatch(&escaped), rewritten, "{escaped}");
                assert_eq!(write(&escaped), write(&twin), "{escaped}");
                if expected.is_none() {
                    assert_eq!(write(&escaped), by_npm, "{escaped}");
                }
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
    let written = stringify_nice_like("", &value, SW_KEY_ORDER, &compact).unwrap();
    assert!(!written.contains('\n'), "{written}");
    assert!(matches(&compact, &written), "{written}");
    assert_eq!(
        written,
        r#"{"name":"app","version":"1.0.0","lockfileVersion":3,"requires":true,"zzz":1,"packages":{"":{"name":"app","version":"1.0.0"},"node_modules/b":{"version":"2.0.0","engines":{"a":"1","b":"2"}}},"aaa":{"a":2,"b":1}}"#
    );
}
