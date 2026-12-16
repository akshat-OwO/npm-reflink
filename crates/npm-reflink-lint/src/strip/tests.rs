use super::{StripError, strip_source};
use crate::{classify::LOADER, lex::Lang};

const RS: &str = "crates/a/src/lib.rs";
const JS: &str = "crates/a/hook/main/a.cjs";

fn strip(lang: Lang, rel: &str, src: &str) -> String {
    strip_source(lang, rel, src).unwrap().unwrap()
}

#[test]
fn rust_cases() {
    let cases = [
        ("//! crate docs\n\nuse x;\n", "use x;\n"),
        ("/// doc\nfn f() {}\n", "fn f() {}\n"),
        (
            "fn f() {}\n\n// a\n// b\n\nfn g() {}\n",
            "fn f() {}\n\nfn g() {}\n",
        ),
        ("let x = 1; // trailing\n", "let x = 1;\n"),
        ("let x = 1; /* a */ /* b */\n", "let x = 1;\n"),
        ("    /* lead */ let x = 1;\n", "    let x = 1;\n"),
        ("f(a, /* b */ c);\n", "f(a, c);\n"),
        ("f(/* b */ c);\n", "f(c);\n"),
        ("a/**/b\n", "a b\n"),
        ("/* /* nested */ */\nfn f() {}\n", "fn f() {}\n"),
        ("/* a\n   b */\nfn f() {}\n", "fn f() {}\n"),
        ("fn f() {}\n// end", "fn f() {}\n"),
        (
            "const S: &str = \"// keep\"; // drop\n",
            "const S: &str = \"// keep\";\n",
        ),
        (
            "const S: &str = r#\"a\n\n\nb\"#; // drop\n",
            "const S: &str = r#\"a\n\n\nb\"#;\n",
        ),
        ("a();\n// x\n\n\n\nb();\n", "a();\n\nb();\n"),
        (
            "#!/usr/bin/env run\n// x\nfn f() {}\n",
            "#!/usr/bin/env run\nfn f() {}\n",
        ),
        ("a();\r\n// x\r\nb();\r\n", "a();\r\nb();\r\n"),
    ];
    for (src, want) in cases {
        assert_eq!(strip(Lang::Rust, RS, src), want, "{src:?}");
    }
}

#[test]
fn rust_safety_blocks_survive() {
    let src = "fn f() {\n    // explain\n    // SAFETY: ok\n    // more\n    unsafe { g() }\n}\n";
    let want = "fn f() {\n    // SAFETY: ok\n    // more\n    unsafe { g() }\n}\n";
    assert_eq!(strip(Lang::Rust, RS, src), want);
}

#[test]
fn js_cases() {
    let cases = [
        ("// a\nconst x = 1;\n", "const x = 1;\n"),
        ("f(); // a\n", "f();\n"),
        (
            "if (a) {\n\n  // why\n\n  b();\n\n}\n",
            "if (a) {\n  b();\n}\n",
        ),
        (
            "const t = `a\n\n// keep\n\nb`; // drop\n",
            "const t = `a\n\n// keep\n\nb`;\n",
        ),
        ("const r = /\\/\\/ x/; // drop\n", "const r = /\\/\\/ x/;\n"),
        ("return /* a\n */ value;\n", "return\nvalue;\n"),
        ("x = a /* b */ / 2;\n", "x = a / 2;\n"),
        ("<!-- a\nx;\n--> b\n", "x;\n"),
        ("a();\n\n\n/** doc */\n\nb();\n", "a();\n\nb();\n"),
        (
            "const s = '/* not */'; /* yes */\n",
            "const s = '/* not */';\n",
        ),
        ("// note\u{2028}console.log(42)", "console.log(42)"),
        ("// note\u{2029}console.log(42)", "console.log(42)"),
        ("// note\rconsole.log(42)", "console.log(42)"),
        ("a(); // note\u{2028}b();", "a();\u{2028}b();"),
        (
            "if (true) /[/*abc*/]/.test(\"a\"); // drop\n",
            "if (true) /[/*abc*/]/.test(\"a\");\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(strip(Lang::Js, JS, src), want, "{src:?}");
    }
}

#[test]
fn loader_header_survives_only_in_the_loader() {
    let src = "// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__\n'use strict';\n// x\n";
    let loader = "// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__\n'use strict';\n";
    assert_eq!(strip(Lang::Js, LOADER, src), loader);
    assert_eq!(strip(Lang::Js, JS, src), "'use strict';\n");
}

#[test]
fn files_without_removable_comments_are_untouched() {
    let cases = [
        (Lang::Rust, "fn f() {}\n\n\n\nfn g() {}\n"),
        (Lang::Rust, "// SAFETY: ok\nunsafe fn f() {}\n"),
        (Lang::Js, "if (a) {\n\n  b();\n}\n"),
        (Lang::Js, "if (true) /[/*abc*/]/.test(\"a\");\n"),
    ];
    for (lang, src) in cases {
        assert_eq!(strip_source(lang, RS, src), Ok(None), "{src:?}");
    }
}

#[test]
fn unlexable_input_is_refused() {
    let error = strip_source(Lang::Js, JS, "// a\nconst s = 'open;\n").unwrap_err();
    assert!(matches!(error, StripError::Lex(_)), "{error:?}");
    assert!(
        error.to_string().starts_with("cannot lex: line 2"),
        "{error}"
    );
}

#[test]
fn stripping_never_changes_non_comment_tokens_of_tricky_js() {
    let src = "const a = b / c; // x\nconst d = `${e /* f */}` / 2;\n\
               const g = x++ / 2 /* h */;\nif (y) { z(/k/g); } // l\n";
    let out = strip(Lang::Js, JS, src);
    assert!(!out.contains("//") && !out.contains("/*"), "{out}");
    assert!(
        out.contains("`${e}` / 2") || out.contains("`${e }` / 2"),
        "{out}"
    );
}
