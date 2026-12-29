use std::fs;

use super::*;

#[test]
fn overrides_keep_javascript_property_order() {
    let raw = r#"{ "overrides": {
            "glob@11": "11.0.3", "10": "a", "glob@10": "10.4.5", "2": "b",
            "01": "c", "4294967295": "d", "glob@11": { ".": "11.0.4" }, "x": [1, null]
        } }"#;
    let manifest = Manifest::parse(raw).unwrap();
    let Some(OrderedJson::Object(entries)) = &manifest.overrides else {
        panic!("expected an object, got {:?}", manifest.overrides);
    };
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        ["2", "10", "glob@11", "glob@10", "01", "4294967295", "x"]
    );
    assert_eq!(
        entries[2].1,
        OrderedJson::Object(vec![(
            ".".to_owned(),
            OrderedJson::String("11.0.4".to_owned())
        )])
    );
    assert_eq!(
        serde_json::to_string(&manifest.overrides).unwrap(),
        r#"{"2":"b","10":"a","glob@11":{".":"11.0.4"},"glob@10":"10.4.5","01":"c","4294967295":"d","x":[1,null]}"#
    );
    assert_eq!(
        Manifest::parse(r#"{ "overrides": null }"#)
            .unwrap()
            .overrides,
        None
    );
}

#[test]
fn renamed_manifest_bins_replace_pending_keys_in_declaration_order() {
    let manifest = Manifest::parse(
        r#"{"bin":{
            "a/run":"first","b/run":"second","run":"unused","a/run":"updated",
            "./keep":null,"keep":"kept",
            "./alpha":"first.js","alpha/.":"second.js","alpha":"second.js",
            "./beta":"bin:first.js","beta":"unused.js",
            "gamma/nested/..":"bin:third.js"
        }}"#,
    )
    .unwrap();
    assert_eq!(
        manifest.normalized_bins(None),
        BTreeMap::from([
            ("alpha".to_owned(), "second.js".to_owned()),
            ("beta".to_owned(), "bin/first.js".to_owned()),
            ("gamma".to_owned(), "bin/third.js".to_owned()),
            ("keep".to_owned(), "kept".to_owned()),
            ("run".to_owned(), "second".to_owned()),
        ])
    );
}

#[test]
fn manifest_bin_targets_use_npm_path_separators() {
    for (bin, expected) in [
        (r#""bin:run""#, "bin/run"),
        (r#"["bin:run"]"#, "bin/run"),
        (r#"{"run":"bin:run"}"#, "bin/run"),
        (r#"{"./run":"bin/run:","run":"unused"}"#, "bin/run/"),
        (r#"{"run/":"bin/run//"}"#, "bin/run/"),
        (r#""bin/run\\""#, "bin/run/"),
        (r#"["bin/run/"]"#, "bin/run/"),
        (r#"{"run":"bin/run/."}"#, "bin/run"),
        (r#"{"./run":"bin/../","run":"kept"}"#, "kept"),
    ] {
        let raw = format!(r#"{{"name":"run","bin":{bin}}}"#);
        let manifest = Manifest::parse(&raw).unwrap();
        assert_eq!(
            manifest.normalized_bins(None),
            BTreeMap::from([("run".to_owned(), expected.to_owned())]),
            "{bin}"
        );
    }
}

#[test]
fn classify_bin_field_covers_normalized_stripped_rewritten_and_unmodeled() {
    let parse_entry = |bin_json: &str| {
        let raw = format!(
            r#"{{"lockfileVersion":3,"packages":{{"":{{}},"node_modules/pkg":{{"version":"1.0.0","bin":{bin_json}}}}}}}"#
        );
        let lock = Lockfile::parse(&raw).unwrap();
        lock.packages
            .as_ref()
            .unwrap()
            .get("node_modules/pkg")
            .unwrap()
            .classify_bin(Some("pkg"))
    };

    assert_eq!(
        parse_entry(r#"{"a":"bin/a.js","b":"bin/b.js"}"#),
        BinNormalization::Normalized
    );
    assert_eq!(parse_entry(r#"{}"#), BinNormalization::AlwaysStripped);
    assert_eq!(parse_entry(r#""""#), BinNormalization::AlwaysStripped);
    assert_eq!(parse_entry(r#"[]"#), BinNormalization::AlwaysStripped);

    assert_eq!(
        parse_entry(r#"{"vitest":"./vitest.mjs"}"#),
        BinNormalization::NeedsNormalization {
            normalized: BTreeMap::from([("vitest".to_owned(), "vitest.mjs".to_owned())]),
            raw_map_unsorted: None,
        }
    );
    assert_eq!(
        parse_entry(r#""./cli.mjs""#),
        BinNormalization::NeedsNormalization {
            normalized: BTreeMap::from([("pkg".to_owned(), "cli.mjs".to_owned())]),
            raw_map_unsorted: None,
        }
    );
    assert_eq!(
        parse_entry(r#"["./bin/one.js","./bin/two.js"]"#),
        BinNormalization::NeedsNormalization {
            normalized: BTreeMap::from([
                ("one.js".to_owned(), "bin/one.js".to_owned()),
                ("two.js".to_owned(), "bin/two.js".to_owned()),
            ]),
            raw_map_unsorted: None,
        }
    );
    assert_eq!(
        parse_entry(r#"{"bad":"."}"#),
        BinNormalization::NeedsNormalization {
            normalized: BTreeMap::new(),
            raw_map_unsorted: None,
        }
    );
    assert_eq!(
        parse_entry(r#"{"z":"z.js","a":"a.js"}"#),
        BinNormalization::NeedsNormalization {
            normalized: BTreeMap::from([
                ("a".to_owned(), "a.js".to_owned()),
                ("z".to_owned(), "z.js".to_owned()),
            ]),
            raw_map_unsorted: Some(BTreeMap::from([
                ("a".to_owned(), "a.js".to_owned()),
                ("z".to_owned(), "z.js".to_owned()),
            ])),
        }
    );
    assert_eq!(
        parse_entry(
            r#"{"0":"z.js","2":"two.js","10":"ten.js","4294967294":"max.js","version":"v.js","01":"zero-one.js","4294967295":"over.js"}"#
        ),
        BinNormalization::Normalized
    );
    assert!(matches!(
        parse_entry(r#"{"version":"v.js","10":"ten.js","2":"two.js"}"#),
        BinNormalization::NeedsNormalization {
            raw_map_unsorted: Some(_),
            ..
        }
    ));

    assert!(matches!(
        parse_entry(r#"{"a/x":"./1.js","b/x":"./2.js"}"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"["a/x.js","b/x.js"]"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"{"a":null}"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"{"a":123}"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"null"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"false"#),
        BinNormalization::Unmodeled { .. }
    ));
    assert!(matches!(
        parse_entry(r#"[123]"#),
        BinNormalization::Unmodeled { .. }
    ));
}

#[test]
fn workspace_discovery_skips_only_owned_staging_trees() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let cwd = tmp.path();
    let write = |rel: &str, name: &str| {
        let dir = cwd.join(rel);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
        )
        .unwrap();
    };
    fs::write(
        cwd.join("package.json"),
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/**"]}"#,
    )
    .unwrap();
    write("packages/ws", "ws");
    write("packages/ws/node_modules/dep", "dep");
    write("packages/ws/node_modules.npm-reflink-tmp-7/dep", "dep");
    write(
        "packages/ws/node_modules.npm-reflink-tmp-7/@s/scoped",
        "@s/scoped",
    );
    write("packages/ws/node_modules.npm-reflink-tmp-8/other", "other");

    let all = ProjectManifests::load_from_dir(cwd).unwrap();
    assert_eq!(
        all.workspaces
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "packages/ws",
            "packages/ws/node_modules.npm-reflink-tmp-7/@s/scoped",
            "packages/ws/node_modules.npm-reflink-tmp-7/dep",
            "packages/ws/node_modules.npm-reflink-tmp-8/other",
        ]
    );

    let owned: BTreeSet<String> = ["packages/ws/node_modules.npm-reflink-tmp-7".to_owned()].into();
    let skipped = ProjectManifests::load_from_dir_skipping(cwd, &owned).unwrap();
    assert_eq!(
        skipped
            .workspaces
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "packages/ws",
            "packages/ws/node_modules.npm-reflink-tmp-8/other",
        ]
    );
}

#[test]
fn a_deprecation_message_is_the_text_npm_prints_for_the_value() {
    for (value, message) in [
        (r#""old""#, Some("old")),
        (r#"" ""#, Some(" ")),
        ("true", Some("true")),
        ("1.5", Some("1.5")),
        (
            r#"["a", ["b", null, 1e21], {}]"#,
            Some("a,b,,1e+21,[object Object]"),
        ),
        ("[]", Some("")),
        ("{}", Some("[object Object]")),
        (r#"{ "message": "old" }"#, Some("[object Object]")),
        (r#""""#, None),
        ("null", None),
        ("false", None),
        ("-0", None),
        (r#"{ "toString": 1 }"#, None),
    ] {
        let json = format!(r#"{{ "deprecated": {value} }}"#);
        let entry: LockfilePackage<'_> = serde_json::from_str(&json).unwrap();
        assert_eq!(entry.deprecated.message(), message, "{value}");
    }
}
