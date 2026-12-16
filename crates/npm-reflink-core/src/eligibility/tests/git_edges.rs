use super::*;

#[test]
fn git_edges_match_the_repository_as_npm_does() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/git-edges.json"
    )))
    .unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 30);
    for case in cases {
        let spec = case["spec"].as_str().unwrap();
        let resolved = case["resolved"].as_str().unwrap();
        let npm = case["npm"].as_bool().unwrap();
        let fast_path = case["fastPath"].as_bool().unwrap();
        assert!(!fast_path || npm, "fixture: {case}");
        let commit = resolved.rsplit_once('#').unwrap().1;
        assert_eq!(
            check_git_edge(spec, resolved, commit).is_ok(),
            fast_path,
            "{spec} -> {resolved}: {:?} vs {:?}",
            git_repository(spec),
            git_repository(resolved)
        );
    }
}
