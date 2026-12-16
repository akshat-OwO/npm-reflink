use std::{collections::BTreeMap, path::Path};

use super::hits;
use crate::{
    Rule::{JsLineWidth, MaxLines, NoComments},
    classify::{self, Class},
    lex::Lang,
    rules::{check_test_file, line_count},
};

#[test]
fn physical_lines_count_a_missing_final_newline() {
    let cases = [
        ("", 0),
        ("a", 1),
        ("a\n", 1),
        ("a\nb", 2),
        ("\n\n", 2),
        ("a\r\nb\r\n", 2),
    ];
    for (src, want) in cases {
        assert_eq!(line_count(src), want, "{src:?}");
    }
}

#[test]
fn production_and_test_limits() {
    let lines = |n: usize| "x\n".repeat(n);
    let cases = [
        ("crates/a/src/lib.rs", 500, 501),
        ("crates/a/build.rs", 500, 501),
        ("crates/a/hook/main/x.cjs", 500, 501),
        ("crates/a/src/foo/tests.rs", 800, 801),
        ("crates/a/tests/it.rs", 800, 801),
    ];
    for (rel, ok, over) in cases {
        assert_eq!(hits(rel, &lines(ok)), [], "{rel}");
        assert_eq!(hits(rel, &lines(over)), [(MaxLines, 1)], "{rel}");
    }
}

#[test]
fn js_width_counts_chars_not_bytes() {
    let rel = "crates/a/hook/loader.cjs";
    let braille = format!("'{}';\n", "⠋".repeat(97));
    assert_eq!(hits(rel, &braille), []);
    let wide = format!("x;\n'{}';\r\n", "a".repeat(98));
    assert_eq!(hits(rel, &wide), [(JsLineWidth, 2)]);
    assert_eq!(
        hits("crates/a/src/lib.rs", &format!("{}\n", "a".repeat(120))),
        []
    );
}

#[test]
fn loader_header_is_allowed_only_on_loader_line_one() {
    let header = classify::LOADER_HEADER;
    let src = format!("{header}\n'use strict';\n");
    assert_eq!(hits(classify::LOADER, &src), []);
    assert_eq!(
        hits("crates/npm-reflink-cli/hook/main/a.cjs", &src),
        [(NoComments, 1)]
    );
    let late = format!("'use strict';\n{header}\n");
    assert_eq!(hits(classify::LOADER, &late), [(NoComments, 2)]);
    let html = "<!-- a\nx;\n--> b\n";
    assert_eq!(
        hits(classify::LOADER, html),
        [(NoComments, 1), (NoComments, 3)]
    );
}

#[test]
fn classification_follows_test_path_patterns() {
    let rust = |test| {
        Some(Class {
            lang: Lang::Rust,
            test,
        })
    };
    let js = Some(Class {
        lang: Lang::Js,
        test: false,
    });
    let cases = [
        ("crates/a/src/lib.rs", rust(false)),
        ("crates/a/build.rs", rust(false)),
        ("crates/a/tests/it.rs", rust(true)),
        ("crates/a/tests/hook_e2e/main.rs", rust(true)),
        ("crates/a/src/foo/tests.rs", rust(true)),
        ("crates/a/src/foo/tests/mod.rs", rust(true)),
        ("crates/a/src/foo/tests/bar.rs", rust(true)),
        ("crates/a/src/foo/bar_tests.rs", rust(true)),
        ("crates/a/src/contests.rs", rust(false)),
        ("crates/a/hook/main/x.cjs", js),
        ("crates/a/tests/fixtures/x.rs", None),
        ("crates/a/target/x.rs", None),
        ("crates/a/src/.x.rs.strip-tmp.rs", None),
        ("crates/a/README.md", None),
        ("scripts/x.cjs", None),
    ];
    for (rel, want) in cases {
        assert_eq!(classify::classify(rel), want, "{rel}");
    }
    assert!(classify::is_src_test_pattern("crates/a/src/x/tests.rs"));
    assert!(!classify::is_src_test_pattern("crates/a/tests/x.rs"));
}

#[test]
fn relative_paths_fall_back_to_the_last_crates_component() {
    let root = Path::new("/w");
    let inside = classify::rel_path(Some(root), Path::new("/w/crates/a/src/lib.rs"));
    assert_eq!(inside, "crates/a/src/lib.rs");
    let outside = classify::rel_path(Some(root), Path::new("/tmp/x/crates/a/hook/loader.cjs"));
    assert_eq!(outside, "crates/a/hook/loader.cjs");
}

fn legitimacy(files: &[(&str, &str)], rel: &str) -> Vec<String> {
    let map: BTreeMap<String, String> = files
        .iter()
        .map(|(p, s)| ((*p).to_owned(), (*s).to_owned()))
        .collect();
    let read = |p: &str| map.get(p).cloned();
    check_test_file(rel, &read)
        .into_iter()
        .map(|v| v.message)
        .collect()
}

#[test]
fn test_files_must_be_reached_through_cfg_test() {
    let lib = "crates/a/src/lib.rs";
    let ok: &[(&str, &str)] = &[
        (lib, "mod foo;\n#[cfg(test)]\nmod tests;\n"),
        (
            "crates/a/src/foo/mod.rs",
            "#[cfg(test)]\npub(crate) mod tests;\nmod bar_tests;\n",
        ),
        ("crates/a/src/foo/tests/mod.rs", "mod deep;\n"),
        ("crates/a/src/foo.rs", ""),
    ];
    for rel in [
        "crates/a/src/tests.rs",
        "crates/a/src/foo/tests/mod.rs",
        "crates/a/src/foo/tests/deep.rs",
    ] {
        assert_eq!(legitimacy(ok, rel), Vec::<String>::new(), "{rel}");
    }
    let open = legitimacy(ok, "crates/a/src/foo/bar_tests.rs");
    assert_eq!(open.len(), 1);
    assert!(open[0].contains("reachable without"), "{open:?}");

    let shared_ungated: &[(&str, &str)] = &[
        ("crates/a/src/lib.rs", "#[cfg(test)]\nmod tests;\n"),
        ("crates/a/src/main.rs", "mod tests;\n"),
    ];
    let shared = legitimacy(shared_ungated, "crates/a/src/tests.rs");
    assert_eq!(shared.len(), 1);
    assert!(shared[0].contains("reachable without"), "{shared:?}");

    let shared_gated: &[(&str, &str)] = &[
        ("crates/a/src/lib.rs", "#[cfg(test)]\nmod tests;\n"),
        ("crates/a/src/main.rs", "#[cfg(test)]\nmod tests;\n"),
    ];
    assert_eq!(
        legitimacy(shared_gated, "crates/a/src/tests.rs"),
        Vec::<String>::new()
    );

    let duplicate_decl: &[(&str, &str)] = &[(
        "crates/a/src/lib.rs",
        "#[cfg(test)]\nmod tests;\nmod tests;\n",
    )];
    let dup = legitimacy(duplicate_decl, "crates/a/src/tests.rs");
    assert_eq!(dup.len(), 1);
    assert!(dup[0].contains("reachable without"), "{dup:?}");
}

#[test]
fn test_files_inherit_cfg_test_from_any_ancestor() {
    let files: &[(&str, &str)] = &[
        ("crates/a/src/main.rs", "#[cfg(test)]\nmod support;\n"),
        ("crates/a/src/support.rs", "mod tests;\n"),
    ];
    assert_eq!(
        legitimacy(files, "crates/a/src/support/tests.rs"),
        Vec::<String>::new()
    );
}

#[test]
fn undeclared_or_nested_declarations_are_reported() {
    let files: &[(&str, &str)] = &[
        ("crates/a/src/lib.rs", "fn f() {\n    mod tests;\n}\n"),
        ("crates/a/src/x/mod.rs", "#[cfg(test)]\nmod tests {}\n"),
    ];
    for rel in ["crates/a/src/tests.rs", "crates/a/src/x/tests.rs"] {
        let found = legitimacy(files, rel);
        assert_eq!(found.len(), 1, "{rel}");
        assert!(
            found[0].starts_with("no parent module declares `mod tests;`"),
            "{found:?}"
        );
    }
}
