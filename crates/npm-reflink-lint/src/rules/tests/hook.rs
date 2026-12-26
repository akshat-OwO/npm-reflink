use crate::{
    Rule::{self, HookHeader, HookLiteral, HookManifest, HookParts},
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
    let order = "prelude.cjs\n \n# note\n../x.cjs\nb.js\nCamel.cjs\nprelude.cjs\nmissing.cjs\n";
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

fn parts(first: &str, later: &str) -> Vec<(usize, String)> {
    let order = Some("prelude.cjs\nfirst.cjs\n\nlater.cjs\n");
    let fragments = [
        ("prelude.cjs", PRELUDE),
        ("first.cjs", first),
        ("later.cjs", later),
    ];
    check_hook(&tree(order, &fragments))
        .into_iter()
        .map(|v| {
            assert_eq!(v.rule, HookParts, "{v}");
            (v.line, v.message)
        })
        .collect()
}

#[test]
fn only_one_blank_line_separates_the_parts() {
    let fragments = [("prelude.cjs", PRELUDE), ("b.cjs", "")];
    for (order, lines) in [
        ("prelude.cjs\n\nb.cjs\n", vec![]),
        ("prelude.cjs\n\n\nb.cjs\n", vec![3]),
        ("\nprelude.cjs\nb.cjs\n", vec![1]),
        ("prelude.cjs\nb.cjs\n\n", vec![3]),
    ] {
        let expected: Vec<_> = lines
            .into_iter()
            .map(|line| row(HookManifest, "main.order", line))
            .collect();
        assert_eq!(found(&tree(Some(order), &fragments)), expected, "{order:?}");
    }
}

#[test]
fn the_first_part_reaches_the_later_part_only_through_its_loader() {
    let later = "async function rare() {}\nfunction* each() {}\nconst LIMIT = 1;\nclass Rare {}\n";
    let allowed = "function a(x) {\n  laterPart().rare(x.rare, laterPart().LIMIT);\n}\n\
                   const s = 'rare';\nconst t = `rare`;\n";
    assert_eq!(parts(allowed, later), []);
    for name in ["rare", "each", "LIMIT", "Rare"] {
        for code in [
            format!("{name}()"),
            format!("[...{name}]"),
            format!("`${{{name}}}`"),
            format!("module.exports = {{ {name} }}"),
            format!("(({name}) => 1)"),
        ] {
            let message = format!("`{name}` is in the later part: use `laterPart().{name}`");
            let first = format!("function a() {{}}\n{code};\n");
            assert_eq!(parts(&first, later), [(2, message)], "{code}");
        }
    }
    assert_eq!(
        parts("laterPart().gone();\n", later),
        [(1, "the later part has no `gone`".to_owned())]
    );
}

#[test]
fn the_later_part_uses_nothing_it_does_not_get() {
    let first = "const FIXED = 1;\nlet changing = 0;\nfunction f() {\n  let inner = 1;\n}\n";
    let allowed = "function rare(x) {\n  const inner = x.changing;\n  \
                   module.exports.rare = f(FIXED, inner);\n}\n";
    assert_eq!(parts(first, allowed), []);
    for name in ["changing", "exports", "__dirname", "__filename"] {
        assert_eq!(
            parts(first, &format!("function rare() {{\n  f({name});\n}}\n")),
            [(2, format!("`{name}` can't be used in the later part"))]
        );
    }
}

#[test]
fn top_level_declarations_of_the_parts_introduce_one_plain_name() {
    assert_eq!(
        parts("const { a } = f();\n", "const b = 1,\n  c = 2;\n"),
        [
            (
                1,
                "a top-level declaration must introduce one plain name".to_owned()
            ),
            (1, "declare one top-level name per statement".to_owned()),
        ]
    );
}

#[test]
fn a_variable_of_the_later_part_is_out_of_reach_for_the_first() {
    for kind in ["let", "var"] {
        let later = format!("{kind} state = null;\nfunction rare() {{\n  state = 1;\n}}\n");
        assert_eq!(parts("laterPart().rare();\n", &later), []);
        assert_eq!(
            parts("laterPart().state;\n", &later),
            [(1, "the later part has no `state`".to_owned())]
        );
        let message = "`state` is in the later part: use `laterPart().state`".to_owned();
        assert_eq!(parts("f(state);\n", &later), [(1, message)]);
    }
}
