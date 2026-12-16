use std::path::Path;

#[test]
#[ignore = "enabled in the final rollout PR"]
fn workspace_has_no_violations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap();
    let report = npm_reflink_lint::lint(root, &[]).unwrap();
    let lines: Vec<String> = report
        .errors
        .iter()
        .map(ToString::to_string)
        .chain(report.violations.iter().map(ToString::to_string))
        .collect();
    assert!(
        lines.is_empty(),
        "{}\n{}",
        lines.join("\n"),
        report.summary()
    );
}
