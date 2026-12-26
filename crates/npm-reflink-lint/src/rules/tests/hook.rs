use crate::{
    Rule::{self, HookHeader, HookLiteral, HookManifest},
    classify::LOADER_HEADER,
    rules::{HookTree, check_hook},
};

const PRELUDE: &str = "const HOOK_VERSION = '__NPM_REFLINK_VERSION__';\n\
                       const MINIMUM_NPM_VERSION = '__NPM_REFLINK_MINIMUM_NPM_VERSION__';\n\
                       const SUPPORTED_NPM_MAJORS = '__NPM_REFLINK_SUPPORTED_NPM_MAJORS__';\n\
                       const RECORDED_BIN = '__NPM_REFLINK_BIN__';\n\
                       const RECORDED_BIN_SIZE = '__NPM_REFLINK_BIN_SIZE__';\n";

fn tree(order: Option<&str>, fragments: &[(&str, &str)]) -> HookTree {
    HookTree {
        order: order.map(str::to_owned),
        loader: Some(format!("{LOADER_HEADER}\n'use strict';\n")),
        fragments: fragments
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
            .collect(),
        stray: Vec::new(),
    }
}

fn found(tree: &HookTree) -> Vec<(Rule, String, usize)> {
    let mut out: Vec<(Rule, String, usize)> = check_hook(tree)
        .into_iter()
        .map(|v| {
            let short = v.path.trim_start_matches("crates/npm-reflink-cli/hook/");
            (v.rule, short.to_owned(), v.line)
        })
        .collect();
    out.sort();
    out
}

fn row(rule: Rule, path: &str, line: usize) -> (Rule, String, usize) {
    (rule, path.to_owned(), line)
}

#[test]
fn a_complete_bundle_layout_is_clean() {
    let order = "prelude.cjs\nstore/package-store.cjs\n";
    let t = tree(
        Some(order),
        &[
            ("prelude.cjs", PRELUDE),
            ("store/package-store.cjs", "function a() {}\n"),
        ],
    );
    assert_eq!(found(&t), []);
}

#[test]
fn pre_bundle_layout_reports_instead_of_failing() {
    let mut t = tree(None, &[]);
    t.stray.push("hook.cjs".to_owned());
    assert_eq!(
        found(&t),
        [
            row(HookManifest, "hook.cjs", 1),
            row(HookManifest, "main.order", 1),
            row(HookHeader, "main/prelude.cjs", 1),
            row(HookHeader, "main/prelude.cjs", 1),
            row(HookHeader, "main/prelude.cjs", 1),
            row(HookHeader, "main/prelude.cjs", 1),
            row(HookHeader, "main/prelude.cjs", 1),
        ]
    );
}

#[test]
fn manifest_entries_are_validated() {
    let order = "prelude.cjs\n\n# note\n../x.cjs\nb.js\nCamel.cjs\nprelude.cjs\nmissing.cjs\n";
    let t = tree(Some(order), &[("prelude.cjs", PRELUDE), ("extra.cjs", "")]);
    assert_eq!(
        found(&t),
        [
            row(HookManifest, "main.order", 2),
            row(HookManifest, "main.order", 3),
            row(HookManifest, "main.order", 4),
            row(HookManifest, "main.order", 5),
            row(HookManifest, "main.order", 6),
            row(HookManifest, "main.order", 7),
            row(HookManifest, "main.order", 8),
            row(HookManifest, "main/extra.cjs", 1),
        ]
    );
}

#[test]
fn empty_manifest_and_badly_named_fragments() {
    let t = tree(Some(""), &[("prelude.cjs", PRELUDE), ("Bad_Name.cjs", "")]);
    assert_eq!(
        found(&t),
        [
            row(HookManifest, "main.order", 1),
            row(HookManifest, "main/Bad_Name.cjs", 1),
            row(HookManifest, "main/Bad_Name.cjs", 1),
            row(HookManifest, "main/prelude.cjs", 1),
        ]
    );
}

#[test]
fn placeholders_live_once_in_the_prelude() {
    let order = "prelude.cjs\nother.cjs\n";
    let other = "x;\nconst V = '__NPM_REFLINK_VERSION__';\n// __NPM_REFLINK_VERSION_COMMENT__\n";
    let t = tree(
        Some(order),
        &[("prelude.cjs", PRELUDE), ("other.cjs", other)],
    );
    assert_eq!(
        found(&t),
        [
            row(HookHeader, "main/other.cjs", 2),
            row(HookHeader, "main/other.cjs", 3),
            row(HookHeader, "main/prelude.cjs", 1),
        ]
    );
}

#[test]
fn literals_that_dropped_indentation_would_change_are_reported() {
    let order = "prelude.cjs\nother.cjs\n";
    let other = "const code = `${\n  a ? `b ${c}` : ''\n}`;\nconst quote = /[`]/;\n\
                 const text = `first\n  second`;\nconst tail = `${a} b\n  c`;\n\
                 const string = 'one\\\n  two';\n";
    let t = tree(
        Some(order),
        &[("prelude.cjs", PRELUDE), ("other.cjs", other)],
    );
    assert_eq!(
        found(&t),
        [
            row(HookLiteral, "main/other.cjs", 5),
            row(HookLiteral, "main/other.cjs", 7),
            row(HookLiteral, "main/other.cjs", 9),
        ]
    );
}

#[test]
fn loader_header_must_be_exact_and_present() {
    let order = Some("prelude.cjs\n");
    let mut t = tree(order, &[("prelude.cjs", PRELUDE)]);
    t.loader = Some(format!("'use strict';\n{LOADER_HEADER}\n"));
    assert_eq!(found(&t), [row(HookHeader, "loader.cjs", 1)]);
    t.loader = Some(format!("{LOADER_HEADER}\r\n'use strict';\r\n"));
    assert_eq!(found(&t), []);
    t.loader = None;
    assert_eq!(found(&t), [row(HookHeader, "loader.cjs", 1)]);
}
