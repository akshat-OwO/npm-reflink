use base64::Engine as _;
use sha3::{
    Shake256,
    digest::{ExtendableOutput as _, Update as _, XofReader as _},
};

use super::*;

#[test]
fn store_key_matches_npm_11_and_12_vectors() {
    let mk = |name: &str, url: &str, deps: Vec<usize>| GraphNode {
        logical_loc: format!("node_modules/{name}"),
        name: name.to_owned(),
        package_name: name.to_owned(),
        version: Some("1.0.0".to_owned()),
        resolved: Some(url.to_owned()),
        is_project_root: false,
        is_workspace: false,
        is_workspace_twin: false,
        local_dependencies: Vec::new(),
        external_dependencies: Vec::new(),
        external_optional_dependencies: Vec::new(),
        dependencies: deps,
        hoisted_plan_idx: None,
        in_bundle: false,
    };
    let nodes = vec![
        mk("pkg-b", "http://127.0.0.1:51509/pkg-b.tgz", vec![]),
        mk("pkg-opt", "http://127.0.0.1:51509/pkg-opt.tgz", vec![]),
        mk("pkg-a", "http://127.0.0.1:51509/pkg-a.tgz", vec![0, 1]),
    ];
    assert_eq!(
        compute_store_key(0, &nodes),
        "pkg-b@1.0.0-nhu-Xv3U44BdjalylM_hWw"
    );
    assert_eq!(
        compute_store_key(1, &nodes),
        "pkg-opt@1.0.0-8_DMuuvm3lLiYmUBEw334A"
    );
    assert_eq!(
        compute_store_key(2, &nodes),
        "pkg-a@1.0.0-pzw1GsVbJRxQcnKbHd63Cw"
    );

    let mut bare = mk("mode-core", "", vec![]);
    bare.resolved = None;
    assert_eq!(
        compute_store_key(0, &[bare]),
        "mode-core@1.0.0-quRa0u6XeNgE3YCamJ1hnw"
    );
}

#[test]
fn store_key_sorts_entries_in_utf16_order() {
    let mk = |name: &str, deps: Vec<usize>| GraphNode {
        logical_loc: format!("node_modules/{name}"),
        name: name.to_owned(),
        package_name: name.to_owned(),
        version: Some("1.0.0".to_owned()),
        resolved: Some(format!("https://example.test/{name}.tgz")),
        is_project_root: false,
        is_workspace: false,
        is_workspace_twin: false,
        local_dependencies: Vec::new(),
        external_dependencies: Vec::new(),
        external_optional_dependencies: Vec::new(),
        dependencies: deps,
        hoisted_plan_idx: None,
        in_bundle: false,
    };
    let nodes = vec![
        mk("top", vec![1, 2]),
        mk("\u{FFFD}", vec![]),
        mk("\u{1F600}", vec![]),
    ];
    let mut entries: Vec<String> = [0, 1, 2]
        .iter()
        .map(|&id| {
            let branch = if id == 0 {
                "top@1.0.0".to_owned()
            } else {
                format!("top@1.0.0->{}@1.0.0", nodes[id].name)
            };
            format!("{branch}::https://example.test/{}.tgz", nodes[id].name)
        })
        .collect();
    entries.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut hasher = Shake256::default();
    hasher.update(entries.join(",").as_bytes());
    let mut out = [0u8; 16];
    hasher.finalize_xof().read(&mut out);
    let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out);
    assert_eq!(compute_store_key(0, &nodes), format!("top@1.0.0-{hash}"));
}

#[test]
fn store_key_terminates_on_cycles() {
    let mk = |name: &str, deps: Vec<usize>| GraphNode {
        logical_loc: format!("node_modules/{name}"),
        name: name.to_owned(),
        package_name: name.to_owned(),
        version: Some("1.0.0".to_owned()),
        resolved: Some(format!(
            "https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"
        )),
        is_project_root: false,
        is_workspace: false,
        is_workspace_twin: false,
        local_dependencies: Vec::new(),
        external_dependencies: Vec::new(),
        external_optional_dependencies: Vec::new(),
        dependencies: deps,
        hoisted_plan_idx: None,
        in_bundle: false,
    };
    let nodes = vec![mk("a", vec![1]), mk("b", vec![0])];
    let key_a = compute_store_key(0, &nodes);
    let key_b = compute_store_key(1, &nodes);
    assert!(key_a.starts_with("a@1.0.0-"));
    assert!(key_b.starts_with("b@1.0.0-"));
    assert_ne!(key_a, key_b);
}
