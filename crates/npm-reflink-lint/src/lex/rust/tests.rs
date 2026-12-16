use super::lex;
use crate::lex::{
    CommentStyle::{Block, InnerBlockDoc, InnerDoc, Line, OuterBlockDoc, OuterDoc},
    Kind::{self, Comment, Ident, Lifetime, Literal, Punct, Shebang},
};

type Case<'a> = (&'a str, &'a [(Kind, &'a str)]);

fn check(cases: &[Case<'_>]) {
    for (src, want) in cases {
        let got: Vec<(Kind, &str)> = lex(src)
            .unwrap_or_else(|e| panic!("{src:?}: {e}"))
            .into_iter()
            .map(|t| (t.kind, t.text(src)))
            .collect();
        assert_eq!(got, want.to_vec(), "{src:?}");
    }
}

#[test]
fn line_comments_and_doc_styles() {
    check(&[
        ("// a", &[(Comment(Line), "// a")]),
        ("/// a", &[(Comment(OuterDoc), "/// a")]),
        ("//! a", &[(Comment(InnerDoc), "//! a")]),
        ("//// a", &[(Comment(Line), "//// a")]),
        (
            "x // a\ny",
            &[(Ident, "x"), (Comment(Line), "// a"), (Ident, "y")],
        ),
    ]);
}

#[test]
fn block_comments_nest_and_classify() {
    check(&[
        (
            "/* /* */ */ x",
            &[(Comment(Block), "/* /* */ */"), (Ident, "x")],
        ),
        ("/** d */", &[(Comment(OuterBlockDoc), "/** d */")]),
        ("/*! d */", &[(Comment(InnerBlockDoc), "/*! d */")]),
        ("/**/", &[(Comment(Block), "/**/")]),
        ("/***/", &[(Comment(Block), "/***/")]),
        (
            "/* a */ / b",
            &[(Comment(Block), "/* a */"), (Punct, "/"), (Ident, "b")],
        ),
    ]);
}

#[test]
fn strings_with_escapes_and_continuations() {
    check(&[
        (r#""\"""#, &[(Literal, r#""\"""#)]),
        (r#""\\" x"#, &[(Literal, r#""\\""#), (Ident, "x")]),
        ("\"a\\\nb\"", &[(Literal, "\"a\\\nb\"")]),
        (
            r#""// not a comment""#,
            &[(Literal, r#""// not a comment""#)],
        ),
        (r#""https://x/*y*/""#, &[(Literal, r#""https://x/*y*/""#)]),
        (
            r#"concat!("// npm-reflink-hook-version: ", v)"#,
            &[
                (Ident, "concat"),
                (Punct, "!"),
                (Punct, "("),
                (Literal, r#""// npm-reflink-hook-version: ""#),
                (Punct, ","),
                (Ident, "v"),
                (Punct, ")"),
            ],
        ),
    ]);
}

#[test]
fn raw_byte_and_c_strings() {
    check(&[
        (r#"r"a // b""#, &[(Literal, r#"r"a // b""#)]),
        (r##"r#"a "b" // c"#"##, &[(Literal, r##"r#"a "b" // c"#"##)]),
        (
            r###"r##"a "# b"## x"###,
            &[(Literal, r###"r##"a "# b"##"###), (Ident, "x")],
        ),
        (r#"b"x""#, &[(Literal, r#"b"x""#)]),
        (r##"br#"x"#"##, &[(Literal, r##"br#"x"#"##)]),
        (r#"c"x""#, &[(Literal, r#"c"x""#)]),
        (r##"cr#"x"#"##, &[(Literal, r##"cr#"x"#"##)]),
        ("r\"a\n// b\"", &[(Literal, "r\"a\n// b\"")]),
    ]);
}

#[test]
fn raw_identifiers_are_not_raw_strings() {
    check(&[
        ("r#type", &[(Ident, "r#type")]),
        (
            "r#match + r",
            &[(Ident, "r#match"), (Punct, "+"), (Ident, "r")],
        ),
    ]);
}

#[test]
fn char_literals_versus_lifetimes() {
    check(&[
        ("'a'", &[(Literal, "'a'")]),
        (r"'\''", &[(Literal, r"'\''")]),
        (r"'\\'", &[(Literal, r"'\\'")]),
        (r"'\u{1F600}'", &[(Literal, r"'\u{1F600}'")]),
        ("'\"'", &[(Literal, "'\"'")]),
        ("'/'", &[(Literal, "'/'")]),
        ("'⠋'", &[(Literal, "'⠋'")]),
        ("'a", &[(Lifetime, "'a")]),
        (
            "&'static str",
            &[(Punct, "&"), (Lifetime, "'static"), (Ident, "str")],
        ),
        (
            "'outer: loop",
            &[(Lifetime, "'outer"), (Punct, ":"), (Ident, "loop")],
        ),
        ("'_", &[(Lifetime, "'_")]),
        (
            "<'a, 'b>",
            &[
                (Punct, "<"),
                (Lifetime, "'a"),
                (Punct, ","),
                (Lifetime, "'b"),
                (Punct, ">"),
            ],
        ),
    ]);
}

#[test]
fn byte_chars() {
    check(&[
        (r"b'\''", &[(Literal, r"b'\''")]),
        ("b'/'", &[(Literal, "b'/'")]),
        ("b'a' x", &[(Literal, "b'a'"), (Ident, "x")]),
    ]);
}

#[test]
fn shebang_only_on_line_one_and_not_inner_attribute() {
    check(&[
        (
            "#!/usr/bin/env run\nfn",
            &[(Shebang, "#!/usr/bin/env run"), (Ident, "fn")],
        ),
        (
            "#![deny(x)]",
            &[
                (Punct, "#"),
                (Punct, "!"),
                (Punct, "["),
                (Ident, "deny"),
                (Punct, "("),
                (Ident, "x"),
                (Punct, ")"),
                (Punct, "]"),
            ],
        ),
        (
            "#! [deny]",
            &[
                (Punct, "#"),
                (Punct, "!"),
                (Punct, "["),
                (Ident, "deny"),
                (Punct, "]"),
            ],
        ),
        (
            "x\n#!y",
            &[(Ident, "x"), (Punct, "#"), (Punct, "!"), (Ident, "y")],
        ),
    ]);
}

#[test]
fn slash_is_always_an_operator() {
    check(&[
        ("a / b", &[(Ident, "a"), (Punct, "/"), (Ident, "b")]),
        (
            "a /= b",
            &[(Ident, "a"), (Punct, "/"), (Punct, "="), (Ident, "b")],
        ),
    ]);
}

#[test]
fn numbers_keep_suffixes_and_exponents() {
    check(&[
        ("1u8", &[(Literal, "1u8")]),
        ("0x_ff", &[(Literal, "0x_ff")]),
        ("1e-3", &[(Literal, "1e-3")]),
        ("1.5E+10", &[(Literal, "1.5E+10")]),
        ("1.0f64", &[(Literal, "1.0f64")]),
        ("0x1e-3", &[(Literal, "0x1e"), (Punct, "-"), (Literal, "3")]),
        (
            "1usize - 1",
            &[(Literal, "1usize"), (Punct, "-"), (Literal, "1")],
        ),
        (
            "1..2",
            &[(Literal, "1"), (Punct, "."), (Punct, "."), (Literal, "2")],
        ),
        (
            "1.max(2)",
            &[
                (Literal, "1"),
                (Punct, "."),
                (Ident, "max"),
                (Punct, "("),
                (Literal, "2"),
                (Punct, ")"),
            ],
        ),
    ]);
}

#[test]
fn keyword_unsafe_is_distinct_from_identifiers_containing_it() {
    check(&[(
        "unsafe ini_unsafe UNSAFE_COMMIT_REASON UnsafeSymlink r#unsafe",
        &[
            (Ident, "unsafe"),
            (Ident, "ini_unsafe"),
            (Ident, "UNSAFE_COMMIT_REASON"),
            (Ident, "UnsafeSymlink"),
            (Ident, "r#unsafe"),
        ],
    )]);
}

#[test]
fn lines_count_newlines_and_crlf() {
    let src = "a\r\n// c\r\nr\"x\ny\"\n/* p\nq */ b";
    let lines: Vec<(usize, &str)> = lex(src)
        .unwrap()
        .into_iter()
        .map(|t| (t.line, t.text(src)))
        .collect();
    assert_eq!(
        lines,
        [
            (1, "a"),
            (2, "// c\r"),
            (3, "r\"x\ny\""),
            (5, "/* p\nq */"),
            (6, "b"),
        ]
    );
}

#[test]
fn unterminated_literals_and_comments_are_errors() {
    let cases = [
        ("\"abc", 1, "unterminated string"),
        ("x\n/* a /* b */", 2, "unterminated block comment"),
        ("r#\"abc\"", 1, "unterminated raw string"),
        ("r##\"a\"#", 1, "unterminated raw string"),
        ("'\\a", 1, "unterminated character literal"),
        ("br#x", 1, "malformed raw string"),
        ("' x", 1, "stray `'`"),
    ];
    for (src, line, message) in cases {
        let error = lex(src).unwrap_err();
        assert_eq!(
            (error.line, error.message.as_str()),
            (line, message),
            "{src:?}"
        );
    }
}
