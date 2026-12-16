use std::path::Path;

use super::{requires, split};

fn recognized_forms(hook: &str) -> Vec<String> {
    vec![
        format!("--require {hook}"),
        format!("--require={hook}"),
        format!("--inspect-port=0 -r {hook}"),
        format!(r#"--require "{hook}""#),
    ]
}

#[test]
fn splits_like_node() {
    assert_eq!(
        split(r#"--max-old-space-size=4096  --require "/a b/h.cjs" -r x"#),
        vec![
            "--max-old-space-size=4096",
            "--require",
            "/a b/h.cjs",
            "-r",
            "x"
        ]
    );
    assert_eq!(split(r#""a\"b\\c""#), vec![r#"a"b\c"#]);
    assert_eq!(split("a\\b"), vec!["a\\b"]);
    assert!(split("   ").is_empty());
}

#[test]
fn detects_every_require_form() {
    let hook = Path::new("/home/u/.npm-reflink/hook.cjs");
    for value in [
        "--require /home/u/.npm-reflink/hook.cjs",
        "--require=/home/u/.npm-reflink/hook.cjs",
        "--inspect -r /home/u/.npm-reflink/hook.cjs --max-old-space-size=1",
        r#"--require "/home/u/.npm-reflink/hook.cjs""#,
    ] {
        assert!(requires(value, hook), "{value}");
    }
    for value in recognized_forms("/home/u/.npm-reflink/hook.cjs") {
        assert!(requires(&value, hook), "{value}");
    }
    for value in [
        "",
        "--require /other/hook.cjs",
        "/home/u/.npm-reflink/hook.cjs",
        "--require",
        "--import /home/u/.npm-reflink/hook.cjs",
        "-r=/home/u/.npm-reflink/hook.cjs",
    ] {
        assert!(!requires(value, hook), "{value}");
    }
}
