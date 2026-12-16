use super::lex;
use crate::lex::{
    CommentStyle::{Block, HtmlClose, HtmlOpen, Line},
    Kind::{self, Comment, Ident, Literal, Punct, Shebang},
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
fn strings_with_escapes_and_continuations() {
    check(&[
        (r"'a\'b'", &[(Literal, r"'a\'b'")]),
        (r#""a\"b""#, &[(Literal, r#""a\"b""#)]),
        ("'a\\\nb'", &[(Literal, "'a\\\nb'")]),
        ("'a\\\r\nb'", &[(Literal, "'a\\\r\nb'")]),
        (
            "'// x' + \"/* y\"",
            &[(Literal, "'// x'"), (Punct, "+"), (Literal, "\"/* y\"")],
        ),
        ("'⠋ / ⠙'", &[(Literal, "'⠋ / ⠙'")]),
    ]);
}

#[test]
fn templates_nest_substitutions() {
    check(&[
        ("`a // b`", &[(Literal, "`a // b`")]),
        (
            "`a ${b} c`",
            &[(Literal, "`a ${"), (Ident, "b"), (Literal, "} c`")],
        ),
        (
            "`a ${ `in ${x} //` } // b`",
            &[
                (Literal, "`a ${"),
                (Literal, "`in ${"),
                (Ident, "x"),
                (Literal, "} //`"),
                (Literal, "} // b`"),
            ],
        ),
        (
            "`${ {a: 1}.a }`",
            &[
                (Literal, "`${"),
                (Punct, "{"),
                (Ident, "a"),
                (Punct, ":"),
                (Literal, "1"),
                (Punct, "}"),
                (Punct, "."),
                (Ident, "a"),
                (Literal, "}`"),
            ],
        ),
        (r"`\${x}`", &[(Literal, r"`\${x}`")]),
        (
            "`${/a/}`",
            &[(Literal, "`${"), (Literal, "/a/"), (Literal, "}`")],
        ),
    ]);
}

#[test]
fn regex_versus_division() {
    check(&[
        (
            "a / b / c",
            &[
                (Ident, "a"),
                (Punct, "/"),
                (Ident, "b"),
                (Punct, "/"),
                (Ident, "c"),
            ],
        ),
        (
            "x = /re\\/x/g",
            &[(Ident, "x"), (Punct, "="), (Literal, "/re\\/x/g")],
        ),
        (
            "/[/]/.test(s)",
            &[
                (Literal, "/[/]/"),
                (Punct, "."),
                (Ident, "test"),
                (Punct, "("),
                (Ident, "s"),
                (Punct, ")"),
            ],
        ),
        ("return /a/", &[(Ident, "return"), (Literal, "/a/")]),
        ("typeof /a/", &[(Ident, "typeof"), (Literal, "/a/")]),
        (
            "(a) / 2",
            &[
                (Punct, "("),
                (Ident, "a"),
                (Punct, ")"),
                (Punct, "/"),
                (Literal, "2"),
            ],
        ),
        (
            "a[0] / 2",
            &[
                (Ident, "a"),
                (Punct, "["),
                (Literal, "0"),
                (Punct, "]"),
                (Punct, "/"),
                (Literal, "2"),
            ],
        ),
        (
            "x++ / 2",
            &[(Ident, "x"), (Punct, "++"), (Punct, "/"), (Literal, "2")],
        ),
        (
            "f(/a\\/\\/b/)",
            &[
                (Ident, "f"),
                (Punct, "("),
                (Literal, "/a\\/\\/b/"),
                (Punct, ")"),
            ],
        ),
        (
            "x => /a/",
            &[(Ident, "x"), (Punct, "="), (Punct, ">"), (Literal, "/a/")],
        ),
        ("'s' / 2", &[(Literal, "'s'"), (Punct, "/"), (Literal, "2")]),
    ]);
}

#[test]
fn control_paren_before_slash_is_regex() {
    check(&[
        (
            "if (x) /re/.test(y)",
            &[
                (Ident, "if"),
                (Punct, "("),
                (Ident, "x"),
                (Punct, ")"),
                (Literal, "/re/"),
                (Punct, "."),
                (Ident, "test"),
                (Punct, "("),
                (Ident, "y"),
                (Punct, ")"),
            ],
        ),
        (
            "if (true) /[/*abc*/]/.test(\"a\")",
            &[
                (Ident, "if"),
                (Punct, "("),
                (Ident, "true"),
                (Punct, ")"),
                (Literal, "/[/*abc*/]/"),
                (Punct, "."),
                (Ident, "test"),
                (Punct, "("),
                (Literal, "\"a\""),
                (Punct, ")"),
            ],
        ),
        (
            "while ((a)) /* c */ /re/",
            &[
                (Ident, "while"),
                (Punct, "("),
                (Punct, "("),
                (Ident, "a"),
                (Punct, ")"),
                (Punct, ")"),
                (Comment(Block), "/* c */"),
                (Literal, "/re/"),
            ],
        ),
        (
            "for await (x of y) /re/",
            &[
                (Ident, "for"),
                (Ident, "await"),
                (Punct, "("),
                (Ident, "x"),
                (Ident, "of"),
                (Ident, "y"),
                (Punct, ")"),
                (Literal, "/re/"),
            ],
        ),
        (
            "with (o) /re/",
            &[
                (Ident, "with"),
                (Punct, "("),
                (Ident, "o"),
                (Punct, ")"),
                (Literal, "/re/"),
            ],
        ),
        (
            "obj.if(x) / 2",
            &[
                (Ident, "obj"),
                (Punct, "."),
                (Ident, "if"),
                (Punct, "("),
                (Ident, "x"),
                (Punct, ")"),
                (Punct, "/"),
                (Literal, "2"),
            ],
        ),
        (
            "this.#if() / 2",
            &[
                (Ident, "this"),
                (Punct, "."),
                (Punct, "#"),
                (Ident, "if"),
                (Punct, "("),
                (Punct, ")"),
                (Punct, "/"),
                (Literal, "2"),
            ],
        ),
    ]);
}

#[test]
fn comments_shebang_and_html_like_comments() {
    check(&[
        ("// a\nx", &[(Comment(Line), "// a"), (Ident, "x")]),
        ("// a\rx", &[(Comment(Line), "// a"), (Ident, "x")]),
        ("// a\u{2028}x", &[(Comment(Line), "// a"), (Ident, "x")]),
        ("// a\u{2029}x", &[(Comment(Line), "// a"), (Ident, "x")]),
        (
            "x\u{2028}--> a",
            &[(Ident, "x"), (Comment(HtmlClose), "--> a")],
        ),
        (
            "/* a */ /b/",
            &[(Comment(Block), "/* a */"), (Literal, "/b/")],
        ),
        (
            "x /* a */ / 2",
            &[
                (Ident, "x"),
                (Comment(Block), "/* a */"),
                (Punct, "/"),
                (Literal, "2"),
            ],
        ),
        (
            "#!/usr/bin/env node\nx",
            &[(Shebang, "#!/usr/bin/env node"), (Ident, "x")],
        ),
        ("<!-- a\nx", &[(Comment(HtmlOpen), "<!-- a"), (Ident, "x")]),
        ("--> a\nx", &[(Comment(HtmlClose), "--> a"), (Ident, "x")]),
        ("x\n  --> a", &[(Ident, "x"), (Comment(HtmlClose), "--> a")]),
        (
            "/*\n*/ --> a",
            &[(Comment(Block), "/*\n*/"), (Comment(HtmlClose), "--> a")],
        ),
        (
            "a --> b",
            &[(Ident, "a"), (Punct, "--"), (Punct, ">"), (Ident, "b")],
        ),
    ]);
}

#[test]
fn numbers() {
    check(&[
        (".5", &[(Literal, ".5")]),
        ("1e-3", &[(Literal, "1e-3")]),
        ("0x1F", &[(Literal, "0x1F")]),
        ("10n", &[(Literal, "10n")]),
        ("1_000.25", &[(Literal, "1_000.25")]),
        ("a.b", &[(Ident, "a"), (Punct, "."), (Ident, "b")]),
    ]);
}

#[test]
fn identifiers_allow_dollar() {
    check(&[("$x _y", &[(Ident, "$x"), (Ident, "_y")])]);
}

#[test]
fn lines_are_counted_through_multi_line_tokens() {
    let src = "a\n`x\ny`\n/* p\nq */ b\r\nc";
    let lines: Vec<(usize, &str)> = lex(src)
        .unwrap()
        .into_iter()
        .map(|t| (t.line, t.text(src)))
        .collect();
    assert_eq!(
        lines,
        [
            (1, "a"),
            (2, "`x\ny`"),
            (4, "/* p\nq */"),
            (5, "b"),
            (6, "c")
        ]
    );
}

#[test]
fn unterminated_tokens_are_errors() {
    let cases = [
        ("'abc\n'", 1, "unterminated string"),
        ("x\n`abc", 2, "unterminated template literal"),
        ("`a ${b", 1, "unterminated template substitution"),
        ("x = /abc\n/", 1, "unterminated regular expression"),
        ("/* a", 1, "unterminated block comment"),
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
