use std::path::Path;

use npm_reflink_testing::npm_lockfile_text;
use serde_json::{Map, Value};

use super::{
    top_entry::{PKG_ONLY_KEYS, raw::TopMembers},
    *,
};
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, stringify_nice},
    json_format::{JsonFormat, TextMismatch},
    lockfile::{Lockfile, Manifest},
};

#[test]
fn raw_top_entry_check_never_claims_an_entry_npm_rewrites() {
    let unchanged = [
        (
            r#"{"name": "w", "version": "1.0.0", "license": "MIT", "funding": {"url": "https://f.example"}, "engines": {"node": ">=18"}, "description": "x y"}"#,
            "{\n      \"name\": \"w\",\n      \"version\": \"1.0.0\",\n      \"dev\": true,\n      \"license\": \"MIT\",\n      \"funding\": {\n        \"url\": \"https://f.example\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    }",
            Some("a"),
        ),
        (
            r#"{"name": "a", "version": "1.0.0", "dependencies": {"x": "^1"}, "scripts": {"test": "t", "install": ""}}"#,
            r#"{"version": "1.0.0", "dependencies": {"x": "^1"}}"#,
            Some("a"),
        ),
        (
            r#"{"version": "1.0.0", "funding": "https://f.example", "license": {"type": "MIT", "url": "u"}}"#,
            r#"{"version": "1.0.0", "funding": {"url": "https://f.example"}, "license": "MIT"}"#,
            Some("a"),
        ),
        (
            r#"{"name": "a", "version": "1.0.0", "workspaces": ["packages/*"]}"#,
            r#"{"name": "a", "version": "1.0.0", "workspaces": ["packages/*"]}"#,
            None,
        ),
        (
            r#"{"name": "@org/foo", "version": "1.0.0", "funding": "https://f.example", "scripts": {"install": "", "test": "t"}}"#,
            r#"{"version": "1.0.0", "funding": { "url" : "https://f.example" }}"#,
            Some("@org/foo"),
        ),
    ];
    let full_check = [
        (
            r#"{"version": "1.0.0", "funding": "u"}"#,
            r#"{"version": "1.0.0", "funding": "u"}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
            r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": "MIT", "license": {"type": "ISC"}}"#,
            r#"{"version": "1.0.0", "license": "MIT"}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": {"type": ""}}"#,
            r#"{"version": "1.0.0", "license": ""}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": {"type": "MIT"}}"#,
            r#"{"version": "1.0.0", "license": "ISC"}"#,
        ),
        (
            r#"{"version": "1.0.0", "funding": ""}"#,
            r#"{"version": "1.0.0", "funding": {"url": ""}}"#,
        ),
        (
            r#"{"version": "1.0.0", "funding": "u"}"#,
            r#"{"version": "1.0.0", "funding": {"url": "u", "type": "x"}}"#,
        ),
        (
            r#"{"version": "1.0.0", "engines": {}}"#,
            r#"{"version": "1.0.0", "engines": {}}"#,
        ),
        (
            r#"{"version": "1.0.0", "devDependencies": {}}"#,
            r#"{"version": "1.0.0", "devDependencies": {}}"#,
        ),
        (r#"{"version": 1}"#, r#"{"version": 1}"#),
        (
            r#"{"name": "", "version": "1.0.0"}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"name": "a", "version": "1.0.0"}"#,
            r#"{"name": "a", "version": "1.0.0"}"#,
        ),
        (
            r#"{"name": "\u0061", "version": "1.0.0"}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "scripts": {"postinstall": "x"}}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "scripts": "x"}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "bin": "cli.js"}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "directories": {"bin": "b"}}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0"}"#,
            r#"{"version": "1.0.0", "resolved": "x"}"#,
        ),
        (
            r#"{"version": "1.0.0"}"#,
            r#"{"version": "1.0.0", "license": "MIT"}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": "MIT OR X"}"#,
            r#"{"version": "1.0.0", "license": "MITOR X"}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": "a\" b"}"#,
            r#"{"version": "1.0.0", "license": "a\"b"}"#,
        ),
        (
            r#"{"version": "1.0.0", "optionalDependencies": {"x": "1"}, "dependencies": {"x": "1"}}"#,
            r#"{"version": "1.0.0", "optionalDependencies": {"x": "1"}, "dependencies": {"x": "1"}}"#,
        ),
        (
            r#"{"version": "1.0.0", "license": "MIT"}"#,
            r#"{"version": "1.0.0", "license": "ISC", "license": "MIT"}"#,
        ),
        (
            r#"{"version": "1.0.0", "funding": "u"}"#,
            r#"{"version": "1.0.0", "funding": {"url": "u", "url": "u"}}"#,
        ),
        (
            r#"{"name": "@org/foo", "version": "1.0.0"}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "scripts": {"install": "", "install": "x"}}"#,
            r#"{"version": "1.0.0"}"#,
        ),
        (
            r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
            r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
        ),
        (
            r#"{"version": "1.0.0"}"#,
            r#"{"version": "1.0.0", "scripts": {"test": "t"}}"#,
        ),
    ];
    let full = |pkg: &str, lock: &str, folder: Option<&str>| {
        let manifest = Manifest::parse(pkg).unwrap();
        let pkg: Map<String, Value> = serde_json::from_str(pkg).unwrap();
        let lock: Map<String, Value> = serde_json::from_str(lock).unwrap();
        let bin_dir = BinDir {
            dir: Path::new("/nonexistent"),
            step: &|| Some(BinDirStep::Glob),
        };
        top_entry_from_disk(pkg, &manifest, folder, &bin_dir, false, &lock)
    };
    for (pkg, lock, folder) in unchanged {
        assert!(top_entry_unchanged(pkg, lock, folder), "{pkg}");
        assert!(matches!(full(pkg, lock, folder), TopEntry::Same), "{pkg}");
    }
    for (pkg, lock) in full_check {
        assert!(!top_entry_unchanged(pkg, lock, Some("a")), "{pkg} / {lock}");
    }
}

#[test]
fn raw_top_entry_check_defers_every_slot_the_full_check_rewrites() {
    let full = |pkg: &str, lock: &str| {
        let manifest = Manifest::parse(pkg).ok()?;
        let pkg: Map<String, Value> = serde_json::from_str(pkg).ok()?;
        let lock: Map<String, Value> = serde_json::from_str(lock).ok()?;
        let bin_dir = BinDir {
            dir: Path::new("/nonexistent"),
            step: &|| Some(BinDirStep::Glob),
        };
        Some(top_entry_from_disk(
            pkg,
            &manifest,
            Some("a"),
            &bin_dir,
            false,
            &lock,
        ))
    };
    let mut checked = 0;
    for key in TopMembers::KEYS {
        for value in [r#""x""#, r#"{"k": "v"}"#, r#"["x"]"#] {
            let member = format!(r#", "{key}": {value}"#);
            let lock = format!(r#"{{"version": "1.0.0"{member}}}"#);
            for pkg in [
                r#"{"version": "1.0.0"}"#.to_owned(),
                format!(r#"{{"version": "1.0.0"{member}}}"#),
            ] {
                let Some(outcome) = full(&pkg, &lock) else {
                    continue;
                };
                checked += 1;
                assert!(
                    outcome == TopEntry::Same || !top_entry_unchanged(&pkg, &lock, Some("a")),
                    "{pkg} / {lock}: {outcome:?}"
                );
            }
        }
    }
    assert!(checked > TopMembers::KEYS.len() * 3, "{checked}");
    for key in PKG_ONLY_KEYS {
        let lock = format!(r#"{{"version": "1.0.0", "license": "MIT", "{key}": {{"k": "v"}}}}"#);
        assert_eq!(
            full(r#"{"version": "1.0.0", "license": "MIT"}"#, &lock),
            Some(TopEntry::Rewritten(
                serde_json::from_str(r#"{"version": "1.0.0", "license": "MIT"}"#).unwrap()
            )),
            "{key}"
        );
    }
}

const V3: SavedHeader = SavedHeader {
    version: 3,
    lists_legacy: false,
};

fn prune(raw: &str, locs: &[&str]) -> Result<String, String> {
    let lock = Lockfile::parse(raw).unwrap();
    let pruned: BTreeSet<&str> = locs.iter().copied().collect();
    let format = JsonFormat::default();
    edit_lockfile_entries(
        raw,
        &pruned,
        &BTreeMap::new(),
        &BTreeMap::new(),
        lock.packages.as_ref().unwrap(),
        &format,
        format.mismatch(raw).map(|_| V3),
    )
}

#[test]
fn a_lockfile_with_malformed_json_is_rejected_at_every_depth() {
    let malformed: [(&str, &[u8]); 9] = [
        ("unknown escape", br#""\x":1"#),
        ("lone surrogate", br#""\ud800":1"#),
        ("control character", b"\"a\tb\":1"),
        ("invalid UTF-8", b"\"\xff\":1"),
        ("unquoted key", b"a:1"),
        ("no colon", br#""a" 1"#),
        ("no value", br#""a":"#),
        ("trailing comma", br#""a":1,"#),
        ("unterminated key", br#""a"#),
    ];
    for (case, member) in malformed {
        for (open, close) in [("{", "}"), (r#"{"o":{"#, "}}"), (r#"{"l":[{"#, "}]}")] {
            let text = [open.as_bytes(), member, close.as_bytes()].concat();
            assert!(object_members(&text, 0).is_err(), "{case} in {open}");
        }
    }
}

#[test]
fn lockfile_keys_are_decoded_and_kept_in_order_with_duplicates() {
    let raw = r#"{"a":1,"\u0061":{"\"}":[{}]},"é":"\\","\u00e9\/":[],"a":null}"#;
    let (members, end) = object_members(raw.as_bytes(), 0).unwrap();
    let found: Vec<(&str, &str, &str)> = members
        .iter()
        .map(|m| {
            let quoted = &raw[m.key_start..m.value_start - 1];
            (m.key.as_str(), quoted, &raw[m.value_start..m.value_end])
        })
        .collect();
    assert_eq!(
        found,
        [
            ("a", r#""a""#, "1"),
            ("a", r#""\u0061""#, r#"{"\"}":[{}]}"#),
            ("é", r#""é""#, r#""\\""#),
            ("é/", r#""\u00e9\/""#, "[]"),
            ("a", r#""a""#, "null"),
        ]
    );
    assert_eq!(end, raw.len());
}

#[test]
fn prunes_the_legacy_tree_and_drops_emptied_dependencies() {
    let full = serde_json::json!({
        "dependencies": {
            "a": { "version": "file:packages/a", "requires": { "k": "1.0.0" },
                   "dependencies": { "even": { "extraneous": true, "version": "1.0.0" } } },
            "is-number": { "dependencies": { "odd": { "extraneous": true, "version": "3.0.1" } },
                           "version": "7.0.0" },
            "k": { "version": "1.0.0" }
        },
        "lockfileVersion": 2,
        "packages": {
            "": { "workspaces": ["packages/a"] },
            "node_modules/a": { "link": true, "resolved": "packages/a" },
            "node_modules/is-number": { "version": "7.0.0" },
            "node_modules/is-number/node_modules/odd": { "extraneous": true, "version": "3.0.1" },
            "node_modules/k": { "version": "1.0.0" },
            "packages/a": { "version": "1.0.0" },
            "packages/a/node_modules/even": { "extraneous": true, "version": "1.0.0" }
        }
    });
    let mut expected = full.clone();
    expected["dependencies"]["a"]
        .as_object_mut()
        .unwrap()
        .remove("dependencies");
    expected["dependencies"]["is-number"]
        .as_object_mut()
        .unwrap()
        .remove("dependencies");
    for loc in [
        "node_modules/is-number/node_modules/odd",
        "packages/a/node_modules/even",
    ] {
        expected["packages"].as_object_mut().unwrap().remove(loc);
    }
    let out = prune(
        &npm_lockfile_text(&full),
        &[
            "node_modules/is-number/node_modules/odd",
            "packages/a/node_modules/even",
        ],
    )
    .unwrap();
    assert_eq!(out, npm_lockfile_text(&expected));
}

#[test]
fn edit_lockfile_normalizes_reorders_deletes_and_combines_with_pruning() {
    let raw = "{\n  \"name\": \"app\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"app\"\n    },\n    \"node_modules/a\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"a\": \"./cli.mjs\"\n      }\n    },\n    \"node_modules/b\": {\n      \"version\": \"1.0.0\",\n      \"bin\": \"./run.js\",\n      \"license\": \"MIT\",\n      \"dependencies\": {\n        \"a\": \"1.0.0\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    },\n    \"node_modules/c\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"bad\": \".\"\n      }\n    },\n    \"node_modules/x\": {\n      \"version\": \"1.0.0\",\n      \"extraneous\": true\n    }\n  }\n}\n";
    let lock = Lockfile::parse(raw).unwrap();
    let pruned: BTreeSet<&str> = ["node_modules/x"].into_iter().collect();
    let mut bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    bin_edits.insert(
        "node_modules/a".to_owned(),
        Some(BTreeMap::from([("a".to_owned(), "cli.mjs".to_owned())])),
    );
    bin_edits.insert(
        "node_modules/b".to_owned(),
        Some(BTreeMap::from([("b".to_owned(), "run.js".to_owned())])),
    );
    bin_edits.insert("node_modules/c".to_owned(), None);

    let sp2 = JsonFormat::default();
    let out = edit_lockfile_entries(
        raw,
        &pruned,
        &bin_edits,
        &BTreeMap::new(),
        lock.packages.as_ref().unwrap(),
        &sp2,
        sp2.mismatch(raw).map(|_| V3),
    )
    .unwrap();
    let expected = "{\n  \"name\": \"app\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"app\"\n    },\n    \"node_modules/a\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"a\": \"cli.mjs\"\n      }\n    },\n    \"node_modules/b\": {\n      \"version\": \"1.0.0\",\n      \"license\": \"MIT\",\n      \"dependencies\": {\n        \"a\": \"1.0.0\"\n      },\n      \"bin\": {\n        \"b\": \"run.js\"\n      },\n      \"engines\": {\n        \"node\": \">=18\"\n      }\n    },\n    \"node_modules/c\": {\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
    assert_eq!(out, expected);
}

#[test]
fn only_a_lockfile_with_the_lines_npm_writes_needs_no_rewrite() {
    let lock = serde_json::json!({
        "name": "project",
        "lockfileVersion": 3,
        "packages": {
            "": {"name": "project", "dependencies": {"a": "1", "b": ">=1, <2", "c": "3"}},
            "node_modules/a": {
                "version": "1.0.0",
                "dev": true,
                "deprecated": "use b, it's {new}, [fast]",
                "engines": {},
                "funding": [{"type": "x", "url": "https://f.example"}],
                "os": ["linux", "darwin"],
            },
            "node_modules/b": {"version": "1.0.0", "bin": {"b": "b.js"}},
        },
    });
    let plain = stringify_nice(&lock, SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let is_as_by_npm = |text: &str| JsonFormat::detect(text).mismatch(text).is_none();
    assert!(is_as_by_npm(&plain), "{plain}");
    assert!(is_as_by_npm(&plain.replace('\n', "\r\n")));

    let entry = "    \"node_modules/b\": {\n      \"version\": \"1.0.0\",\n      \"bin\": {\n        \"b\": \"b.js\"\n      }\n    }";
    let moved = plain.replace(&format!(",\n{entry}"), "").replace(
        "    \"node_modules/a\"",
        &format!("{entry},\n    \"node_modules/a\""),
    );
    for (change, from, to) in [
        (
            "fields swapped",
            "\"deprecated\": \"use b, it's {new}, [fast]\",\n      \"dev\": true",
            "\"dev\": true,\n      \"deprecated\": \"use b, it's {new}, [fast]\"",
        ),
        (
            "dependencies swapped",
            "\"b\": \">=1, <2\",\n        \"c\": \"3\"",
            "\"c\": \"3\",\n        \"b\": \">=1, <2\"",
        ),
        (
            "fields in a list swapped",
            "\"type\": \"x\",\n          \"url\": \"https://f.example\"",
            "\"url\": \"https://f.example\",\n          \"type\": \"x\"",
        ),
        (
            "a field twice",
            "\"dev\": true,",
            "\"dev\": true,\n      \"dev\": true,",
        ),
        (
            "an object on one line",
            "{\n        \"b\": \"b.js\"\n      }",
            "{\"b\": \"b.js\"}",
        ),
        (
            "a list on one line",
            "[\n        \"linux\",\n        \"darwin\"\n      ]",
            "[\"linux\", \"darwin\"]",
        ),
        (
            "two fields on one line",
            "[fast]\",\n      \"dev\"",
            "[fast]\", \"dev\"",
        ),
        ("no space", "\"dev\": true", "\"dev\":true"),
        ("two spaces", "\"dev\": true", "\"dev\":  true"),
        (
            "a space before the colon",
            "\"dev\": true",
            "\"dev\" : true",
        ),
        (
            "a space before the comma",
            "\"dev\": true,",
            "\"dev\": true ,",
        ),
        ("an escaped letter", "\"b.js\"", "\"\\u0062.js\""),
        ("an escaped slash", "https://f", "https:\\/\\/f"),
        ("an escaped name", "\"os\"", "\"\\u006fs\""),
        ("an open list", "\"engines\": {}", "\"engines\": {\n      }"),
    ] {
        let changed = plain.replacen(from, to, 1);
        assert_ne!(changed, plain, "{change}");
        assert_eq!(
            serde_json::from_str::<Value>(&changed).unwrap(),
            serde_json::from_str::<Value>(&plain).unwrap(),
            "{change}"
        );
        assert!(!is_as_by_npm(&changed), "{change}");
    }
    assert_eq!(
        serde_json::from_str::<Value>(&moved).unwrap()["packages"],
        serde_json::from_str::<Value>(&plain).unwrap()["packages"]
    );
    assert!(moved != plain && !is_as_by_npm(&moved), "{moved}");

    let named = |first: &str, second: &str| {
        plain.replace(
            "\"b\": \">=1, <2\",\n        \"c\": \"3\"",
            &format!("\"{first}\": \"1\",\n        \"{second}\": \"3\""),
        )
    };
    for (first, second, expected) in [
        ("b", "B", None),
        ("B", "b", Some(TextMismatch::Rewritable)),
        ("b-c", "b.c", None),
        ("b.c", "b-c", Some(TextMismatch::Rewritable)),
        ("zed", "\u{e9}", None),
        ("\u{e9}", "zed", None),
    ] {
        let text = named(first, second);
        assert_eq!(
            JsonFormat::default().mismatch(&text),
            expected,
            "{first} {second}"
        );
    }
    let in_another_object =
        named("b", "\u{e9}").replace("\"b.js\"", "\"b.js\",\n        \"a\": \"a.js\"");
    let in_the_same_object = named("zed", "\u{e9}\": \"1\",\n        \"b");
    let with_other_indent = named("zed", "\u{e9}").replace("  ", "    ");
    for (text, expected) in [
        (with_other_indent, TextMismatch::Rewritable),
        (in_another_object, TextMismatch::OrderAmongUnusualKeys),
        (in_the_same_object, TextMismatch::OrderAmongUnusualKeys),
    ] {
        let one_line = text.replace('\n', "");
        for text in [text, one_line] {
            let mismatch = JsonFormat::default().mismatch(&text);
            assert_eq!(mismatch, Some(expected), "{text}");
        }
    }
}
