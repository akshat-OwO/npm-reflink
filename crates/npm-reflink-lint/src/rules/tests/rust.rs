use super::{hits, lint_source};
use crate::Rule::{
    NoComments, NoDocAttr, NoInlineTestModule, NoPathAttr, SafetyComment, SilentErrorDrop,
    UnsafeLocation,
};

type Hits<'a> = &'a [(crate::Rule, usize)];

const SRC: &str = "crates/a/src/lib.rs";
const SYS: &str = "crates/a/src/sys/macos.rs";
const TEST: &str = "crates/a/tests/it.rs";

#[test]
fn every_comment_style_is_reported_once_per_run() {
    let src = "// a\n// b\n/// c\n//! d\n/* e */\n/** f */\n/*! g */\nfn x() {} // h\n";
    let found = lint_source(SRC, src);
    let lines: Vec<(usize, &str)> = found.iter().map(|v| (v.line, v.message.as_str())).collect();
    assert_eq!(
        lines,
        [
            (1, "`//` comment (2 lines); comments are not allowed"),
            (3, "`///` doc comment; comments are not allowed"),
            (4, "`//!` doc comment; comments are not allowed"),
            (5, "`/* */` comment; comments are not allowed"),
            (6, "`/** */` doc comment; comments are not allowed"),
            (7, "`/*! */` doc comment; comments are not allowed"),
            (8, "`//` comment; comments are not allowed"),
        ]
    );
    assert!(found.iter().all(|v| v.rule == NoComments));
}

#[test]
fn comment_lookalikes_in_literals_and_shebang_are_allowed() {
    let src = "#!/usr/bin/env run\nconst A: &str = \"// x /* y */\";\n\
               const B: &str = r#\"// Stop at the first file read.\"#;\nfn f(r#type: u8) {}\n";
    assert_eq!(hits(SRC, src), []);
}

#[test]
fn safety_blocks_pair_with_unsafe_tokens() {
    let cases: &[(&str, Hits<'_>)] = &[
        ("fn f() {\n    // SAFETY: ok\n    unsafe { g() }\n}\n", &[]),
        (
            "// SAFETY: a\n// b\n#[allow(x)]\nunsafe impl Send for T {}\n",
            &[],
        ),
        (
            "fn f() {\n    // SAFETY: ok\n    let x = unsafe { g() };\n}\n",
            &[],
        ),
        (
            "// SAFETY: ok\nunsafe extern \"C\" {\n    fn g();\n}\n",
            &[],
        ),
        ("// SAFETY: ok\n#[unsafe(no_mangle)]\nfn f() {}\n", &[]),
        ("fn f() {\n    unsafe { g() }\n}\n", &[(SafetyComment, 2)]),
        ("// SAFETY: orphan\nfn f() {}\n", &[(SafetyComment, 1)]),
        (
            "// SAFETY: a\nlet x = 1;\nunsafe { g() }\n",
            &[(SafetyComment, 1), (SafetyComment, 3)],
        ),
        ("// SAFETY: a\n\n// b\nunsafe { g() }\n", &[(NoComments, 3)]),
        (
            "/// SAFETY: doc\nunsafe fn f() {}\n",
            &[(NoComments, 1), (SafetyComment, 1), (SafetyComment, 2)],
        ),
        (
            "/* SAFETY: block */\nunsafe fn f() {}\n",
            &[(NoComments, 1), (SafetyComment, 1), (SafetyComment, 2)],
        ),
        (
            "//SAFETY: tight\nunsafe fn f() {}\n",
            &[(NoComments, 1), (SafetyComment, 1), (SafetyComment, 2)],
        ),
        (
            "fn f() {\n    // SAFETY: a\n    unsafe { unsafe { g() } }\n}\n",
            &[(SafetyComment, 3)],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(hits(SYS, src), want.to_vec(), "{src}");
    }
}

#[test]
fn unsafe_outside_sys_is_reported_but_identifiers_are_not() {
    let src = "// SAFETY: ok\nunsafe fn f() {}\nconst ini_unsafe: u8 = 0;\n\
               const UNSAFE_COMMIT_REASON: &str = \"unsafe\";\nfn falls_back_when_unsafe() {}\n";
    assert_eq!(hits(SRC, src), [(UnsafeLocation, 2)]);
    assert_eq!(hits(SYS, src), []);
    assert_eq!(hits("crates/a/src/store/sys.rs", src), []);
}

#[test]
fn inline_test_modules_are_banned_in_production_files() {
    let cases: &[(&str, &str, Hits<'_>)] = &[
        (
            SRC,
            "#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n",
            &[(NoInlineTestModule, 2)],
        ),
        (
            SRC,
            "#[cfg(test)]\n#[allow(x)]\npub(crate) mod helpers {}\n",
            &[(NoInlineTestModule, 3)],
        ),
        (SRC, "#[cfg(test)]\nmod tests;\n", &[]),
        (SRC, "mod inline {}\n", &[]),
        (SRC, "#[cfg(not(test))]\nmod real {}\n", &[]),
        (SRC, "const S: &str = \"#[cfg(test)] mod tests {\";\n", &[]),
        (TEST, "#[cfg(test)]\nmod tests {}\n", &[]),
    ];
    for (rel, src, want) in cases {
        assert_eq!(hits(rel, src), want.to_vec(), "{src}");
    }
}

#[test]
fn path_attributes_are_banned_except_shared_common() {
    let main = "crates/a/tests/hook_e2e/main.rs";
    let common = "#[path = \"../common/mod.rs\"]\nmod common;\n";
    let cases: &[(&str, &str, Hits<'_>)] = &[
        (SRC, "#[path = \"x.rs\"]\nmod x;\n", &[(NoPathAttr, 1)]),
        (
            SRC,
            "#[cfg_attr(unix, path = \"x.rs\")]\nmod x;\n",
            &[(NoPathAttr, 1)],
        ),
        (SRC, "#![path = \"x\"]\n", &[(NoPathAttr, 1)]),
        (main, common, &[]),
        (TEST, common, &[(NoPathAttr, 1)]),
        (
            main,
            "#[path = \"../common/mod.rs\"]\nmod shared;\n",
            &[(NoPathAttr, 1)],
        ),
        (
            main,
            "#[path = \"../other/mod.rs\"]\nmod common;\n",
            &[(NoPathAttr, 1)],
        ),
        (SRC, "const P: &str = \"#[path = \\\"x\\\"]\";\n", &[]),
    ];
    for (rel, src, want) in cases {
        assert_eq!(hits(rel, src), want.to_vec(), "{src}");
    }
}

#[test]
fn doc_attributes_are_banned_but_list_forms_are_allowed() {
    let cases: &[(&str, Hits<'_>)] = &[
        ("#[doc = \"x\"]\nfn f() {}\n", &[(NoDocAttr, 1)]),
        ("#![doc = include_str!(\"r.md\")]\n", &[(NoDocAttr, 1)]),
        (
            "#[cfg_attr(docsrs, doc = \"x\")]\nfn f() {}\n",
            &[(NoDocAttr, 1)],
        ),
        ("#[doc(hidden)]\npub fn f() {}\n", &[]),
        ("#[serde(rename = \"doc\")]\nstruct S;\n", &[]),
    ];
    for (src, want) in cases {
        assert_eq!(hits(SRC, src), want.to_vec(), "{src}");
    }
}

#[test]
fn silent_error_drop_flags_critical_operations_in_production_code() {
    let cases: &[(&str, &str, Hits<'_>)] = &[
        (
            "fn f() {\n    let _ = fs::write(p, b);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = std::fs::create_dir_all(p);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = store.move_aside(e, c, d, None);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = store.retire_build(i, k).is_some();\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = stage_swap(s, t, true, None).ok();\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _: io::Result<()> = fs::write(p, b);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = (fs::write(p, b));\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = write_hidden_lockfile(p, c, m);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = replace_hidden_lockfile(p, c, m);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() {\n    let _ = plan.write_lockfile_saves(p);\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() -> Result<(), E> {\n    let _ = write_hidden_lockfile(p, c, m)?;\n    let _ = replace_hidden_lockfile(p, c, m)?;\n    let _ = plan.write_lockfile_saves(p)?;\n    Ok(())\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() {\n    let _ = fs::write(p, b).or_else(|_| fs::write(q, b));\n}\n",
            SRC,
            &[(SilentErrorDrop, 2)],
        ),
        (
            "fn f() -> io::Result<()> {\n    let _ = fs::write(p, b).or_else(|_| fs::write(q, b))?;\n    Ok(())\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() {\n    let _ = fs::write(p, b).or_else(|_| fs::write(q, b)).unwrap_or_else(|e| report(e));\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() {\n    let _ = fs::copy(p, q).unwrap_or_else(|e| { report(e); 0 });\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() -> io::Result<()> {\n    let _ = fs::write(p, b)?;\n    Ok(())\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() -> io::Result<()> {\n    let _ = fs::write(p, b).map_err(wrap)?;\n    Ok(())\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() {\n    let _ = fs::remove_file(p);\n    let _ = p;\n}\n",
            SRC,
            &[],
        ),
        (
            "fn f() {\n    let _ = memo.record(|d| { fs::create_dir(d)?; fs::write(d, \"\") });\n}\n",
            SRC,
            &[],
        ),
        ("fn f() {\n    let _ = \"fs::write(p, b)\";\n}\n", SRC, &[]),
        ("fn f() {\n    let _ = fs::write(p, b);\n}\n", TEST, &[]),
    ];
    for (src, rel, want) in cases {
        assert_eq!(hits(rel, src), want.to_vec(), "{src}");
    }
}
