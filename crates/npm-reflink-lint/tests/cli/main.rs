#[cfg(test)]
mod support;

use std::{fs, process::Command};

use support::Workspace;

#[test]
fn violations_fail_unless_report_only_and_scope_narrows_the_run() {
    let ws = Workspace::new();
    ws.write("crates/a/src/lib.rs", "// banned\nfn f() {}\n");
    ws.write("crates/b/src/lib.rs", "fn g() {}\n");
    let (code, out, err) = ws.run(&ws.root, &[]);
    assert_eq!(code, 1, "{err}");
    assert_eq!(
        out,
        "crates/a/src/lib.rs:1: [L3 no-comments] `//` comment; comments are not allowed\n"
    );
    assert!(
        err.contains("1 violations and 0 lex errors in 2 files (L3 no-comments: 1)"),
        "{err}"
    );
    let (code, _, err) = ws.run(&ws.root, &["--report-only"]);
    assert_eq!(code, 0);
    assert!(err.ends_with("[report only]\n"), "{err}");
    let (code, out, _) = ws.run(&ws.root.join("crates/b"), &["."]);
    assert_eq!((code, out.as_str()), (0, ""));
    let (code, out, _) = ws.run(&ws.root, &["crates/b/src/lib.rs"]);
    assert_eq!((code, out.as_str()), (0, ""));
}

#[test]
fn lex_errors_and_usage_errors_exit_two() {
    let ws = Workspace::new();
    ws.write("crates/a/src/lib.rs", "const S: &str = \"open;\n");
    let (code, _, err) = ws.run(&ws.root, &["--report-only"]);
    assert_eq!(code, 2);
    assert!(
        err.contains("crates/a/src/lib.rs:1: lex error: unterminated string"),
        "{err}"
    );
    assert_eq!(ws.run(&ws.root, &["--bogus"]).0, 2);
    assert_eq!(ws.run(&ws.root, &["crates/missing"]).0, 2);
    assert_eq!(ws.run(&ws.root, &["strip"]).0, 2);
    assert_eq!(ws.run(&ws.root, &["tokens-equal", "a.rs"]).0, 2);
}

#[test]
fn pre_bundle_hook_layout_is_reported_without_crashing() {
    let ws = Workspace::new();
    let header = "// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__\n";
    ws.write(
        "crates/npm-reflink-cli/hook/loader.cjs",
        &format!("{header}'use strict';\n"),
    );
    ws.write(
        "crates/npm-reflink-cli/hook/hook.cjs",
        &format!("{header}const V = '__NPM_REFLINK_VERSION__';\n"),
    );
    ws.write("crates/npm-reflink-cli/src/main.rs", "fn main() {}\n");
    let (code, out, err) = ws.run(&ws.root, &["--report-only"]);
    assert_eq!(code, 0, "{err}");
    let rules: Vec<&str> = out
        .lines()
        .filter_map(|l| l.split('[').nth(1)?.split(' ').next())
        .collect();
    assert_eq!(
        rules,
        ["L3", "L10", "L10", "L11", "L11", "L11", "L11", "L11"],
        "{out}"
    );
    let (code, out, _) = ws.run(&ws.root, &["crates/npm-reflink-cli/src"]);
    assert_eq!((code, out.as_str()), (0, ""));
}

#[test]
fn strip_rewrites_files_and_tokens_equal_confirms_them() {
    let ws = Workspace::new();
    let original = "// a\nfn f() {} // b\n";
    ws.write("crates/a/src/lib.rs", original);
    ws.write("crates/a/src/clean.rs", "fn g() {}\n");
    ws.write("orig.rs", original);
    let (code, out, err) = ws.run(&ws.root, &["strip", "crates"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "stripped crates/a/src/lib.rs\n");
    assert!(err.contains("1 stripped, 1 unchanged, 0 refused"), "{err}");
    assert_eq!(ws.read("crates/a/src/lib.rs"), "fn f() {}\n");
    let (code, out, _) = ws.run(
        &ws.root,
        &["tokens-equal", "orig.rs", "crates/a/src/lib.rs"],
    );
    assert_eq!(
        (code, out.as_str()),
        (0, "tokens equal: 6 non-comment tokens\n")
    );
    ws.write("other.rs", "fn g() {}\n");
    let (code, out, _) = ws.run(&ws.root, &["tokens-equal", "orig.rs", "other.rs"]);
    assert_eq!(code, 1);
    assert!(out.contains("line 2 `f` vs line 1 `g`"), "{out}");
}

#[test]
fn strip_refuses_files_it_cannot_lex_and_leaves_them_alone() {
    let ws = Workspace::new();
    let broken = "// a\nconst s = 'open;\n";
    ws.write("crates/a/hook/main/x.cjs", broken);
    let (code, _, err) = ws.run(&ws.root, &["strip", "crates/a"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("refused crates/a/hook/main/x.cjs: cannot lex"),
        "{err}"
    );
    assert_eq!(ws.read("crates/a/hook/main/x.cjs"), broken);
}

#[test]
fn strip_runs_node_check_on_javascript_when_available() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let ws = Workspace::new();
    ws.write("crates/a/hook/main/x.cjs", "// a\nconst x = 1;\n");
    let (code, _, err) = ws.run(&ws.root, &["strip", "crates"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("node --check passed on 1 files"), "{err}");
    assert_eq!(ws.read("crates/a/hook/main/x.cjs"), "const x = 1;\n");
    let leftovers: Vec<_> = fs::read_dir(ws.root.join("crates/a/hook/main"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");
}

#[test]
fn docs_gate_checks_nested_guides_and_keeps_advice_optional() {
    let ws = Workspace::new();
    ws.write("README.md", "Run the installer.");
    ws.write("GLOSSARY.md", "A shared directory.");
    ws.write("docs/nested/setup.md", "# Setup\n\n  Utilize this.");
    ws.write("benchmarks/archive.md", "Powerful!");
    let (code, out, err) = ws.run(&ws.root.join("docs"), &["docs"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("docs/nested/setup.md:3:3 [D001]"), "{err}");
    assert!(out.contains("Markdown files: 3, errors: 1"), "{out}");

    ws.write("docs/nested/setup.md", "Perform an installation.");
    let (code, _, err) = ws.run(&ws.root, &["docs", "--advice", "docs"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("[W007]"), "{err}");
}
